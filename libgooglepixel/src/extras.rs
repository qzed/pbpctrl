//! Commands and monitoring beyond settings and states: switching audio to
//! this device, the eartip fit test, head gestures, and tapping to mute
//! during calls.
//!
//! Long-running operations are stopped with a [`CancellationToken`], after
//! which they restore the normal operation of the buds before they finish.

use std::fmt;
use std::time::Duration;

use futures::{Stream, StreamExt};
use maestro::protocol::addr::Peer;
use maestro::protocol::types::{
    settings_rsp, DosimeterLiveDbMsg, EartipFitTestResult, HeadGestureResult, HeadGestureType, SettingsRsp,
};
use maestro::pwrpc::client::StreamResponse;
use maestro::service::settings::SettingValue as RawSettingValue;
use maestro::service::state::{self, MicMuteReason, MicMuteState, StateValue as TransientState};
use maestro::service::{EartipFitTestService, HeadGestureService};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::service::{Error, Service};
use crate::settings::Group;
use crate::shared::Subscription;
use crate::sound;
use crate::types::Model;


/// Time limit for restoring the normal operation of the buds.
const END_TIMEOUT: Duration = Duration::from_secs(2);


/// ID of a command the buds run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionId {
    /// Switch audio to this device, see [`Service::take_audio`].
    TakeAudio,

    /// Allow the buds to switch audio to other devices again, see
    /// [`Service::end_take_audio`].
    TakeAudioEnd,

    /// Test the seal of the eartips, see [`Service::test_eartip_fit`].
    EartipFitTest,

    /// End an eartip fit test that has not completed, see [`Service::end_eartip_fit_test`].
    EartipFitTestEnd,

    /// Stop detecting head gestures, see [`Service::end_head_gestures`].
    HeadGesturesEnd,

    /// Stop reporting taps to mute, see [`Service::end_mic_mute`].
    MicMuteEnd,
}

impl ActionId {
    pub const ALL: [ActionId; 6] = [
        ActionId::TakeAudio,
        ActionId::TakeAudioEnd,
        ActionId::EartipFitTest,
        ActionId::EartipFitTestEnd,
        ActionId::HeadGesturesEnd,
        ActionId::MicMuteEnd,
    ];

    /// Actions supported by the given model. For unknown models, the eartip
    /// fit test and head gestures are left out.
    pub fn supported(model: Model) -> &'static [ActionId] {
        match model {
            Model::PixelBudsPro2 => &Self::ALL,
            Model::PixelBudsPro => &[
                ActionId::TakeAudio,
                ActionId::TakeAudioEnd,
                ActionId::EartipFitTest,
                ActionId::EartipFitTestEnd,
            ],
            Model::Unknown(_) => &[ActionId::TakeAudio, ActionId::TakeAudioEnd, ActionId::MicMuteEnd],
        }
    }

    /// Name of this action, in kebab case.
    pub fn name(&self) -> &'static str {
        match self {
            Self::TakeAudio => "take-audio",
            Self::TakeAudioEnd => "take-audio-end",
            Self::EartipFitTest => "eartip-fit-test",
            Self::EartipFitTestEnd => "eartip-fit-test-end",
            Self::HeadGesturesEnd => "head-gestures-end",
            Self::MicMuteEnd => "mic-mute-end",
        }
    }

    /// Short human-readable name of this action.
    pub fn label(&self) -> &'static str {
        match self {
            Self::TakeAudio => "Switch audio to this device",
            Self::TakeAudioEnd => "Allow switching audio again",
            Self::EartipFitTest => "Eartip fit test",
            Self::EartipFitTestEnd => "End eartip fit test",
            Self::HeadGesturesEnd => "End head gestures",
            Self::MicMuteEnd => "End microphone mute",
        }
    }

    /// Human-readable description of this action, including what the user
    /// needs to do.
    pub fn description(&self) -> &'static str {
        match self {
            Self::TakeAudio => {
                "Switch audio to this device if another connected device is playing. The other device may pause its playback, and can take over again later on."
            },
            Self::TakeAudioEnd => {
                "Allow the buds to switch audio to other connected devices again after switching to this one has not completed, e.g. because the connection has been lost."
            },
            Self::EartipFitTest => {
                "Check the seal of the eartips, which takes up to 40 seconds. Put in both buds, make sure that they are the current audio output, set the volume to around 50%, pause any other audio, and stay still in a quiet environment while the test is running. This plays a bass-heavy sound for the duration of the test. If no sound is played, play steady music with a lot of bass instead."
            },
            Self::EartipFitTestEnd => {
                "Switch the buds back to their normal mode after an eartip fit test that has not completed, e.g. because the connection has been lost."
            },
            Self::HeadGesturesEnd => {
                "Stop detecting head gestures if that has not been possible when monitoring them has been stopped, e.g. because the connection has been lost."
            },
            Self::MicMuteEnd => {
                "Stop reporting taps to mute the microphone if that has not been possible when monitoring them has been stopped, e.g. because the connection has been lost."
            },
        }
    }

    /// Group this action belongs to.
    pub fn group(&self) -> Group {
        match self {
            Self::TakeAudio | Self::TakeAudioEnd => Group::Source,
            Self::EartipFitTest | Self::EartipFitTestEnd => Group::Wearing,
            Self::HeadGesturesEnd | Self::MicMuteEnd => Group::Calls,
        }
    }

    /// Action restoring the normal operation of the buds if this one has not
    /// completed, e.g. because the connection has been lost.
    pub fn recovery(&self) -> Option<ActionId> {
        match self {
            Self::EartipFitTest => Some(Self::EartipFitTestEnd),
            Self::TakeAudio => Some(Self::TakeAudioEnd),
            Self::TakeAudioEnd | Self::EartipFitTestEnd | Self::HeadGesturesEnd | Self::MicMuteEnd => None,
        }
    }
}

