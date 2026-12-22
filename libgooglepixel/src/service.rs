//! High-level access to information and settings.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use std::collections::VecDeque;

use futures::{Stream, StreamExt};
use maestro::protocol::addr::{self, Peer};
use maestro::protocol::types::{
    settings_rsp, HardwareConfig, HardwareInfo, RuntimeInfo, SettingsRsp, SoftwareInfo,
};
use maestro::pwrpc::client::{ClientHandle, StreamResponse};
use maestro::pwrpc::Status;
use maestro::service::MaestroService;
use maestro::service::settings::{self as raw, EqBands};
use maestro::service::state::{self, StateValue};
use tokio::sync::OnceCell;

use crate::settings::{self, InvalidValue, SettingId, SettingValue};
use crate::types::{Battery, EqBand, Event, Model, Placement, EQ_BANDS, EQ_GAIN_RANGE};


/// Default time limit for requests the buds are expected to answer right
/// away. The buds sometimes stop responding without closing the connection.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Time limit for requests to the other bud, which does not respond if it is
/// not connected, e.g. while in the closed case.
const OTHER_BUD_TIMEOUT: Duration = Duration::from_secs(2);


/// Error returned by [`Service`] operations.
#[derive(Debug)]
pub enum Error {
    /// Communication with the buds failed, or they rejected the request.
    Rpc(maestro::pwrpc::Error),

    /// The buds did not respond in time.
    NoResponse,

    /// The buds did not send the requested information.
    NoData,

    /// There is no channel for communicating with the given peer.
    NoChannel(Peer),

    /// The buds do not support the setting or feature.
    Unsupported,

    /// The value cannot be sent to the buds.
    InvalidValue,
}

impl Error {
    /// Whether the connection has been lost, after which the buds need to be
    /// connected again.
    pub fn is_connection_lost(&self) -> bool {
        match self {
            Self::Rpc(err) => matches!(err.code(), Status::Aborted | Status::Unavailable),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc(err) => write!(f, "{err}"),
            Self::NoResponse => write!(f, "the buds did not respond, try reconnecting them"),
            Self::NoData => write!(f, "the buds did not send the requested information"),
            Self::NoChannel(peer) => write!(f, "no channel available for {peer:?}"),
            Self::Unsupported => write!(f, "not supported by the buds"),
            Self::InvalidValue => write!(f, "invalid value"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Rpc(err) => Some(err),
            _ => None,
        }
    }
}

impl From<InvalidValue> for Error {
    fn from(_: InvalidValue) -> Self {
        Self::InvalidValue
    }
}

impl From<maestro::pwrpc::Error> for Error {
    fn from(err: maestro::pwrpc::Error) -> Self {
        Self::Rpc(err)
    }
}


/// Access to the buds via a Maestro RPC client, see [`crate::connect`].
#[derive(Debug, Clone)]
pub struct Service {
    handle: ClientHandle,
    channel: u32,
    timeout: Duration,
    state: Arc<State>,
}

#[derive(Debug, Default)]
struct State {
    model: OnceCell<Model>,
    supported: OnceCell<Vec<SettingId>>,
}

impl Service {
    pub fn new(handle: ClientHandle, channel: u32) -> Self {
        Self {
            handle,
            channel,
            timeout: DEFAULT_TIMEOUT,
            state: Arc::default(),
        }
    }

    /// Use the given time limit for requests instead of [`DEFAULT_TIMEOUT`].
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Handle of the RPC client, for services not covered here.
    pub fn handle(&self) -> &ClientHandle {
        &self.handle
    }

    /// Channel used for communicating with the bud the host is connected to.
    pub fn channel(&self) -> u32 {
        self.channel
    }

    /// The Maestro service, for requests not covered here.
    pub fn maestro(&self) -> MaestroService {
        MaestroService::new(self.handle.clone(), self.channel)
    }

    /// Bud the host is connected to, if known.
    pub fn connected_bud(&self) -> Option<Peer> {
        addr::address_for_channel(self.channel).map(|addr| addr.target())
    }

    /// Channel for communicating with the given bud or the case, via the bud
    /// the host is connected to. Some services are provided by each bud
    /// separately, e.g. the eartip fit test.
    pub fn channel_for(&self, peer: Peer) -> Result<u32, Error> {
        addr::address_for_channel(self.channel)
            .and_then(|addr| addr::channel_id(addr.source(), peer))
            .ok_or(Error::NoChannel(peer))
    }

    /// Software info, including the firmware versions of both buds and the
    /// case.
    pub async fn software_info(&self) -> Result<SoftwareInfo, Error> {
        self.call(self.maestro().get_software_info()).await
    }

