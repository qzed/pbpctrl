//! High-level access to information and settings.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use std::collections::VecDeque;

use futures::{Stream, StreamExt};
use maestro::protocol::addr::{self, Peer};
use maestro::protocol::types::{
    settings_rsp, DosimeterLiveDbMsg, HardwareConfig, HardwareInfo, QuietModeStatusEvent,
    DeviceBatteryInfo, RuntimeInfo, SettingsRsp, SoftwareInfo,
};
use maestro::pwrpc::client::ClientHandle;
use maestro::pwrpc::Status;
use maestro::service::{DosimeterService, MaestroService, MultipointService};
use maestro::protocol::types::DosimeterSummary;
use maestro::service::settings::{self as raw, EqBands};
use maestro::service::state::{self, StateValue as TransientState};
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::settings::{InvalidValue, SettingId, SettingValue};
use crate::shared::{Shared, Subscription, Update, Updates};
use crate::states::{StateId, StateValue};
use crate::types::{Battery, EqBand, Event, Model, EQ_BANDS, EQ_GAIN_RANGE};


/// Default time limit for requests the buds are expected to answer right
/// away. The buds sometimes stop responding without closing the connection.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Time limit for requests to the other bud, which does not respond if it is
/// not connected, e.g. while in the closed case.
const OTHER_BUD_TIMEOUT: Duration = Duration::from_secs(2);

/// Time to wait for the current volume. While something is played, the buds
/// report it about once a second. The Pixel Buds Pro do not report anything
/// otherwise.
const VOLUME_TIMEOUT: Duration = Duration::from_secs(2);

/// Time to wait before subscribing again to changes of settings if the
/// subscription ends. Doubles each time, up to [`RESUBSCRIBE_DELAY_MAX`].
const RESUBSCRIBE_DELAY: Duration = Duration::from_secs(1);

/// Longest time to wait before subscribing again. A subscription that lasts
/// at least this long is considered to work.
const RESUBSCRIBE_DELAY_MAX: Duration = Duration::from_secs(300);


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

    /// The information is not available right now, e.g. because a bud is
    /// in the closed case.
    Unavailable,

    /// The value cannot be sent to the buds.
    InvalidValue,

    /// The buds stopped reporting something, although the connection still
    /// works.
    Ended,

    /// Audio has not been switched to this device, although the buds have
    /// accepted that, e.g. because the other device keeps playing.
    NotSwitched,

    /// The operation has been stopped before it completed.
    Cancelled,
}

impl Error {
    /// Whether the connection has been lost, after which the buds need to be
    /// connected again.
    pub fn is_connection_lost(&self) -> bool {
        match self {
            Self::Rpc(err) => err.is_connection_lost(),
            _ => false,
        }
    }

    /// Whether the buds could not be reached: the connection has been lost, or
    /// they did not respond.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::NoResponse) || self.is_connection_lost()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // The details are in the source.
            Self::Rpc(err) => match err.code() {
                Status::FailedPrecondition => write!(f, "the buds refused this in their current state"),
                _ if self.is_connection_lost() => write!(f, "the connection to the buds has been lost"),
                _ => write!(f, "the request to the buds failed"),
            },
            Self::NoResponse => write!(f, "the buds did not respond, try reconnecting them"),
            Self::NoData => write!(f, "the buds did not send the requested information"),
            Self::NoChannel(peer) => write!(f, "no channel available for {peer:?}"),
            Self::Unsupported => write!(f, "not supported by the buds"),
            Self::Unavailable => write!(f, "not available right now"),
            Self::InvalidValue => write!(f, "invalid value"),
            Self::Ended => write!(f, "the buds stopped reporting"),
            Self::NotSwitched => write!(f, "the buds did not switch audio to this device"),
            Self::Cancelled => write!(f, "cancelled"),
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

struct State {
    model: OnceCell<Model>,
    supported: OnceCell<Vec<SettingId>>,

    /// Held while changing the hold gesture of one bud, which reads and writes
    /// the ones of both.
    hold: tokio::sync::Mutex<()>,