impl fmt::Display for ActionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl std::str::FromStr for ActionId {
    type Err = crate::settings::InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL.into_iter().find(|id| id.name() == s).ok_or(crate::settings::InvalidValue)
    }
}


/// ID of something to monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorId {
    /// Head gestures, see [`Service::head_gestures`].
    HeadGestures,

    /// Tapping to mute during calls, see [`Service::mic_mute`].
    MicMute,

    /// Current volume, see [`Service::volume`].
    Volume,
}

impl MonitorId {
    pub const ALL: [MonitorId; 3] = [MonitorId::HeadGestures, MonitorId::MicMute, MonitorId::Volume];

    /// Monitors supported by the given model. For unknown models, head
    /// gestures and the volume are left out.
    pub fn supported(model: Model) -> &'static [MonitorId] {
        match model {
            Model::PixelBudsPro2 => &Self::ALL,
            Model::PixelBudsPro => &[MonitorId::Volume],
            Model::Unknown(_) => &[MonitorId::MicMute],
        }
    }

    /// Name of this monitor, in kebab case.
    pub fn name(&self) -> &'static str {
        match self {
            Self::HeadGestures => "head-gestures",
            Self::MicMute => "mic-mute",
            Self::Volume => "volume",
        }
    }

    /// Short human-readable name of this monitor.
    pub fn label(&self) -> &'static str {
        match self {
            Self::HeadGestures => "Head gestures",
            Self::MicMute => "Microphone mute",
            Self::Volume => "Volume",
        }
    }

    /// Human-readable description of this monitor, including what the user
    /// needs to do.
    pub fn description(&self) -> &'static str {
        match self {
            Self::HeadGestures => {
                "Nodding and shaking the head, as detected by the buds. Put in both buds and nod or shake your head. This does not require an incoming call or notification."
            },
            Self::MicMute => {
                "Whether the microphone is muted by tapping a bud during a call. Requires the tap-to-mute setting. The buds only report taps and do not mute the microphone by themselves. Only use this during calls."
            },
            Self::Volume => {
                "Current volume of the audio played, as measured by the buds for the sound exposure. Not available while nothing is played."
            },
        }
    }

    /// Group this monitor belongs to.
    pub fn group(&self) -> Group {
        match self {
            Self::HeadGestures | Self::MicMute => Group::Calls,
            Self::Volume => Group::Hearing,
        }
    }

    /// Action restoring the normal operation of the buds if that has not been
    /// possible when stopping, e.g. because the connection has been lost.
    pub fn recovery(&self) -> Option<ActionId> {
        match self {
            Self::HeadGestures => Some(ActionId::HeadGesturesEnd),
            Self::MicMute => Some(ActionId::MicMuteEnd),
            // Nothing to end.
            Self::Volume => None,
        }
    }
}

impl fmt::Display for MonitorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl std::str::FromStr for MonitorId {
    type Err = crate::settings::InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL.into_iter().find(|id| id.name() == s).ok_or(crate::settings::InvalidValue)
    }
}


/// Verdict of the eartip fit test for a bud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitVerdict {
    Good,
    NeedsAdjustment,
    TooNoisy,

    /// The bud measured no valid values.
    Invalid,

    /// The bud did not provide a result, e.g. because it is not worn.
    NoResult,
}

impl FitVerdict {
    pub const ALL: [FitVerdict; 5] = [
        FitVerdict::Good,
        FitVerdict::NeedsAdjustment,
        FitVerdict::TooNoisy,
        FitVerdict::Invalid,
        FitVerdict::NoResult,
    ];