    /// Hardware info, including serial numbers and hardware configurations.
    ///
    /// Each bud only knows its own configuration and potentially the one of
    /// the case, so this also asks the other bud, if connected, and fills in
    /// what is missing.
    pub async fn hardware_info(&self) -> Result<HardwareInfo, Error> {
        let mut info = self.call(self.maestro().get_hardware_info()).await?;

        let other = match self.connected_bud() {
            Some(Peer::LeftBtCore) => Peer::RightBtCore,
            _ => Peer::LeftBtCore,
        };

        let mut service = MaestroService::new(self.handle.clone(), self.channel_for(other)?);
        match tokio::time::timeout(OTHER_BUD_TIMEOUT, service.get_hardware_info()).await {
            Ok(other) => {
                let other = other?;
                info.fatp_config = merge_hardware_config(info.fatp_config, other.fatp_config);
                info.smt_config = merge_hardware_config(info.smt_config, other.smt_config);
            },
            Err(_) => tracing::debug!(?other, "other bud did not respond"),
        }

        Ok(info)
    }

    /// Current runtime info: battery, placement, and low latency mode.
    pub async fn runtime_info(&self) -> Result<RuntimeInfo, Error> {
        // The buds send the current state right after subscribing.
        let mut call = self.maestro().subscribe_to_runtime_info()?;

        self.call(async {
            call.stream().next().await
                .unwrap_or_else(|| Err(maestro::pwrpc::Error::aborted("stream terminated without item")))
        }).await
    }

    /// Battery levels of the buds and the case.
    pub async fn battery(&self) -> Result<Battery, Error> {
        let info = self.runtime_info().await?;
        let battery = info.battery_info.ok_or(Error::NoData)?;
        Ok(Battery::from_info(&battery))
    }

    /// Model of the buds. Only read once per service and its clones.
    pub async fn model(&self) -> Result<Model, Error> {
        let model = self.state.model.get_or_try_init(|| async {
            let info = self.call(self.maestro().get_hardware_info()).await?;
            Ok::<_, Error>(Model::from_device_type(info.device_type))
        }).await?;

        Ok(*model)
    }

    /// Changes reported by the buds. Starts with the current battery levels,
    /// placement, and low latency mode, and then only reports changes. Ends
    /// when the buds stop reporting, usually because the connection has been
    /// lost.
    pub fn events(&self) -> Result<impl Stream<Item = Result<Event, Error>> + Unpin + use<>, Error> {
        let mut service = self.maestro();
        let runtime = service.subscribe_to_runtime_info()?;
        let settings = service.subscribe_to_settings_changes()?;

        let state = Subscriptions {
            runtime,
            settings: Some(settings),
            state: SubscriptionState::default(),
        };

        let events = futures::stream::unfold(state, |mut state| async move {
            let event = state.next().await?;
            Some((event, state))
        });

        Ok(Box::pin(events))
    }

    /// Settings the buds support. Known for verified models, see
    /// [`SettingId::supported`]. Otherwise, determined by reading each of
    /// them once, as the buds reject settings they do not know. Only
    /// determined once per service and its clones.
    pub async fn supported_settings(&self) -> Result<Vec<SettingId>, Error> {
        let supported = self.state.supported.get_or_try_init(|| async {
            if let Some(supported) = SettingId::supported(self.model().await?) {
                return Ok(supported.to_vec());
            }

            let mut supported = Vec::new();
            let mut raw_ids: Vec<(raw::SettingId, bool)> = Vec::new();

            for id in SettingId::ALL {
                let available = match id.raw() {
                    Some(raw_id) => match raw_ids.iter().find(|(r, _)| *r == raw_id) {
                        Some((_, available)) => *available,
                        None => {
                            let available = is_available(self.read_raw(raw_id).await)?;
                            raw_ids.push((raw_id, available));
                            available
                        },
                    },
                    None => is_available(self.get(id).await)?,
                };

                if available {
                    supported.push(id);
                }
            }

            Ok::<_, Error>(supported)
        }).await?;

        Ok(supported.clone())
    }

    /// Read a setting. Fails with [`Error::Unsupported`] if the buds do not
    /// know it.
    pub async fn get(&self, id: SettingId) -> Result<SettingValue, Error> {
        match id.raw() {
            Some(raw_id) => {
                let value = self.read_raw(raw_id).await?;
                id.decode(&value).ok_or(Error::NoData)
            },
            None => {
                let value = self.call_setting(self.maestro().read_state(state::id::BedtimeMode)).await?;
                Ok(SettingValue::BedtimeModeActive(value))
            },
        }
    }

