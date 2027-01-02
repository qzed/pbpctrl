//! Simulated buds for tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use maestro::protocol::codec::Codec;
use maestro::protocol::types::{self, read_setting_msg, settings_rsp, transient_state, write_setting_msg};
use maestro::protocol::types::{
    ForceMultipointSwitchMsg, HardwareConfig, HardwareInfo, ReadSettingMsg, SettingsRsp, WriteSettingMsg,
};
use maestro::pwrpc::client::Client;
use maestro::pwrpc::id::Path;
use maestro::pwrpc::types::{PacketType, RpcPacket};
use maestro::pwrpc::Status;
use maestro::service::settings::{self, GestureControl, RegularActionTarget, SettingValue};
use prost::Message;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::Service;


/// Channels between this host and each bud.
pub const LEFT: u32 = 19;
pub const RIGHT: u32 = 21;

/// Channel of the bud this host is connected to.
const CHANNEL: u32 = RIGHT;

/// Time until the response to a request arrives.
pub const LATENCY: Duration = Duration::from_millis(50);

/// Time until a delayed response arrives, longer than the limit for requests.
const DELAY: Duration = Duration::from_secs(60);

/// Subscriptions, see [`Buds::report`].
pub const QUIET_MODE: &str = "maestro_pw.Multipoint/SubscribeToQuietModeStatus";
pub const EARTIP_FIT: &str = "maestro_pw.EartipFitTest/SubscribeToResults";
pub const HEAD_GESTURES: &str = "maestro_pw.HeadGesture/SubscribeToResults";
pub const LIVE_DB: &str = "maestro_pw.Dosimeter/SubscribeToLiveDb";
pub const SETTINGS: &str = "maestro_pw.Maestro/SubscribeToSettingsChanges";

/// Key of a request in [`Buds::open`].
fn key(request: &RpcPacket) -> (u32, u32, u32) {
    (request.channel_id, request.service_id, request.method_id)
}

pub struct Buds {
    pub hold: Mutex<GestureControl>,

    /// Whether the buds are in the mode for the eartip fit test.
    pub test_mode: Mutex<bool>,

    /// Whether the buds may switch audio to another device.
    pub switching_allowed: Mutex<bool>,

    /// Whether the buds detect head gestures.
    pub detecting: Mutex<bool>,

    /// The microphone mute state, and how often the call has been declared as
    /// mutable.
    pub mic_mute: Mutex<types::MicMuteState>,
    pub overrides: Mutex<u32>,

    /// Whether the other bud provides its hardware info.
    pub other_bud: Mutex<Result<(), Status>>,

    /// Whether the buds do not respond any more, and ignore requests.
    pub silent: Mutex<bool>,

    /// Number of requests changing something that the buds respond to too late.
    pub delayed: Mutex<u32>,

    /// Requests that have not been responded to, i.e. subscriptions, by their
    /// channel and the hashes of their service and method.
    open: Mutex<HashMap<(u32, u32, u32), RpcPacket>>,

    responses: mpsc::UnboundedSender<(Instant, RpcPacket)>,
    client: Mutex<Option<AbortHandle>>,
}

impl Buds {
    /// Connect to the buds. They respond to each request, in order.
    pub fn connect() -> (Service, Arc<Buds>) {
        let hold = GestureControl { left: RegularActionTarget::AncControl, right: RegularActionTarget::AncControl };

        let (responses, mut delayed) = mpsc::unbounded_channel();

        let buds = Arc::new(Buds {
            hold: Mutex::new(hold),
            test_mode: Mutex::new(false),
            switching_allowed: Mutex::new(true),
            detecting: Mutex::new(false),
            mic_mute: Mutex::default(),
            overrides: Mutex::new(0),
            other_bud: Mutex::new(Ok(())),
            silent: Mutex::new(false),
            delayed: Mutex::new(0),
            open: Mutex::default(),
            responses,
            client: Mutex::new(None),
        });

        let (local, remote) = tokio::io::duplex(65536);
        let mut client = Client::new(Codec::new().wrap(local));
        let service = Service::new(client.handle(), CHANNEL);
        let task = tokio::spawn(async move { client.run().await });
        *buds.client.lock().unwrap() = Some(task.abort_handle());

        let (mut sink, mut requests) = Codec::new().wrap(remote).split();
        tokio::spawn({
            let buds = buds.clone();
            async move {
                while let Some(Ok(request)) = requests.next().await {
                    if *buds.silent.lock().unwrap() {
                        continue;
                    }

                    // Cancelled by the client.
                    if request.r#type != i32::from(PacketType::Request) {
                        buds.open.lock().unwrap().retain(|_, open| open.call_id != request.call_id);
                        continue;
                    }

                    match buds.handle(&request) {
                        Some(Ok(payload)) => buds.send(RpcPacket { payload, ..request }, PacketType::Response),
                        Some(Err(status)) => {
                            buds.send(RpcPacket { status: status as _, ..request }, PacketType::ServerError);
                        },
                        None => {
                            buds.open.lock().unwrap().insert(key(&request), request);
                        },
                    }
                }
            }
        });

        tokio::spawn(async move {
            while let Some((time, response)) = delayed.recv().await {
                tokio::time::sleep_until(time).await;
                if sink.send(response).await.is_err() {
                    return;
                }
            }
        });