    /// Name of this verdict, in kebab case.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::NeedsAdjustment => "needs-adjustment",
            Self::TooNoisy => "too-noisy",
            Self::Invalid => "invalid",
            Self::NoResult => "no-result",
        }
    }

    /// Short human-readable name of this verdict.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Good => "Good",
            Self::NeedsAdjustment => "Needs adjustment",
            Self::TooNoisy => "Too noisy",
            Self::Invalid => "No valid result",
            Self::NoResult => "No result",
        }
    }

    /// What to do about this verdict.
    pub fn description(&self) -> &'static str {
        match self {
            Self::Good => "The eartip fits well.",
            Self::NeedsAdjustment => "Try reseating the bud or a different eartip.",
            Self::TooNoisy => "Try reseating the bud or a quieter environment, and run the test again.",
            Self::Invalid => "Run the test again.",
            Self::NoResult => "The bud did not respond. Make sure that it is worn, and run the test again.",
        }
    }
}

impl fmt::Display for FitVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}


/// Result of the eartip fit test for a bud.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BudFit {
    pub verdict: FitVerdict,

    /// Fit score, good if above 80 and at most 200.
    pub fit: Option<f32>,

    /// Noise score, good if at most 40.
    pub noise: Option<f32>,
}

impl BudFit {
    /// Default values used by the official app for the Pixel Buds Pro 2.
    const FIT_MIN: f32 = 80.0;
    const FIT_MAX: f32 = 200.0;
    const NOISE_MAX: f32 = 40.0;
    const INVALID: f32 = 255.0;

    fn from_result(result: Option<&EartipFitTestResult>) -> Self {
        let Some(result) = result else {
            return Self { verdict: FitVerdict::NoResult, fit: None, noise: None };
        };

        let (fit, noise) = (result.fit_score, result.noise_score);

        let verdict = if fit >= Self::INVALID || noise >= Self::INVALID {
            FitVerdict::Invalid
        } else if noise > Self::NOISE_MAX {
            FitVerdict::TooNoisy
        } else if fit > Self::FIT_MIN && fit <= Self::FIT_MAX {
            FitVerdict::Good
        } else {
            FitVerdict::NeedsAdjustment
        };

        Self { verdict, fit: Some(fit), noise: Some(noise) }
    }
}


/// Result of the eartip fit test, see [`Service::test_eartip_fit`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitTest {
    pub left: BudFit,
    pub right: BudFit,
}


/// Head gesture, see [`Service::head_gestures`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadGesture {
    pub kind: HeadGestureKind,

    /// Number of consecutive movements, where a full nod or shake (e.g.,
    /// down and up) counts as two. Not reported by all models.
    pub count: Option<u32>,
}

/// Type of head gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadGestureKind {
    Nod,
    Shake,
    Unknown(i32),
}

impl HeadGestureKind {
    /// Known gestures.
    pub const ALL: [HeadGestureKind; 2] = [HeadGestureKind::Nod, HeadGestureKind::Shake];

    /// Name of this gesture, in kebab case.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Nod => "nod",
            Self::Shake => "shake",
            Self::Unknown(_) => "unknown",
        }
    }

    /// Short human-readable name of this gesture.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Nod => "Nod",
            Self::Shake => "Shake",
            Self::Unknown(_) => "Unknown",
        }
    }

    /// Number sent by the buds.
    pub fn to_number(&self) -> i32 {
        match self {
            Self::Nod => HeadGestureType::HeadGestureNod as i32,
            Self::Shake => HeadGestureType::HeadGestureShake as i32,
            Self::Unknown(x) => *x,
        }
    }

    fn from_number(value: i32) -> Self {
        match HeadGestureType::try_from(value) {
            Ok(HeadGestureType::HeadGestureNod) => Self::Nod,
            Ok(HeadGestureType::HeadGestureShake) => Self::Shake,
            _ => Self::Unknown(value),
        }
    }
}

impl HeadGesture {
    fn from_result(result: &HeadGestureResult) -> Self {
        match &result.event {
            Some(event) => Self { kind: HeadGestureKind::from_number(event.gesture), count: Some(event.count) },
            None => Self { kind: HeadGestureKind::from_number(result.gesture), count: None },
        }
    }
}


impl Service {
    /// Switch audio to this device, if another connected device is playing.
    /// The other device may pause its playback. This does not prevent it
    /// from taking over again later on.
    ///
    /// The buds do not switch to other devices in the meantime. If they cannot
    /// be told to allow that again, this fails with the error of that, see
    /// [`Service::end_take_audio`].
    pub async fn take_audio(&self, stop: CancellationToken) -> Result<(), Error> {
        const SWITCH_TIMEOUT: Duration = Duration::from_secs(5);

        let mut service = self.multipoint();

        let switch = async {
            let mut status = self.subscribe_to_quiet_mode_status()?;

            // This also switches audio to this device.
            service.set_switching_allowed(false).await?;

            while let Some(event) = status.next().await {
                if !event?.quiet {
                    return Ok(());
                }
            }

            Err(Error::Ended)
        };

        let result = tokio::select! {
            // If they do not respond at all, ending this fails below.
            res = tokio::time::timeout(SWITCH_TIMEOUT, switch) => res.unwrap_or(Err(Error::NotSwitched)),
            _ = stop.cancelled() => Err(Error::Cancelled),
        };

        // Any other error means that the buds are back to normal.
        self.clone().with_timeout(END_TIMEOUT).end_take_audio().await?;
        result
    }