    /// Change a setting. Settings that the buds store together, e.g. the
    /// hold gesture of both buds, are read and written as a whole.
    pub async fn set(&self, value: SettingValue) -> Result<(), Error> {
        if let Some(value) = value.to_raw() {
            return self.write_raw(value).await;
        }

        match value {
            SettingValue::AncGestureLoop(mode, on) => {
                let mut value = self.call_setting(self.maestro().read_setting(raw::id::AncrGestureLoop)).await?;
                settings::loop_set(&mut value, mode, on)?;
                self.write_raw(raw::SettingValue::AncrGestureLoop(value)).await
            },
            SettingValue::HoldLeft(action) => self.set_hold(action, true).await,
            SettingValue::HoldRight(action) => self.set_hold(action, false).await,
            SettingValue::BedtimeModeActive(on) => {
                self.call_setting(self.maestro().write_state(StateValue::BedtimeMode(on))).await
            },
            _ => Err(Error::InvalidValue),
        }
    }

    async fn set_hold(&self, action: raw::RegularActionTarget, left: bool) -> Result<(), Error> {
        if let raw::RegularActionTarget::Unknown(_) = action {
            return Err(Error::InvalidValue);
        }

        let mut value = self.call_setting(self.maestro().read_setting(raw::id::GestureControl)).await?;
        if left {
            value.left = action;
        } else {
            value.right = action;
        }

        self.write_raw(raw::SettingValue::GestureControl(value)).await
    }

    /// Bands of the custom EQ.
    pub async fn custom_eq(&self) -> Result<Vec<EqBand>, Error> {
        let bands = self.call_setting(self.maestro().read_setting(raw::id::CurrentUserEq)).await?;
        let gains = [bands.low_bass(), bands.bass(), bands.mid(), bands.treble(), bands.upper_treble()];

        Ok(EQ_BANDS.iter().zip(gains).map(|(name, gain)| EqBand { name, gain }).collect())
    }

    /// Change the gains of the custom EQ, in dB, one for each band of
    /// [`Service::custom_eq`], see [`EQ_GAIN_RANGE`].
    pub async fn set_custom_eq(&self, gains: &[f32]) -> Result<(), Error> {
        let &[low_bass, bass, mid, treble, upper_treble] = gains else {
            return Err(Error::InvalidValue);
        };

        if gains.iter().any(|g| !EQ_GAIN_RANGE.contains(g)) {
            return Err(Error::InvalidValue);
        }

        let bands = EqBands::new(low_bass, bass, mid, treble, upper_treble);
        self.write_raw(raw::SettingValue::CurrentUserEq(bands)).await
    }

    async fn read_raw(&self, id: raw::SettingId) -> Result<raw::SettingValue, Error> {
        self.call_setting(self.maestro().read_setting_var(id)).await
    }

    async fn write_raw(&self, value: raw::SettingValue) -> Result<(), Error> {
        self.call_setting(self.maestro().write_setting(value)).await
    }

    /// Run a setting request, which the buds reject with status "unknown" if
    /// they do not support the setting.
    async fn call_setting<T>(&self, request: impl Future<Output = Result<T, maestro::pwrpc::Error>>) -> Result<T, Error> {
        match self.call(request).await {
            Err(Error::Rpc(err)) if err.code() == Status::Unknown => Err(Error::Unsupported),
            result => result,
        }
    }

    /// Run a request with the time limit.
    async fn call<T>(&self, request: impl Future<Output = Result<T, maestro::pwrpc::Error>>) -> Result<T, Error> {
        tokio::time::timeout(self.timeout, request).await
            .map_err(|_| Error::NoResponse)?
            .map_err(Error::from)
    }
}

struct Subscriptions {
    runtime: StreamResponse<RuntimeInfo>,
    settings: Option<StreamResponse<SettingsRsp>>,
    state: SubscriptionState,
}

/// Events not yet returned and the last reported values, to only report
/// changes.
#[derive(Default)]
struct SubscriptionState {
    pending: VecDeque<Event>,
    battery: Option<Battery>,
    placement: Option<Placement>,
    low_latency: Option<bool>,
}

impl Subscriptions {
    async fn next(&mut self) -> Option<Result<Event, Error>> {
        loop {
            if let Some(event) = self.state.pending.pop_front() {
                return Some(Ok(event));
            }

            let settings = async {
                match &mut self.settings {
                    Some(settings) => settings.stream().next().await,
                    None => std::future::pending().await,
                }
            };

            tokio::select! {
                info = async { self.runtime.stream().next().await } => match info? {
                    Ok(info) => self.state.on_runtime_info(&info),
                    Err(err) => return Some(Err(err.into())),
                },
                rsp = settings => match rsp {
                    Some(Ok(rsp)) => self.state.on_settings(rsp),
                    Some(Err(err)) => {
                        // Not all buds support this. If the connection has
                        // been lost, the runtime info reports it.
                        tracing::debug!("stopped receiving setting changes: {err}");
                        self.settings = None;
                    },
                    None => self.settings = None,
                },
            }
        }
    }

}

impl SubscriptionState {
    fn on_runtime_info(&mut self, info: &RuntimeInfo) {
        if let Some(battery) = &info.battery_info {
            let battery = Battery::from_info(battery);
            if self.battery.replace(battery) != Some(battery) {
                self.pending.push_back(Event::Battery(battery));
            }
        }

        if let Some(placement) = &info.placement {
            let value = Placement::from_info(placement);
            if self.placement.replace(value) != Some(value) {
                self.pending.push_back(Event::Placement(value));
            }

            let low_latency = placement.low_latency_mode;
            if self.low_latency.replace(low_latency) != Some(low_latency) {
                self.pending.push_back(Event::LowLatencyMode(low_latency));
            }
        }
    }

