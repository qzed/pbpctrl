//! Simulated buds for tests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use maestro::protocol::codec::Codec;
use maestro::protocol::types::{self, read_setting_msg, settings_rsp, write_setting_msg};
use maestro::protocol::types::{ForceMultipointSwitchMsg, ReadSettingMsg, SettingsRsp, WriteSettingMsg};
use maestro::pwrpc::client::Client;
use maestro::pwrpc::id::Path;
use maestro::pwrpc::types::{PacketType, RpcPacket};
use maestro::service::settings::{self, GestureControl, RegularActionTarget, SettingValue};
use prost::Message;
use tokio::time::Instant;

use crate::Service;


/// Channel between this host and the right bud.
const CHANNEL: u32 = 19;

/// Time until the response to a request arrives.
pub const LATENCY: Duration = Duration::from_millis(50);

pub struct Buds {
    pub hold: Mutex<GestureControl>,

    /// Whether the buds are in the mode for the eartip fit test.
    pub test_mode: Mutex<bool>,

    /// Whether the buds may switch audio to another device.
    pub switching_allowed: Mutex<bool>,

    /// Whether the buds do not respond any more, and ignore requests.
    pub silent: Mutex<bool>,
}

impl Buds {
    /// Connect to the buds. They respond to each request, in order.
    pub fn connect() -> (Service, Arc<Buds>) {
        let hold = GestureControl { left: RegularActionTarget::AncControl, right: RegularActionTarget::AncControl };

        let buds = Arc::new(Buds {
            hold: Mutex::new(hold),
            test_mode: Mutex::new(false),
            switching_allowed: Mutex::new(true),
            silent: Mutex::new(false),
        });

        let (local, remote) = tokio::io::duplex(65536);
        let mut client = Client::new(Codec::new().wrap(local));
        let service = Service::new(client.handle(), CHANNEL);
        tokio::spawn(async move { client.run().await });

        let (mut sink, mut requests) = Codec::new().wrap(remote).split();
        let (responses, mut delayed) = tokio::sync::mpsc::unbounded_channel();

        tokio::spawn({
            let buds = buds.clone();
            async move {
                while let Some(Ok(request)) = requests.next().await {
                    let is_request = request.r#type == i32::from(PacketType::Request);

                    if is_request && !*buds.silent.lock().unwrap() && let Some(payload) = buds.handle(&request) {
                        let response = RpcPacket { r#type: PacketType::Response.into(), payload, ..request };
                        let _ = responses.send((Instant::now() + LATENCY, response));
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

    /// Payload of the response to a request, if there is any.
    fn handle(&self, request: &RpcPacket) -> Option<Vec<u8>> {
        let is = |path: &str| {
            let path = Path::new(path);
            request.service_id == path.service().hash() && request.method_id == path.method().hash()
        };

        if is("maestro_pw.Maestro/ReadSetting") {
            let message = ReadSettingMsg::decode(&request.payload[..]).unwrap();
            let Some(read_setting_msg::ValueOneof::SettingsId(id)) = message.value_oneof else { return None };

            let value = match settings::SettingId::from(id) {
                settings::SettingId::GestureControl => SettingValue::GestureControl(*self.hold.lock().unwrap()),
                settings::SettingId::SumToMono => SettingValue::SumToMono(true),
                settings::SettingId::MultipointEnable => SettingValue::MultipointEnable(true),
                id => panic!("unexpected setting: {id:?}"),
            };

            let value = types::SettingValue { value_oneof: Some(value.into()) };
            let response = SettingsRsp { value_oneof: Some(settings_rsp::ValueOneof::Value(value)) };
            return Some(response.encode_to_vec());
        }

        if is("maestro_pw.Maestro/WriteSetting") {
            let message = WriteSettingMsg::decode(&request.payload[..]).unwrap();
            let Some(write_setting_msg::ValueOneof::Setting(value)) = message.value_oneof else { return None };

            match value.value_oneof.unwrap().into() {
                SettingValue::GestureControl(hold) => *self.hold.lock().unwrap() = hold,
                SettingValue::OttsMode(mode) => *self.test_mode.lock().unwrap() = mode != 0,
                value => panic!("unexpected value: {value:?}"),
            }
            return Some(Vec::new());
        }

        if is("maestro_pw.Multipoint/ForceMultipointSwitch") {
            let message = ForceMultipointSwitchMsg::decode(&request.payload[..]).unwrap();
            *self.switching_allowed.lock().unwrap() = message.allow_switching;
            return Some(Vec::new());
        }

        // Subscriptions never report anything.
        None
    }
}