    /// Allow the buds to switch audio to other devices again after
    /// [`Service::take_audio`] has not completed, e.g. because the connection
    /// has been lost.
    pub async fn end_take_audio(&self) -> Result<(), Error> {
        self.call(self.multipoint().set_switching_allowed(true)).await
    }

    /// Test the seal of the eartips of both buds, which takes up to 40
    /// seconds. See [`ActionId::EartipFitTest`] for what the user needs to
    /// do.
    ///
    /// If `play_sound` is set, plays a bass-heavy sound on the default audio
    /// output for the duration of the test, unless built without the `sound`
    /// feature. If that fails, the test runs anyway and relies on other
    /// audio being played.
    ///
    /// If the buds cannot be told to end the test, e.g. because the connection
    /// has been lost, this fails with the error of that, and they may stay in
    /// test mode, see [`Service::end_eartip_fit_test`].
    pub async fn test_eartip_fit(&self, play_sound: bool, stop: CancellationToken) -> Result<FitTest, Error> {
        const MODE_DELAY: Duration = Duration::from_millis(1600);

        let handle = self.handle().clone();
        let mut left = EartipFitTestService::new(handle.clone(), self.channel_for(Peer::LeftBtCore)?);
        let mut right = EartipFitTestService::new(handle, self.channel_for(Peer::RightBtCore)?);

        let sound = if play_sound {
            sound::TestSound::play()
                .inspect_err(|err| tracing::warn!("could not play the test sound, play music instead: {err}"))
                .ok()
        } else {
            None
        };

        let test = async {
            self.set_test_mode(true).await?;
            tokio::time::sleep(MODE_DELAY).await;

            Ok::<_, Error>(tokio::join!(run_eartip_test(&mut left), run_eartip_test(&mut right)))
        };

        let result = tokio::select! {
            res = test => res,
            _ = stop.cancelled() => Err(Error::Cancelled),
        };

        if let Some(sound) = sound {
            sound.stop().await;
        }

        // Tests that provided a result have already ended by themselves.
        // Ending the test may fail if it is not running or if the bud is not
        // connected, so ignore any errors for that.
        let (left_done, right_done) = match &result {
            Ok((left, right)) => (left.is_ok(), right.is_ok()),
            Err(_) => (false, false),
        };

        if !left_done {
            let _ = tokio::time::timeout(END_TIMEOUT, left.end_test()).await;
        }
        if !right_done {
            let _ = tokio::time::timeout(END_TIMEOUT, right.end_test()).await;
        }

        // Any other error means that the buds are back to normal.
        self.clone().with_timeout(END_TIMEOUT).end_eartip_fit_test().await?;
        let (left, right) = result?;

        let fit = |result: Result<EartipFitTestResult, Error>| {
            let result = result.inspect_err(|err| tracing::debug!("eartip test of a bud failed: {err}")).ok();
            BudFit::from_result(result.as_ref())
        };

        Ok(FitTest { left: fit(left), right: fit(right) })
    }

    /// Switch the buds back to their normal operating mode after
    /// [`Service::test_eartip_fit`] has not completed, e.g. because the
    /// connection has been lost.
    pub async fn end_eartip_fit_test(&self) -> Result<(), Error> {
        self.set_test_mode(false).await
    }

    async fn set_test_mode(&self, on: bool) -> Result<(), Error> {
        let mut service = self.maestro();
        self.call(service.write_setting(RawSettingValue::OttsMode(on.into()))).await
    }

    /// Detect head gestures, nodding and shaking, until stopped. This does
    /// not require an incoming call or notification.
    ///
    /// The stream ends once detection has been ended after cancelling
    /// `stop`, or with an error if that failed or the buds stopped
    /// detecting. If the buds could not be reached, they may continue to
    /// detect them, see [`Service::end_head_gestures`].
    pub async fn head_gestures(
        &self,
        stop: CancellationToken,
    ) -> Result<impl Stream<Item = Result<HeadGesture, Error>> + Send + use<>, Error> {
        let mut service = HeadGestureService::new(self.handle().clone(), self.channel());

        let ending = self.clone().with_timeout(END_TIMEOUT);
        let end = move || async move { ending.end_head_gestures().await };

        let started = self.call(service.start_detection()).await;
        let end = end_if_unclear(started, end).await?;
        let call = owned(service.subscribe_to_results()?);

        Ok(until_stopped(call, stop, end, |result: HeadGestureResult| {
            tracing::debug!(?result, "received head gesture result");
            Some(HeadGesture::from_result(&result))
        }))
    }