    fn on_settings(&mut self, rsp: SettingsRsp) {
        match rsp.value_oneof {
            Some(settings_rsp::ValueOneof::Value(value)) => {
                let Some(value) = value.value_oneof.map(raw::SettingValue::from) else {
                    return;
                };

                for id in SettingId::for_raw(value.id()) {
                    if let Some(value) = id.decode(&value) {
                        self.pending.push_back(Event::Setting(value));
                    }
                }
            },
            Some(settings_rsp::ValueOneof::TransientState(state)) => {
                if let Some(StateValue::BedtimeMode(on)) = state.value_oneof.map(StateValue::from) {
                    self.pending.push_back(Event::Setting(SettingValue::BedtimeModeActive(on)));
                }
            },
            None => {},
        }
    }
}

/// Whether a setting is available, based on the result of reading it.
fn is_available<T>(result: Result<T, Error>) -> Result<bool, Error> {
    match result {
        Ok(_) => Ok(true),
        Err(Error::Unsupported) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Fill in values missing in the first config with the ones from the second.
fn merge_hardware_config(a: Option<HardwareConfig>, b: Option<HardwareConfig>) -> Option<HardwareConfig> {
    let (a, b) = match (a, b) {
        (Some(a), Some(b)) => (a, b),
        (a, b) => return a.or(b),
    };

    let merge = |a: String, b: String| if a.is_empty() { b } else { a };

    Some(HardwareConfig {
        left: merge(a.left, b.left),
        right: merge(a.right, b.right),
        case: merge(a.case, b.case),
    })
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_merge_hardware_config() {
        let config = |left: &str, right: &str, case: &str| HardwareConfig {
            left: left.into(), right: right.into(), case: case.into(),
        };

        let merged = merge_hardware_config(Some(config("a", "", "c")), Some(config("x", "b", "y")));
        assert_eq!(merged, Some(config("a", "b", "c")));

        assert_eq!(merge_hardware_config(None, Some(config("a", "", ""))), Some(config("a", "", "")));
        assert_eq!(merge_hardware_config(None, None), None);
    }

    #[test]
    fn test_events() {
        use maestro::protocol::types::{self, BatteryInfo, DeviceBatteryInfo, PlacementInfo};

        let mut subs = SubscriptionState::default();

        let battery = BatteryInfo {
            case: None,
            left: Some(DeviceBatteryInfo { level: 90, state: 1 }),
            right: Some(DeviceBatteryInfo { level: 80, state: 1 }),
        };
        let info = RuntimeInfo {
            battery_info: Some(battery),
            placement: Some(PlacementInfo { right_bud_in_case: true, ..Default::default() }),
            ..Default::default()
        };

        subs.on_runtime_info(&info);
        let events: Vec<_> = subs.pending.drain(..).collect();
        assert!(matches!(events[..], [Event::Battery(_), Event::Placement(_), Event::LowLatencyMode(false)]));

        // Unchanged values are not reported again.
        subs.on_runtime_info(&info);
        assert!(subs.pending.is_empty());

        let gestures = raw::SettingValue::GestureControl(raw::GestureControl {
            left: raw::RegularActionTarget::AssistantQuery,
            right: raw::RegularActionTarget::AncControl,
        });
        let rsp = SettingsRsp {
            value_oneof: Some(settings_rsp::ValueOneof::Value(types::SettingValue {
                value_oneof: Some(gestures.into()),
            })),
        };

        subs.on_settings(rsp);
        let events: Vec<_> = subs.pending.drain(..).collect();
        assert_eq!(events, [
            Event::Setting(SettingValue::HoldLeft(raw::RegularActionTarget::AssistantQuery)),
            Event::Setting(SettingValue::HoldRight(raw::RegularActionTarget::AncControl)),
        ]);
    }
}