    // The buds end a subscription when subscribing to the same stream again,
    // so each stream is shared.
    runtime_info: Shared<RuntimeInfo>,
    settings_changes: Shared<SettingsRsp>,
    quiet_mode_status: Shared<QuietModeStatusEvent>,
    live_db: Shared<DosimeterLiveDbMsg>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            model: OnceCell::new(),
            supported: OnceCell::new(),
            hold: Default::default(),
            runtime_info: Shared::new(true),
            settings_changes: Shared::new(false),
            quiet_mode_status: Shared::new(true),
            live_db: Shared::new(true),
        }
    }
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("model", &self.model)
            .field("supported", &self.supported)
            .finish_non_exhaustive()
    }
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
    /// the case, so this also asks the other bud and fills in what is missing.
    /// That may not be possible, e.g. if it is in the closed case.
    pub async fn hardware_info(&self) -> Result<HardwareInfo, Error> {
        let mut info = self.call(self.maestro().get_hardware_info()).await?;

        let other = match self.connected_bud() {
            Some(Peer::LeftBtCore) => Peer::RightBtCore,
            _ => Peer::LeftBtCore,
        };

        let read = async {
            let mut service = MaestroService::new(self.handle.clone(), self.channel_for(other)?);

            tokio::time::timeout(OTHER_BUD_TIMEOUT, service.get_hardware_info()).await
                .map_err(|_| Error::NoResponse)?
                .map_err(Error::from)
        };

        match read.await {
            Ok(other) => {
                info.fatp_config = merge_hardware_config(info.fatp_config, other.fatp_config);
                info.smt_config = merge_hardware_config(info.smt_config, other.smt_config);
            },
            Err(err) if err.is_connection_lost() => return Err(err),
            Err(err) => tracing::debug!(?other, "failed to get hardware info of the other bud: {err}"),
        }

        Ok(info)
    }

    /// Current runtime info: battery, placement, and low latency mode.
    pub async fn runtime_info(&self) -> Result<RuntimeInfo, Error> {
        self.timed(first(self.subscribe_to_runtime_info()?)).await
    }

    /// Runtime info, starting with the current one. Shared by all
    /// subscribers: subscribing to a stream of the buds directly ends the
    /// subscriptions of this service.
    pub fn subscribe_to_runtime_info(&self) -> Result<Subscription<RuntimeInfo>, Error> {
        self.state.runtime_info.subscribe(|| self.maestro().subscribe_to_runtime_info())
    }

    /// Changes of settings and transient states. Shared like
    /// [`Self::subscribe_to_runtime_info`].
    pub fn subscribe_to_settings_changes(&self) -> Result<Subscription<SettingsRsp>, Error> {
        self.state.settings_changes.subscribe(|| self.maestro().subscribe_to_settings_changes())
    }

    /// Whether another connected device is playing, starting with the
    /// current status. Shared like [`Self::subscribe_to_runtime_info`].
    pub fn subscribe_to_quiet_mode_status(&self) -> Result<Subscription<QuietModeStatusEvent>, Error> {
        self.state.quiet_mode_status.subscribe(|| self.multipoint().subscribe_to_quiet_mode_status())
    }

    fn quiet_mode_updates(&self) -> Result<Updates<QuietModeStatusEvent>, Error> {
        self.state.quiet_mode_status.updates(|| self.multipoint().subscribe_to_quiet_mode_status())
    }

    pub(crate) fn multipoint(&self) -> MultipointService {
        MultipointService::new(self.handle.clone(), self.channel)
    }

    /// Current sound levels, starting with the current ones. Shared like
    /// [`Self::subscribe_to_runtime_info`].
    pub fn subscribe_to_live_db(&self) -> Result<Subscription<DosimeterLiveDbMsg>, Error> {
        self.state.live_db.subscribe(|| {
            DosimeterService::new(self.handle.clone(), self.channel).subscribe_to_live_db()
        })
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

    /// Changes reported by the buds. Starts with the current battery levels and
    /// the states that are reported, see [`StateId::notifies`], and then only
    /// reports changes. Ends when the buds stop reporting, usually because the
    /// connection has been lost.
    ///
    /// If only the changes of settings end, subscribes to them again and
    /// reports [`Event::Missed`]. Same for whether another device is playing,
    /// but without that event, as this is reported when subscribing again.
    pub fn events(&self) -> Result<impl Stream<Item = Result<Event, Error>> + Unpin + use<>, Error> {
        let runtime = self.subscribe_to_runtime_info()?;

        let service = self.clone();
        let settings = Resubscribing::subscribe(move || {
            service.state.settings_changes.updates(|| service.maestro().subscribe_to_settings_changes())
        })?;

        let service = self.clone();
        let quiet_mode = Resubscribing::subscribe(move || service.quiet_mode_updates())?;

        let state = Subscriptions {
            runtime,
            settings,
            quiet_mode,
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

    /// States the buds support, see [`StateId::supported`].
    pub async fn supported_states(&self) -> Result<&'static [StateId], Error> {
        Ok(StateId::supported(self.model().await?))
    }

    /// Read a state. Fails with [`Error::Unavailable`] if it is not available
    /// right now, e.g. the volume while nothing is played.
    pub async fn state(&self, id: StateId) -> Result<StateValue, Error> {
        self.read_state(id, &mut StateCache::default()).await
    }

    /// Read several states, in the given order. Reads what they share once,
    /// e.g. the sound exposure tracked by a bud. If a bud does not respond,
    /// its other values fail with [`Error::Unavailable`] without asking it
    /// again. If the buds do not respond at all any more, the remaining states
    /// fail without asking for them.
    pub async fn states(&self, ids: &[StateId]) -> Vec<Result<StateValue, Error>> {
        self.states_until(ids, &mut Silence::default()).await
    }

    pub(crate) async fn states_until(
        &self,
        ids: &[StateId],
        silence: &mut Silence,
    ) -> Vec<Result<StateValue, Error>> {
        let mut cache = StateCache::default();
        let mut values = Vec::with_capacity(ids.len());

        for id in ids {
            values.push(silence.read(self.read_state(*id, &mut cache)).await);
        }

        values
    }

    async fn read_state(&self, id: StateId, cache: &mut StateCache) -> Result<StateValue, Error> {
        match id {
            StateId::LeftInCase | StateId::RightInCase | StateId::LowLatency => {
                let info = self.runtime_info().await?;
                let placement = info.placement.as_ref().ok_or(Error::NoData)?;
                let [left, right] = in_case(&info);

                match id {
                    StateId::LeftInCase => left.map(StateValue::LeftInCase).ok_or(Error::Unavailable),
                    StateId::RightInCase => right.map(StateValue::RightInCase).ok_or(Error::Unavailable),
                    _ => Ok(StateValue::LowLatency(placement.low_latency_mode)),
                }
            },
            StateId::OtherDevicePlaying => {
                let status = self.timed(first(self.subscribe_to_quiet_mode_status()?)).await?;
                Ok(StateValue::OtherDevicePlaying(status.quiet))
            },
            StateId::Volume => self.current_volume().await,
            StateId::LeftDailyExposure
            | StateId::LeftWeeklyExposure
            | StateId::LeftDailyDose
            | StateId::LeftWeeklyDose => {
                let summary = self.cached_exposure(Peer::LeftBtCore, &mut cache.left).await?;

                let value = match id {
                    StateId::LeftDailyExposure => StateValue::LeftDailyExposure(daily_percent(summary)),
                    StateId::LeftWeeklyExposure => StateValue::LeftWeeklyExposure(weekly_percent(summary)),
                    StateId::LeftDailyDose => StateValue::LeftDailyDose(to_pa2h(summary.daily_exposure())),
                    _ => StateValue::LeftWeeklyDose(to_pa2h(summary.weekly_exposure())),
                };

                Ok(value)
            },
            StateId::RightDailyExposure
            | StateId::RightWeeklyExposure
            | StateId::RightDailyDose
            | StateId::RightWeeklyDose => {
                let summary = self.cached_exposure(Peer::RightBtCore, &mut cache.right).await?;

                let value = match id {
                    StateId::RightDailyExposure => StateValue::RightDailyExposure(daily_percent(summary)),
                    StateId::RightWeeklyExposure => StateValue::RightWeeklyExposure(weekly_percent(summary)),
                    StateId::RightDailyDose => StateValue::RightDailyDose(to_pa2h(summary.daily_exposure())),
                    _ => StateValue::RightWeeklyDose(to_pa2h(summary.weekly_exposure())),
                };

                Ok(value)
            },
        }
    }

    /// Current volume. Fails with [`Error::Unavailable`] while nothing is
    /// played.
    pub(crate) async fn current_volume(&self) -> Result<StateValue, Error> {
        let live = tokio::time::timeout(VOLUME_TIMEOUT, first(self.subscribe_to_live_db()?)).await
            .map_err(|_| Error::Unavailable)??;

        live.volume_db().map(StateValue::Volume).ok_or(Error::Unavailable)
    }

    /// Sound exposure tracked by the given bud, read once. Fails with
    /// [`Error::Unavailable`] if reading it has failed before.
    async fn cached_exposure<'a>(
        &self,
        bud: Peer,
        cache: &'a mut Option<Option<DosimeterSummary>>,
    ) -> Result<&'a DosimeterSummary, Error> {
        if cache.is_none() {
            let summary = self.exposure(bud).await;
            *cache = Some(summary.as_ref().ok().cloned());
            summary?;
        }

        cache.as_ref().and_then(Option::as_ref).ok_or(Error::Unavailable)
    }

    /// Sound exposure tracked by the given bud. Fails with
    /// [`Error::Unavailable`] if the bud does not respond, e.g. because it
    /// is in the closed case.
    async fn exposure(&self, bud: Peer) -> Result<DosimeterSummary, Error> {
        let mut service = DosimeterService::new(self.handle.clone(), self.channel_for(bud)?);

        tokio::time::timeout(OTHER_BUD_TIMEOUT, service.fetch_daily_summaries()).await
            .map_err(|_| Error::Unavailable)?
            .map_err(Error::from)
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

    /// Read several settings, in the given order. Settings stored together,
    /// e.g. both touch and hold gestures, are read once. If the buds do not
    /// respond any more, the remaining ones fail without asking for them.
    pub async fn get_many(&self, ids: &[SettingId]) -> Vec<Result<SettingValue, Error>> {
        self.get_many_until(ids, &mut Silence::default()).await
    }

    pub(crate) async fn get_many_until(
        &self,
        ids: &[SettingId],
        silence: &mut Silence,
    ) -> Vec<Result<SettingValue, Error>> {
        let mut read: Vec<(raw::SettingId, raw::SettingValue)> = Vec::new();
        let mut results = Vec::with_capacity(ids.len());

        for id in ids {
            let Some(raw_id) = id.raw() else {
                results.push(silence.read(self.get(*id)).await);
                continue;
            };

            let value = match read.iter().find(|(r, _)| *r == raw_id) {
                Some((_, value)) => Ok(value.clone()),
                None => silence.read(self.read_raw(raw_id)).await
                    .inspect(|value| read.push((raw_id, value.clone()))),
            };

            results.push(value.and_then(|value| id.decode(&value).ok_or(Error::NoData)));
        }

        results
    }

    /// Change a setting. Settings that the buds store together, e.g. the
    /// hold gesture of both buds, are read and written as a whole.
    pub async fn set(&self, value: SettingValue) -> Result<(), Error> {
        if let Some(value) = value.to_raw() {
            return self.write_raw(value).await;
        }

        match value {
            SettingValue::HoldLeft(action) => self.set_hold(action, true).await,
            SettingValue::HoldRight(action) => self.set_hold(action, false).await,
            SettingValue::BedtimeModeActive(on) => {
                self.call_setting(self.maestro().write_state(TransientState::BedtimeMode(on))).await
            },
            _ => Err(Error::InvalidValue),
        }
    }

    async fn set_hold(&self, action: raw::RegularActionTarget, left: bool) -> Result<(), Error> {
        if let raw::RegularActionTarget::Unknown(_) = action {
            return Err(Error::InvalidValue);
        }

        let _guard = self.state.hold.lock().await;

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
        Ok(EQ_BANDS.iter().zip(eq_gains(&bands)).map(|(name, gain)| EqBand { name, gain }).collect())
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
    pub(crate) async fn call<T>(&self, request: impl Future<Output = Result<T, maestro::pwrpc::Error>>) -> Result<T, Error> {
        self.timed(async { request.await.map_err(Error::from) }).await
    }

    /// Wait for the result within the time limit for requests.
    pub(crate) async fn timed<T>(&self, request: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        tokio::time::timeout(self.timeout, request).await
            .map_err(|_| Error::NoResponse)?
    }
}

/// Gains of the custom EQ, in the order of [`EQ_BANDS`].
fn eq_gains(bands: &EqBands) -> [f32; EQ_BANDS.len()] {
    [bands.low_bass(), bands.bass(), bands.mid(), bands.treble(), bands.upper_treble()]
}

/// First item of a subscription: the current state, which the buds send
/// right after subscribing.
async fn first<T>(mut subscription: Subscription<T>) -> Result<T, Error> {
    subscription.next().await.unwrap_or(Err(Error::Ended))
}

/// Used when reading several values, to not wait for each of them if the
/// buds do not respond any more.
#[derive(Debug, Default)]
pub(crate) struct Silence {
    /// Number of consecutive reads without response.
    count: u32,
}

impl Silence {
    /// Number of reads without response after which others are not tried.
    const LIMIT: u32 = 2;

    /// Read something, or fail as if it timed out if the last ones did.
    pub async fn read<T>(&mut self, read: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        if self.count >= Self::LIMIT {
            return Err(Error::NoResponse);
        }

        let result = read.await;

        match &result {
            Err(Error::NoResponse) => self.count += 1,
            // Not necessarily asked.
            Err(Error::Unsupported | Error::Unavailable | Error::NoChannel(_)) => {},
            _ => self.count = 0,
        }

        result
    }
}

/// States read once when reading several, see [`Service::states`].
#[derive(Default)]
struct StateCache {
    /// Sound exposure tracked by each bud, `Some(None)` if it did not respond.
    left: Option<Option<DosimeterSummary>>,
    right: Option<Option<DosimeterSummary>>,
}

/// Sound dose in Pa²h.
fn to_pa2h(exposure: f32) -> f32 {
    exposure * DosimeterSummary::EXPOSURE_TO_PA2H
}

/// Whether the left and right bud are in the case, if known.
///
/// The buds report a bud in the closed case as not in the case, as they
/// cannot reach it, and leave out its battery level. Its placement is not
/// known then. A bud that is out of the case always has a battery level.
fn in_case(info: &RuntimeInfo) -> [Option<bool>; 2] {
    let Some(placement) = &info.placement else {
        return [None, None];
    };

    let known = |in_case: bool, battery: Option<&Option<DeviceBatteryInfo>>| match battery {
        Some(None) if !in_case => None,
        _ => Some(in_case),
    };

    let battery = info.battery_info.as_ref();
    [
        known(placement.left_bud_in_case, battery.map(|b| &b.left)),
        known(placement.right_bud_in_case, battery.map(|b| &b.right)),
    ]
}

/// Exposure in the last 24 hours, in percent of the recommended limit.
fn daily_percent(summary: &DosimeterSummary) -> f32 {
    summary.daily_exposure() / DosimeterSummary::DAILY_EXPOSURE_LIMIT * 100.0
}

/// Exposure in the last seven days, in percent of the recommended limit.
fn weekly_percent(summary: &DosimeterSummary) -> f32 {
    summary.weekly_exposure() / DosimeterSummary::WEEKLY_EXPOSURE_LIMIT * 100.0
}

struct Subscriptions {
    runtime: Subscription<RuntimeInfo>,
    settings: Resubscribing<SettingsRsp>,
    quiet_mode: Resubscribing<QuietModeStatusEvent>,
    state: SubscriptionState,
}

/// Items of a shared subscription, subscribed to again if that ends.
struct Resubscribing<T> {
    subscribe: Box<dyn FnMut() -> Result<Updates<T>, Error> + Send>,
    state: ResubscribingState<T>,

    /// Time to wait before subscribing again.
    delay: Duration,
}

enum ResubscribingState<T> {
    Subscribed { updates: Updates<T>, since: Instant },

    /// Subscribe again at the given time.
    Ended(Instant),

    /// The buds do not report this.
    Unsupported,
}

impl<T> Resubscribing<T> {
    fn subscribe(
        mut subscribe: impl FnMut() -> Result<Updates<T>, Error> + Send + 'static,
    ) -> Result<Self, Error> {
        let updates = subscribe()?;

        Ok(Self {
            subscribe: Box::new(subscribe),
            state: ResubscribingState::Subscribed { updates, since: Instant::now() },
            delay: RESUBSCRIBE_DELAY,
        })
    }

    /// The next item. Never completes if there will not be any. Can be aborted
    /// without losing any.
    async fn next(&mut self) -> Update<T> {
        loop {
            match &mut self.state {
                ResubscribingState::Subscribed { updates, since } => {
                    let err = match updates.next().await {
                        Some(Ok(update)) => return update,
                        Some(Err(err)) => Some(err),
                        None => None,
                    };

                    if let Some(Error::Rpc(err)) = &err
                        && matches!(err.code(), Status::NotFound | Status::Unimplemented)
                    {
                        tracing::debug!("the buds do not support a subscription: {err}");
                        self.state = ResubscribingState::Unsupported;
                        continue;
                    }

                    // If the connection has been lost, the runtime info
                    // reports it before subscribing again.
                    tracing::debug!(?err, "the buds ended a subscription");
                    if since.elapsed() >= RESUBSCRIBE_DELAY_MAX {
                        self.delay = RESUBSCRIBE_DELAY;
                    }
                    self.retry();
                },
                ResubscribingState::Ended(retry) => {
                    tokio::time::sleep_until(*retry).await;

                    match (self.subscribe)() {
                        Ok(updates) => {
                            self.state = ResubscribingState::Subscribed { updates, since: Instant::now() };
                            return Update::Missed;
                        },
                        Err(err) => {
                            tracing::debug!("failed to subscribe again: {err}");
                            self.retry();
                        },
                    }
                },
                ResubscribingState::Unsupported => std::future::pending().await,
            }
        }
    }

    /// Subscribe again later, waiting longer each time.
    fn retry(&mut self) {
        self.state = ResubscribingState::Ended(Instant::now() + self.delay);
        self.delay = (self.delay * 2).min(RESUBSCRIBE_DELAY_MAX);
    }
}

/// Events not yet returned and the last reported values, to only report
/// changes.
#[derive(Default)]
struct SubscriptionState {
    pending: VecDeque<Event>,
    battery: Option<Battery>,
    states: Vec<(StateId, Option<StateValue>)>,

    /// The buds report each change of a setting twice.
    settings: Vec<SettingValue>,
    custom_eq: Option<[f32; EQ_BANDS.len()]>,
}

impl Subscriptions {
    async fn next(&mut self) -> Option<Result<Event, Error>> {
        loop {
            if let Some(event) = self.state.pending.pop_front() {
                return Some(Ok(event));
            }

            tokio::select! {
                info = self.runtime.next() => match info? {
                    Ok(info) => self.state.on_runtime_info(&info),
                    Err(err) => return Some(Err(err)),
                },
                update = self.settings.next() => match update {
                    Update::Item(rsp) => self.state.on_settings(rsp),
                    Update::Missed => self.state.on_missed(),
                },
                update = self.quiet_mode.next() => match update {
                    Update::Item(status) => self.state.on_quiet_mode(status),
                    // Followed by the current status.
                    Update::Missed => {},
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
            let [left, right] = in_case(info);

            self.on_state(StateId::LeftInCase, left.map(StateValue::LeftInCase));
            self.on_state(StateId::RightInCase, right.map(StateValue::RightInCase));
            self.on_state(StateId::LowLatency, Some(StateValue::LowLatency(placement.low_latency_mode)));
        }
    }

    fn on_quiet_mode(&mut self, status: QuietModeStatusEvent) {
        self.on_state(StateId::OtherDevicePlaying, Some(StateValue::OtherDevicePlaying(status.quiet)));
    }

    /// Report that changes of settings may have been missed. The last reports
    /// may be outdated, so do not compare with them any more.
    fn on_missed(&mut self) {
        self.settings.clear();
        self.custom_eq = None;
        self.pending.push_back(Event::Missed);
    }

    /// Report a setting unless it repeats the last report.
    fn on_setting(&mut self, value: SettingValue) {
        match self.settings.iter_mut().find(|s| s.id() == value.id()) {
            Some(last) if *last == value => return,
            Some(last) => *last = value,
            None => self.settings.push(value),
        }

        self.pending.push_back(Event::Setting(value));
    }

    /// Report a state if it has changed, or that it is not known anymore.
    fn on_state(&mut self, id: StateId, value: Option<StateValue>) {
        match self.states.iter_mut().find(|(i, _)| *i == id) {
            Some((_, last)) if *last == value => return,
            Some((_, last)) => *last = value,
            None if value.is_none() => return,
            None => self.states.push((id, value)),
        }

        self.pending.push_back(match value {
            Some(value) => Event::State(value),
            None => Event::StateUnknown(id),
        });
    }

    fn on_settings(&mut self, rsp: SettingsRsp) {
        match rsp.value_oneof {
            Some(settings_rsp::ValueOneof::Value(value)) => {
                let Some(value) = value.value_oneof.map(raw::SettingValue::from) else {
                    return;
                };

                if let raw::SettingValue::CurrentUserEq(bands) = &value {
                    let gains = eq_gains(bands);
                    if self.custom_eq.replace(gains) != Some(gains) {
                        self.pending.push_back(Event::CustomEq(gains));
                    }
                }

                for id in SettingId::for_raw(value.id()) {
                    if let Some(value) = id.decode(&value) {
                        self.on_setting(value);
                    }
                }
            },
            Some(settings_rsp::ValueOneof::TransientState(state)) => {
                if let Some(TransientState::BedtimeMode(on)) = state.value_oneof.map(TransientState::from) {
                    self.on_setting(SettingValue::BedtimeModeActive(on));
                }
            },
            None => {},
        }
    }
}

/// Whether a setting is available, based on the result of reading it. Fails if
/// the buds could not be reached.
fn is_available<T>(result: Result<T, Error>) -> Result<bool, Error> {
    match result {
        Ok(_) => Ok(true),
        Err(Error::Unsupported) => Ok(false),
        Err(err) if err.is_unreachable() => Err(err),
        Err(err) => {
            tracing::debug!("the buds do not provide a setting: {err}");
            Ok(false)
        },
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

    use maestro::service::settings::{GestureControl, RegularActionTarget};

    use crate::fake::{self, Buds, LATENCY};

    /// Settings that cannot be read are left out, unless the buds cannot be
    /// reached at all.
    #[test]
    fn test_is_available() {
        let rpc = |err| Err::<(), _>(Error::Rpc(err));

        assert!(is_available(Ok(())).unwrap());
        assert!(!is_available::<()>(Err(Error::Unsupported)).unwrap());
        assert!(!is_available(rpc(maestro::pwrpc::Error::invalid_argument("no value"))).unwrap());
        assert!(is_available(rpc(maestro::pwrpc::Error::connection_lost("closed"))).is_err());
        assert!(is_available::<()>(Err(Error::NoResponse)).is_err());
    }

    /// The hold gestures of both buds are written at once.
    #[tokio::test(start_paused = true)]
    async fn test_set_hold() {
        let (service, buds) = Buds::connect();
        let action = RegularActionTarget::AssistantQuery;

        let results = tokio::join!(
            service.set(SettingValue::HoldLeft(action)),
            service.set(SettingValue::HoldRight(action)),
        );

        assert!(matches!(results, (Ok(()), Ok(()))));
        assert_eq!(*buds.hold.lock().unwrap(), GestureControl { left: action, right: action });
    }

    /// Another device that starts or stops playing is reported.
    #[tokio::test(start_paused = true)]
    async fn test_quiet_mode() {
        let (service, buds) = Buds::connect();
        let mut events = service.events().unwrap();

        let mut report = async |quiet| {
            tokio::task::yield_now().await;
            buds.report(fake::QUIET_MODE, &QuietModeStatusEvent { quiet }).await;
            events.next().await.unwrap().unwrap()
        };

        assert_eq!(report(true).await, Event::State(StateValue::OtherDevicePlaying(true)));
        assert_eq!(report(false).await, Event::State(StateValue::OtherDevicePlaying(false)));

        // Subscribes again, which reports the current status.
        buds.end(fake::QUIET_MODE, Status::Internal).await;
        assert!(tokio::time::timeout(RESUBSCRIBE_DELAY * 2, events.next()).await.is_err());
        buds.report(fake::QUIET_MODE, &QuietModeStatusEvent { quiet: true }).await;
        assert_eq!(events.next().await.unwrap().unwrap(), Event::State(StateValue::OtherDevicePlaying(true)));
    }

    /// The other bud only adds details, so it does not matter if it fails.
    #[tokio::test(start_paused = true)]
    async fn test_hardware_info() {
        let (service, buds) = Buds::connect();

        for (other, serial) in [(Ok(()), "left"), (Err(Status::Unavailable), ""), (Err(Status::Aborted), "")] {
            *buds.other_bud.lock().unwrap() = other;
            let info = service.hardware_info().await.unwrap();
            assert_eq!(info.fatp_config.unwrap().left, serial);
        }

        // Lost while asking the other bud.
        let (info, ()) = tokio::join!(service.hardware_info(), async {
            tokio::time::sleep(LATENCY / 2).await;
            buds.disconnect().await;
        });
        assert!(info.unwrap_err().is_connection_lost());
        assert!(service.hardware_info().await.unwrap_err().is_connection_lost());
    }

    /// The buds ending a subscription does not mean that the connection has
    /// been lost.
    #[tokio::test(start_paused = true)]
    async fn test_ended() {
        let (service, buds) = Buds::connect();
        let end = async |status| buds.end(fake::QUIET_MODE, status).await;

        let (state, ()) = tokio::join!(service.state(StateId::OtherDevicePlaying), end(Status::Ok));
        assert!(matches!(state, Err(Error::Ended)));

        let (state, ()) = tokio::join!(service.state(StateId::OtherDevicePlaying), end(Status::Aborted));
        let err = state.unwrap_err();
        assert!(matches!(err, Error::Rpc(_)) && !err.is_unreachable());

        let (state, ()) = tokio::join!(service.state(StateId::OtherDevicePlaying), buds.disconnect());
        assert!(state.unwrap_err().is_connection_lost());
    }

    /// The response to an aborted request is not used for the next one.
    #[tokio::test(start_paused = true)]
    async fn test_aborted_read() {
        let (service, _buds) = Buds::connect();

        assert!(tokio::time::timeout(LATENCY / 2, service.get(SettingId::Mono)).await.is_err());

        assert_eq!(service.get(SettingId::Multipoint).await.unwrap(), SettingValue::Multipoint(true));
        assert_eq!(service.get(SettingId::Mono).await.unwrap(), SettingValue::Mono(true));
    }

    #[tokio::test(start_paused = true)]
    async fn test_volume() {
        use crate::generic::Property;
        use crate::settings::SettingId;

        let (service, buds) = Buds::connect();
        let playing = DosimeterLiveDbMsg { intensity: 1e6 };
        let silent = DosimeterLiveDbMsg { intensity: 1.6e-17 };

        let (volume, _) = tokio::join!(service.state(StateId::Volume), buds.report(fake::LIVE_DB, &playing));
        assert_eq!(volume.unwrap(), StateValue::Volume(60.0));

        // Silence, whether it is reported or not. The buds still respond.
        let (volume, _) = tokio::join!(service.state(StateId::Volume), buds.report(fake::LIVE_DB, &silent));
        assert!(matches!(volume, Err(Error::Unavailable)));

        let start = Instant::now();
        assert!(matches!(service.state(StateId::Volume).await, Err(Error::Unavailable)));
        assert_eq!(start.elapsed().as_secs(), VOLUME_TIMEOUT.as_secs());

        // Does not delay reading others.
        let start = Instant::now();
        let mono = Property::Setting(SettingId::Mono);
        let values = service.read_properties(&[mono, Property::State(StateId::Volume), mono]).await;
        assert!(matches!(values[..], [Ok(_), Err(Error::Unavailable), Ok(_)]));
        assert_eq!(start.elapsed().as_secs(), VOLUME_TIMEOUT.as_secs());
    }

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

    #[tokio::test]
    async fn test_silence() {
        let mut silence = Silence::default();
        let respond = async || Ok(());
        let time_out = async || Err::<(), _>(Error::NoResponse);

        // Only counts consecutive reads.
        assert!(silence.read(time_out()).await.is_err());
        assert!(silence.read(respond()).await.is_ok());
        assert!(silence.read(time_out()).await.is_err());
        assert!(matches!(silence.read(async { Err::<(), _>(Error::Unavailable) }).await, Err(Error::Unavailable)));
        assert!(silence.read(time_out()).await.is_err());

        // Not even tried any more.
        assert!(matches!(silence.read(respond()).await, Err(Error::NoResponse)));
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
        assert!(matches!(events[..], [Event::Battery(_), ..]));
        assert_eq!(events[1..], [
            Event::State(StateValue::LeftInCase(false)),
            Event::State(StateValue::RightInCase(true)),
            Event::State(StateValue::LowLatency(false)),
        ]);

        // Unchanged values are not reported again.
        subs.on_runtime_info(&info);
        assert!(subs.pending.is_empty());

        let info = RuntimeInfo {
            placement: Some(PlacementInfo { left_bud_in_case: true, right_bud_in_case: true, ..Default::default() }),
            ..info
        };

        subs.on_runtime_info(&info);
        let events: Vec<_> = subs.pending.drain(..).collect();
        assert_eq!(events, [Event::State(StateValue::LeftInCase(true))]);

        // In the closed case, the left bud cannot be reached: It is reported
        // as not in the case, without battery level.
        let closed = RuntimeInfo {
            battery_info: Some(BatteryInfo { left: None, ..battery }),
            placement: Some(PlacementInfo { right_bud_in_case: true, ..Default::default() }),
            ..info
        };

        subs.on_runtime_info(&closed);
        let events: Vec<_> = subs.pending.drain(..).collect();
        assert_eq!(events[1..], [Event::StateUnknown(StateId::LeftInCase)]);
        assert_eq!(in_case(&closed), [None, Some(true)]);

        // Without any battery levels, the placement is taken as reported.
        let no_battery = RuntimeInfo { battery_info: None, ..closed };
        assert_eq!(in_case(&no_battery), [Some(false), Some(true)]);

        // Taken out again.
        subs.on_runtime_info(&RuntimeInfo { placement: Some(PlacementInfo::default()), ..info });
        let events: Vec<_> = subs.pending.drain(..).collect();
        assert!(matches!(events[..], [Event::Battery(_), ..]));
        assert_eq!(events[1..], [
            Event::State(StateValue::LeftInCase(false)),
            Event::State(StateValue::RightInCase(false)),
        ]);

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

    #[tokio::test(start_paused = true)]
    async fn test_resubscribe() {
        fn failed(status: Status) -> Updates<SettingsRsp> {
            let err = Error::Rpc(maestro::pwrpc::Error::new(status, String::new()));
            futures::stream::iter([Err(err)]).boxed()
        }

        let item = || Ok(Update::Item(SettingsRsp::default()));

        // Taken from the end.
        let mut subscriptions = vec![
            Ok(failed(Status::Unimplemented)),
            Ok(futures::stream::iter([item()]).chain(futures::stream::pending()).boxed()),
            Err(Error::NoResponse),
            Ok(failed(Status::Internal)),
            Ok(futures::stream::iter([item()]).boxed()),
        ];
        let mut changes = Resubscribing::subscribe(move || subscriptions.pop().unwrap()).unwrap();
        assert!(matches!(changes.next().await, Update::Item(_)));

        // Subscribes again when it ends, waiting longer each time.
        let start = Instant::now();
        assert_eq!(changes.next().await, Update::Missed);
        assert_eq!(start.elapsed(), RESUBSCRIBE_DELAY);
        assert_eq!(changes.next().await, Update::Missed);
        assert_eq!(start.elapsed(), RESUBSCRIBE_DELAY * (1 + 2 + 4));
        assert!(matches!(changes.next().await, Update::Item(_)));

        // Aborting does not lose anything.
        assert!(tokio::time::timeout(Duration::from_secs(1), changes.next()).await.is_err());

        // Not if the buds do not support it.
        changes.state = ResubscribingState::Ended(Instant::now());
        assert_eq!(changes.next().await, Update::Missed);
        assert!(tokio::time::timeout(RESUBSCRIBE_DELAY_MAX * 2, changes.next()).await.is_err());
        assert!(matches!(changes.state, ResubscribingState::Unsupported));
    }

    #[test]
    fn test_missed() {
        let setting = SettingValue::Mono(true);
        let mut subs = SubscriptionState::default();

        subs.on_setting(setting);
        subs.on_setting(setting);
        assert_eq!(subs.pending.drain(..).collect::<Vec<_>>(), [Event::Setting(setting)]);

        // It may have been changed back and forth in the meantime.
        subs.on_missed();
        subs.on_setting(setting);
        assert_eq!(subs.pending.drain(..).collect::<Vec<_>>(), [Event::Missed, Event::Setting(setting)]);
    }
}