    /// Stop detecting head gestures if [`Service::head_gestures`] could not do
    /// so, e.g. because the connection has been lost.
    pub async fn end_head_gestures(&self) -> Result<(), Error> {
        let mut service = HeadGestureService::new(self.handle().clone(), self.channel());
        self.call(service.end_detection()).await
    }

    /// Report the current volume in dB as it changes, until stopped. `None`
    /// while nothing is played. The Pixel Buds Pro only report that once the
    /// audio stops, and nothing until some is played.
    ///
    /// The stream ends after cancelling `stop`, or with an error if the buds
    /// stopped reporting.
    pub async fn volume(
        &self,
        stop: CancellationToken,
    ) -> Result<impl Stream<Item = Result<Option<f32>, Error>> + Send + use<>, Error> {
        let call = self.subscribe_to_live_db()?;

        // Nothing to end, the subscription is closed when dropped.
        let end = || async { Ok(()) };

        // Only report changes.
        let mut last = None;
        Ok(until_stopped(call, stop, end, move |live: DosimeterLiveDbMsg| {
            let volume = live.volume_db();

            (last != Some(volume)).then(|| {
                last = Some(volume);
                volume
            })
        }))
    }

    /// Report whether the microphone is muted by tapping a bud during a
    /// call, until stopped. Requires the tap-to-mute setting.
    ///
    /// The buds only report taps if they know that the call can be muted,
    /// and do not mute the microphone by themselves. Starts with the
    /// current state, which the buds keep while the connection is lost, or
    /// `muted` if they do not know it. Pass the last reported state when
    /// starting again after the connection has been lost, so that the
    /// microphone is not unmuted unexpectedly.
    ///
    /// The stream ends once the buds no longer consider the call mutable
    /// after cancelling `stop`, or with an error if that failed or the buds
    /// stopped reporting. If the buds could not be reached, they may continue
    /// to do so, see [`Service::end_mic_mute`].
    pub async fn mic_mute(
        &self,
        muted: bool,
        stop: CancellationToken,
    ) -> Result<impl Stream<Item = Result<bool, Error>> + Send + use<>, Error> {
        let call = self.subscribe_to_settings_changes()?;

        let current = self.call(self.maestro().read_state(state::id::MicMute)).await?;
        let initial = if current.call_controllable { current.muted } else { muted };

        let service = self.clone().with_timeout(END_TIMEOUT);

        // Overriding changes, see below. These would start it again if they
        // were sent after ending it.
        let overrides = TaskTracker::new();

        let end = {
            let (service, overrides) = (service.clone(), overrides.clone());
            move || async move {
                overrides.close();
                overrides.wait().await;
                service.end_mic_mute().await
            }
        };

        let started = if current.call_controllable { Ok(()) } else { self.set_mic_mute(true, muted).await };
        let end = end_if_unclear(started, end).await?;

        // Changes made by another device, e.g. because a call on a connected
        // phone has ended, are overridden to keep reporting taps.
        let mut last = initial;
        let changes = until_stopped(call, stop, end, move |rsp: SettingsRsp| {
            let Some(settings_rsp::ValueOneof::TransientState(event)) = rsp.value_oneof else {
                return None;
            };

            let Some(TransientState::MicMute(event)) = event.value_oneof.map(Into::into) else {
                return None;
            };

            tracing::debug!(?event, "received microphone mute state");

            if !event.call_controllable {
                let service = service.clone();
                overrides.spawn(async move {
                    if let Err(err) = service.set_mic_mute(true, last).await {
                        tracing::warn!("failed to restore the microphone mute state: {err}");
                    }
                });

                return None;
            }

            (event.muted != last).then(|| {
                last = event.muted;
                event.muted
            })
        });

        Ok(futures::stream::once(std::future::ready(Ok(initial))).chain(changes))
    }

    /// Tell the buds that there is no call that can be muted if
    /// [`Service::mic_mute`] could not do so, e.g. because the connection has
    /// been lost.
    pub async fn end_mic_mute(&self) -> Result<(), Error> {
        self.set_mic_mute(false, false).await
    }

    async fn set_mic_mute(&self, call_controllable: bool, muted: bool) -> Result<(), Error> {
        let state = MicMuteState { call_controllable, muted, reason: MicMuteReason::App };
        self.call(self.maestro().write_state(TransientState::MicMute(state))).await
    }
}