        (service, buds)
    }

    fn send(&self, packet: RpcPacket, ty: PacketType) {
        let _ = self.responses.send((Instant::now() + LATENCY, RpcPacket { r#type: ty.into(), ..packet }));
    }

    /// Wait until the given stream is subscribed to.
    async fn subscription(&self, channel: u32, path: &str) -> RpcPacket {
        let path = Path::new(path);
        let key = (channel, path.service().hash(), path.method().hash());

        loop {
            if let Some(request) = self.open.lock().unwrap().get(&key) {
                return request.clone();
            }
            tokio::time::sleep(LATENCY).await;
        }
    }

    /// Send an item of the given stream, as the bud this host is connected to.
    pub async fn report(&self, path: &str, item: &impl Message) {
        self.report_from(CHANNEL, path, item).await;
    }

    /// Send an item of the given stream, as the bud with the given channel.
    pub async fn report_from(&self, channel: u32, path: &str, item: &impl Message) {
        let request = self.subscription(channel, path).await;
        self.send(RpcPacket { payload: item.encode_to_vec(), ..request }, PacketType::ServerStream);
    }

    /// End the given stream, as the bud this host is connected to.
    pub async fn end(&self, path: &str, status: Status) {
        self.end_from(CHANNEL, path, status).await;
    }

    /// End the given stream, as the bud with the given channel.
    pub async fn end_from(&self, channel: u32, path: &str, status: Status) {
        let request = self.subscription(channel, path).await;
        self.open.lock().unwrap().remove(&key(&request));

        let ty = if status == Status::Ok { PacketType::Response } else { PacketType::ServerError };
        self.send(RpcPacket { payload: Vec::new(), status: status as _, ..request }, ty);
    }

    /// Close the connection.
    pub async fn disconnect(&self) {
        tokio::time::sleep(LATENCY).await;
        self.client.lock().unwrap().take().unwrap().abort();
    }

    /// Payload of the response to a request, if there is any.
    fn handle(&self, request: &RpcPacket) -> Option<Result<Vec<u8>, Status>> {
        let is = |path: &str| {
            let path = Path::new(path);
            request.service_id == path.service().hash() && request.method_id == path.method().hash()
        };

        if is("maestro_pw.Maestro/ReadSetting") {
            let message = ReadSettingMsg::decode(&request.payload[..]).unwrap();

            let Some(read_setting_msg::ValueOneof::SettingsId(id)) = message.value_oneof else {
                let state = transient_state::ValueOneof::MicMute(*self.mic_mute.lock().unwrap());
                let state = types::TransientState { value_oneof: Some(state) };
                let response = SettingsRsp { value_oneof: Some(settings_rsp::ValueOneof::TransientState(state)) };
                return Some(Ok(response.encode_to_vec()));
            };

            let value = match settings::SettingId::from(id) {
                settings::SettingId::GestureControl => SettingValue::GestureControl(*self.hold.lock().unwrap()),
                settings::SettingId::SumToMono => SettingValue::SumToMono(true),
                settings::SettingId::MultipointEnable => SettingValue::MultipointEnable(true),
                id => panic!("unexpected setting: {id:?}"),
            };

            let value = types::SettingValue { value_oneof: Some(value.into()) };
            let response = SettingsRsp { value_oneof: Some(settings_rsp::ValueOneof::Value(value)) };
            return Some(Ok(response.encode_to_vec()));
        }

        if is("maestro_pw.Maestro/WriteSetting") {
            let message = WriteSettingMsg::decode(&request.payload[..]).unwrap();

            let value = match message.value_oneof? {
                write_setting_msg::ValueOneof::Setting(value) => value,
                write_setting_msg::ValueOneof::TransientState(state) => {
                    let Some(transient_state::ValueOneof::MicMute(state)) = state.value_oneof else {
                        panic!("unexpected state: {state:?}");
                    };

                    *self.mic_mute.lock().unwrap() = state;
                    *self.overrides.lock().unwrap() += u32::from(state.call_controllable);
                    return self.done(request);
                },
            };

            match value.value_oneof.unwrap().into() {
                SettingValue::GestureControl(hold) => *self.hold.lock().unwrap() = hold,
                SettingValue::OttsMode(mode) => *self.test_mode.lock().unwrap() = mode != 0,
                value => panic!("unexpected value: {value:?}"),
            }
            return Some(Ok(Vec::new()));
        }

        if is("maestro_pw.Multipoint/ForceMultipointSwitch") {
            let message = ForceMultipointSwitchMsg::decode(&request.payload[..]).unwrap();
            *self.switching_allowed.lock().unwrap() = message.allow_switching;
            return Some(Ok(Vec::new()));
        }

        if is("maestro_pw.HeadGesture/StartDetection") || is("maestro_pw.HeadGesture/EndDetection") {
            *self.detecting.lock().unwrap() = is("maestro_pw.HeadGesture/StartDetection");
            return self.done(request);
        }

        if is("maestro_pw.EartipFitTest/StartTest") || is("maestro_pw.EartipFitTest/EndTest") {
            return Some(Ok(Vec::new()));
        }

        if is("maestro_pw.Maestro/GetHardwareInfo") {
            let other = request.channel_id != CHANNEL;
            if other && let Err(status) = *self.other_bud.lock().unwrap() {
                return Some(Err(status));
            }

            let config = HardwareConfig {
                left: if other { "left".into() } else { String::new() },
                right: if other { String::new() } else { "right".into() },
                ..Default::default()
            };
            return Some(Ok(HardwareInfo { fatp_config: Some(config), ..Default::default() }.encode_to_vec()));
        }

        // A subscription.
        None
    }

    /// Response to a request that has changed something.
    fn done(&self, request: &RpcPacket) -> Option<Result<Vec<u8>, Status>> {
        let mut delayed = self.delayed.lock().unwrap();

        if *delayed > 0 {
            *delayed -= 1;

            let response = RpcPacket { r#type: PacketType::Response.into(), payload: Vec::new(), ..request.clone() };
            let responses = self.responses.clone();
            tokio::spawn(async move {
                tokio::time::sleep(DELAY).await;
                let _ = responses.send((Instant::now(), response));
            });
            return None;
        }

        Some(Ok(Vec::new()))
    }
}