/// Continue if something has been started. If the buds did not respond in
/// time, they may have started it nevertheless, so end it.
async fn end_if_unclear<E, Fut>(started: Result<(), Error>, end: E) -> Result<E, Error>
where
    E: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    match started {
        Ok(()) => Ok(end),
        Err(Error::NoResponse) => Err(end().await.err().unwrap_or(Error::NoResponse)),
        Err(err) => Err(err),
    }
}

async fn run_eartip_test(service: &mut EartipFitTestService) -> Result<EartipFitTestResult, Error> {
    const START_TIMEOUT: Duration = Duration::from_secs(10);
    const RESULT_TIMEOUT: Duration = Duration::from_secs(40);

    tokio::time::timeout(START_TIMEOUT, service.start_test()).await
        .map_err(|_| Error::NoResponse)??;

    let mut call = service.subscribe_to_results()?;

    // The stream is closed once the test is complete. The last result is the
    // final one.
    let wait_for_result = async {
        let mut stream = call.stream();
        let mut last = None;

        while let Some(result) = stream.next().await {
            match result {
                Ok(result) => {
                    tracing::debug!(?result, "received eartip test result");
                    last = Some(result);
                },
                // What the bud has measured counts, however it ends the stream.
                Err(err) if last.is_some() => {
                    tracing::debug!("the bud ended the eartip test with an error: {err}");
                    break;
                },
                Err(err) => return Err(err.into()),
            }
        }

        last.ok_or(Error::NoData)
    };

    tokio::time::timeout(RESULT_TIMEOUT, wait_for_result).await
        .map_err(|_| Error::NoResponse)?
}

/// Items of a subscription that is not shared.
fn owned<T>(call: StreamResponse<T>) -> Subscription<T>
where
    T: prost::Message + Default + Send + 'static,
{
    Box::pin(futures::stream::unfold(call, |mut call| async move {
        let item = call.stream().next().await?;
        Some((item.map_err(Error::from), call))
    }))
}

/// Items of a subscription, mapped and filtered, until `stop` is cancelled
/// or the subscription ends. Then runs `end` and ends the stream, with an
/// error if `end` fails or the subscription ended by itself. If the buds could
/// not be reached for `end`, that is the error.
fn until_stopped<T, U, F, E, Fut>(
    call: Subscription<T>,
    stop: CancellationToken,
    end: E,
    map: F,
) -> impl Stream<Item = Result<U, Error>> + Send
where
    T: Send + 'static,
    U: Send + 'static,
    F: FnMut(T) -> Option<U> + Send + 'static,
    E: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), Error>> + Send,
{
    let state = Some((call, stop, end, map));

    futures::stream::unfold(state, |state| {
        async {
            let (mut call, stop, end, mut map) = state?;

            let error = loop {
                let next = tokio::select! {
                    item = call.next() => item,
                    _ = stop.cancelled() => None,
                };

                // Stopped, or the subscription ended by itself.
                let next = match next {
                    None if stop.is_cancelled() => break None,
                    next => next,
                };

                match next {
                    Some(Ok(item)) => match map(item) {
                        Some(item) => return Some((Ok(item), Some((call, stop, end, map)))),
                        None => continue,
                    },
                    Some(Err(err)) => break Some(err),
                    None => break Some(Error::Ended),
                }
            };

            let err = match (error, end().await) {
                (Some(err), Err(end)) if !end.is_unreachable() => err,
                (_, Err(end)) => end,
                (Some(err), Ok(())) => err,
                (None, Ok(())) => return None,
            };

            Some((Err(err), None))
        }
    })
}


#[cfg(test)]
mod test {
    use super::*;

    use maestro::protocol::types;
    use maestro::pwrpc::Status;

    use crate::fake::{self, Buds, LATENCY};

    /// Stop an action after a second. If `silent`, the buds do not respond any
    /// more before that.
    async fn stop_after(buds: &Buds, stop: &CancellationToken, silent: bool) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        *buds.silent.lock().unwrap() = silent;
        stop.cancel();
    }

    /// Only claims to be stopped if the buds are back to normal.
    #[tokio::test(start_paused = true)]
    async fn test_stop_fit_test() {
        let (service, buds) = Buds::connect();
        let test_mode = || *buds.test_mode.lock().unwrap();

        let stop = CancellationToken::new();
        let (result, ()) = tokio::join!(service.test_eartip_fit(false, stop.clone()), stop_after(&buds, &stop, false));
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(!test_mode());

        let stop = CancellationToken::new();
        let (result, ()) = tokio::join!(service.test_eartip_fit(false, stop.clone()), stop_after(&buds, &stop, true));
        assert!(matches!(result, Err(Error::NoResponse)));
        assert!(test_mode());

        *buds.silent.lock().unwrap() = false;
        service.end_eartip_fit_test().await.unwrap();
        assert!(!test_mode());
    }

    #[tokio::test(start_paused = true)]
    async fn test_fit_test() {
        let (service, buds) = Buds::connect();

        let run = async |left: Option<f32>, right: Option<f32>, status: Status| {
            let respond = async {
                for (channel, fit) in [(fake::LEFT, left), (fake::RIGHT, right)] {
                    if let Some(fit_score) = fit {
                        let result = EartipFitTestResult { fit_score, noise_score: 10.0 };
                        buds.report_from(channel, fake::EARTIP_FIT, &result).await;
                    }
                    buds.end_from(channel, fake::EARTIP_FIT, status).await;
                }
            };

            let (result, ()) = tokio::join!(service.test_eartip_fit(false, CancellationToken::new()), respond);
            let fit = result.unwrap();

            assert!(!*buds.test_mode.lock().unwrap());
            (fit.left.verdict, fit.right.verdict)
        };

        // A result counts even if the bud ends the stream with an error.
        for status in [Status::Ok, Status::Unavailable] {
            assert_eq!(run(Some(120.0), Some(60.0), status).await, (FitVerdict::Good, FitVerdict::NeedsAdjustment));
            assert_eq!(run(None, Some(120.0), status).await, (FitVerdict::NoResult, FitVerdict::Good));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn test_stop_take_audio() {
        let (service, buds) = Buds::connect();
        let allowed = || *buds.switching_allowed.lock().unwrap();

        let stop = CancellationToken::new();
        let (result, ()) = tokio::join!(service.take_audio(stop.clone()), stop_after(&buds, &stop, false));
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(allowed());

        let stop = CancellationToken::new();
        let (result, ()) = tokio::join!(service.take_audio(stop.clone()), stop_after(&buds, &stop, true));
        assert!(matches!(result, Err(Error::NoResponse)));
        assert!(!allowed());

        *buds.silent.lock().unwrap() = false;
        service.end_take_audio().await.unwrap();
        assert!(allowed());
    }

    /// Detecting head gestures is ended however monitoring them ends.
    #[tokio::test(start_paused = true)]
    async fn test_end_head_gestures() {
        let (service, buds) = Buds::connect();
        let detecting = || *buds.detecting.lock().unwrap();

        let stop = CancellationToken::new();
        let mut gestures = Box::pin(service.head_gestures(stop.clone()).await.unwrap());
        assert!(detecting());
        stop.cancel();
        assert!(gestures.next().await.is_none());
        assert!(!detecting());

        // The buds stop reporting.
        let mut gestures = Box::pin(service.head_gestures(CancellationToken::new()).await.unwrap());
        let (ended, ()) = tokio::join!(gestures.next(), buds.end(fake::HEAD_GESTURES, Status::Ok));
        assert!(matches!(ended, Some(Err(Error::Ended))));
        assert!(gestures.next().await.is_none());
        assert!(!detecting());

        // The response is too late, so it has been started nevertheless.
        *buds.delayed.lock().unwrap() = 1;
        assert!(matches!(service.head_gestures(CancellationToken::new()).await.err(), Some(Error::NoResponse)));
        assert!(!detecting());

        // The buds do not respond when ending it.
        let stop = CancellationToken::new();
        let mut gestures = Box::pin(service.head_gestures(stop.clone()).await.unwrap());
        *buds.silent.lock().unwrap() = true;
        stop.cancel();
        assert!(matches!(gestures.next().await, Some(Err(Error::NoResponse))));
        assert!(detecting());

        *buds.silent.lock().unwrap() = false;
        service.end_head_gestures().await.unwrap();
        assert!(!detecting());
    }

    /// The buds do not consider the call mutable after monitoring has ended,
    /// even if this has been overridden right before.
    #[tokio::test(start_paused = true)]
    async fn test_end_mic_mute() {
        let (service, buds) = Buds::connect();
        let controllable = || buds.mic_mute.lock().unwrap().call_controllable;

        let stop = CancellationToken::new();
        let mut muted = Box::pin(service.mic_mute(true, stop.clone()).await.unwrap());
        assert!(controllable());
        assert!(matches!(muted.next().await, Some(Ok(true))));

        // Ended by another device, right before stopping.
        let state = types::MicMuteState { call_controllable: false, muted: false, reason: 1 };
        *buds.mic_mute.lock().unwrap() = state;
        let state = types::TransientState { value_oneof: Some(types::transient_state::ValueOneof::MicMute(state)) };
        let change = SettingsRsp { value_oneof: Some(settings_rsp::ValueOneof::TransientState(state)) };
        assert!(tokio::time::timeout(LATENCY * 2, async {
            tokio::join!(muted.next(), buds.report(fake::SETTINGS, &change))
        }).await.is_err());

        stop.cancel();
        assert!(muted.next().await.is_none());
        tokio::time::sleep(END_TIMEOUT).await;
        assert!(!controllable());
        assert_eq!(*buds.overrides.lock().unwrap(), 2);

        // The response is too late, so it has been started nevertheless.
        *buds.delayed.lock().unwrap() = 1;
        assert!(matches!(service.mic_mute(false, CancellationToken::new()).await.err(), Some(Error::NoResponse)));
        assert!(!controllable());
    }

    /// Everything that changes the buds can be restored.
    #[test]
    fn test_recovery() {
        for model in [Model::PixelBudsPro, Model::PixelBudsPro2] {
            for id in ActionId::supported(model) {
                assert!(id.recovery().is_none_or(|id| ActionId::supported(model).contains(&id)));
            }
            for id in MonitorId::supported(model) {
                assert!(id.recovery().is_none_or(|id| ActionId::supported(model).contains(&id)));
            }
        }
    }

    #[test]
    fn test_names() {
        for id in ActionId::ALL {
            assert_eq!(id.name().parse::<ActionId>(), Ok(id));
        }
        for id in MonitorId::ALL {
            assert_eq!(id.name().parse::<MonitorId>(), Ok(id));
        }
    }

    #[test]
    fn test_fit_verdict() {
        let result = |fit, noise| EartipFitTestResult { fit_score: fit, noise_score: noise };
        let verdict = |fit, noise| BudFit::from_result(Some(&result(fit, noise))).verdict;

        assert_eq!(verdict(120.0, 10.0), FitVerdict::Good);
        assert_eq!(verdict(60.0, 10.0), FitVerdict::NeedsAdjustment);
        assert_eq!(verdict(120.0, 50.0), FitVerdict::TooNoisy);
        assert_eq!(verdict(255.0, 10.0), FitVerdict::Invalid);
        assert_eq!(BudFit::from_result(None).verdict, FitVerdict::NoResult);
    }

    #[test]
    fn test_head_gesture() {
        use maestro::protocol::types::HeadGestureEvent;

        let result = HeadGestureResult {
            gesture: 0,
            event: Some(HeadGestureEvent { gesture: HeadGestureType::HeadGestureNod as i32, count: 2 }),
        };
        assert_eq!(HeadGesture::from_result(&result), HeadGesture { kind: HeadGestureKind::Nod, count: Some(2) });

        let result = HeadGestureResult { gesture: 2, event: None };
        assert_eq!(HeadGesture::from_result(&result), HeadGesture { kind: HeadGestureKind::Shake, count: None });
    }

    /// The other device keeps playing although the buds have accepted to switch.
    #[tokio::test(start_paused = true)]
    async fn test_not_switched() {
        let (service, buds) = Buds::connect();

        let playing = types::QuietModeStatusEvent { quiet: true };
        let (result, ()) = tokio::join!(
            service.take_audio(CancellationToken::new()),
            buds.report(fake::QUIET_MODE, &playing),
        );
        assert!(matches!(result, Err(Error::NotSwitched)));
        assert!(*buds.switching_allowed.lock().unwrap());
    }

    /// The override of a change made by another device is not sent after ending,
    /// also if that happens right after receiving it.
    #[tokio::test(start_paused = true)]
    async fn test_override_before_end() {
        // Repeated, as what is handled first is random.
        for _ in 0..30 {
            let (service, buds) = Buds::connect();
            let stop = CancellationToken::new();
            let mut muted = Box::pin(service.mic_mute(true, stop.clone()).await.unwrap());
            assert!(matches!(muted.next().await, Some(Ok(true))));

            let state = types::MicMuteState { call_controllable: false, muted: false, reason: 1 };
            *buds.mic_mute.lock().unwrap() = state;
            let state = types::TransientState { value_oneof: Some(types::transient_state::ValueOneof::MicMute(state)) };
            let change = SettingsRsp { value_oneof: Some(settings_rsp::ValueOneof::TransientState(state)) };
            buds.report(fake::SETTINGS, &change).await;
            tokio::time::sleep(LATENCY * 2).await;

            stop.cancel();
            assert!(muted.next().await.is_none());
            tokio::time::sleep(END_TIMEOUT).await;
            assert!(!buds.mic_mute.lock().unwrap().call_controllable);
        }
    }

    /// The buds stop detecting head gestures and do not respond when ending it,
    /// so that has to be done later on.
    #[tokio::test(start_paused = true)]
    async fn test_ended_and_silent() {
        let (service, buds) = Buds::connect();
        let mut gestures = Box::pin(service.head_gestures(CancellationToken::new()).await.unwrap());

        let (result, ()) = tokio::join!(gestures.next(), async {
            buds.end(fake::HEAD_GESTURES, Status::Ok).await;
            *buds.silent.lock().unwrap() = true;
        });
        assert!(matches!(result, Some(Err(Error::NoResponse))));
    }
}
