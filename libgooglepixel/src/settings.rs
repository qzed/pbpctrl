//! Settings that can be read and changed.
//!
//! Settings that the buds store together are split into separate settings
//! here, e.g. the action of the hold gesture on each side. These are changed
//! by reading and writing the combined setting. The custom EQ is not a setting here, see
//! [`Service::custom_eq`](crate::Service::custom_eq).

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use maestro::service::settings::{self as raw, AncState, HeadGestureState, RegularActionTarget};
use num_enum::FromPrimitive;

use crate::types::Model;


/// Error returned when a setting value cannot be parsed or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidValue;

impl fmt::Display for InvalidValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid setting value")
    }
}

impl std::error::Error for InvalidValue {}


/// ID of a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingId {
    /// Noise control mode.
    AncMode,

    /// Noise control modes the ANC gesture switches between. At least two
    /// modes must be enabled.
    AncGestureLoop,

    /// Action of the hold gesture on the left bud.
    HoldLeft,

    /// Action of the hold gesture on the right bud.
    HoldRight,

    /// Touch controls.
    Gestures,

    /// Head gestures, e.g. nodding to accept a call.
    HeadGestures,

    /// Tapping to mute the microphone during calls.
    TapToMute,

    /// In-ear detection, e.g. pausing playback when a bud is taken out.
    WearDetection,

    /// Multipoint audio: connecting to two sources at once.
    Multipoint,

    /// Volume-dependent EQ.
    VolumeEq,

    /// Volume balance, from -100 (left only) to 100 (right only).
    Balance,

    /// Mono output.
    Mono,

    /// Lowering the volume when speaking (conversation detection).
    SpeechDetection,

    /// Sounds of the case.
    CaseSounds,

    /// Sound when putting a bud back into the case.
    BudReturnSound,

    /// Notifications about the volume exposure.
    VolumeExposureNotifications,

    /// Automatic firmware updates.
    AutoOta,

    /// Sending diagnostics.
    Diagnostics,

    /// Bedtime mode.
    BedtimeMode,

    /// Whether the bedtime mode is currently active.
    BedtimeModeActive,

    /// Turning on ANC during live translation.
    LiveTranslateAnc,

    /// Out-of-box experience mode, used by the app during setup.
    OobeMode,

    /// Whether the out-of-box experience has been completed.
    OobeIsFinished,
}

impl SettingId {
    pub const ALL: [SettingId; 23] = [
        SettingId::AncMode,
        SettingId::AncGestureLoop,
        SettingId::HoldLeft,
        SettingId::HoldRight,
        SettingId::Gestures,
        SettingId::HeadGestures,
        SettingId::TapToMute,
        SettingId::WearDetection,
        SettingId::Multipoint,
        SettingId::VolumeEq,
        SettingId::Balance,
        SettingId::Mono,
        SettingId::SpeechDetection,
        SettingId::CaseSounds,
        SettingId::BudReturnSound,
        SettingId::VolumeExposureNotifications,
        SettingId::AutoOta,
        SettingId::Diagnostics,
        SettingId::BedtimeMode,
        SettingId::BedtimeModeActive,
        SettingId::LiveTranslateAnc,
        SettingId::OobeMode,
        SettingId::OobeIsFinished,
    ];

    /// Settings supported by the given model, if known. For other models,
    /// they need to be determined by reading them, see
    /// [`Service::supported_settings`](crate::Service::supported_settings).
    pub fn supported(model: Model) -> Option<&'static [SettingId]> {
        const PIXEL_BUDS_PRO_2: &[SettingId] = &[
            SettingId::AncMode,
            SettingId::AncGestureLoop,
            SettingId::HoldLeft,
            SettingId::HoldRight,
            SettingId::Gestures,
            SettingId::HeadGestures,
            SettingId::TapToMute,
            SettingId::WearDetection,
            SettingId::Multipoint,
            SettingId::VolumeEq,
            SettingId::Balance,
            SettingId::Mono,
            SettingId::SpeechDetection,
            SettingId::CaseSounds,
            SettingId::BudReturnSound,
            SettingId::VolumeExposureNotifications,
            SettingId::Diagnostics,
            SettingId::BedtimeMode,
            SettingId::BedtimeModeActive,
            SettingId::LiveTranslateAnc,
            SettingId::OobeMode,
            SettingId::OobeIsFinished,
        ];

        match model {
            Model::PixelBudsPro2 => Some(PIXEL_BUDS_PRO_2),
            Model::PixelBudsPro | Model::Unknown(_) => None,
        }
    }

    /// Name of this setting, as used by [`FromStr`].
    pub fn name(&self) -> &'static str {
        match self {
            Self::AncMode => "anc-mode",
            Self::AncGestureLoop => "anc-gesture-loop",
            Self::HoldLeft => "hold-left",
            Self::HoldRight => "hold-right",
            Self::Gestures => "gestures",
            Self::HeadGestures => "head-gestures",
            Self::TapToMute => "tap-to-mute",
            Self::WearDetection => "wear-detection",
            Self::Multipoint => "multipoint",
            Self::VolumeEq => "volume-eq",
            Self::Balance => "balance",
            Self::Mono => "mono",
            Self::SpeechDetection => "speech-detection",
            Self::CaseSounds => "case-sounds",
            Self::BudReturnSound => "bud-return-sound",
            Self::VolumeExposureNotifications => "volume-exposure-notifications",
            Self::AutoOta => "auto-ota",
            Self::Diagnostics => "diagnostics",
            Self::BedtimeMode => "bedtime-mode",
            Self::BedtimeModeActive => "bedtime-mode-active",
            Self::LiveTranslateAnc => "live-translate-anc",
            Self::OobeMode => "oobe-mode",
            Self::OobeIsFinished => "oobe-is-finished",
        }
    }

    /// Whether changes of this setting are reported, e.g. made via the
    /// controls of the buds or another app, see
    /// [`Service::events`](crate::Service::events). The buds report all
    /// setting changes.
    pub fn notifies(&self) -> bool {
        true
    }

    /// Group this setting belongs to.
    pub fn group(&self) -> Group {
        match self {
            Self::AncMode | Self::AncGestureLoop | Self::SpeechDetection | Self::LiveTranslateAnc => {
                Group::NoiseControl
            },
            Self::HoldLeft | Self::HoldRight | Self::Gestures | Self::HeadGestures | Self::WearDetection => {
                Group::Controls
            },
            Self::TapToMute => Group::Calls,
            Self::VolumeEq | Self::Balance | Self::Mono => Group::Sound,
            Self::VolumeExposureNotifications => Group::Hearing,
            Self::Multipoint => Group::Connection,
            Self::CaseSounds
            | Self::BudReturnSound
            | Self::AutoOta
            | Self::Diagnostics
            | Self::BedtimeMode
            | Self::BedtimeModeActive
            | Self::OobeMode
            | Self::OobeIsFinished => Group::Device,
        }
    }

    /// Settings that are only used during setup or for diagnostics, and are
    /// not offered by the Pixel Buds app.
    pub fn is_internal(&self) -> bool {
        matches!(self, Self::OobeMode | Self::OobeIsFinished)
    }

    /// The raw setting holding this setting, if it is not a transient state.
    pub(crate) fn raw(&self) -> Option<raw::SettingId> {
        let id = match self {
            Self::AncMode => raw::SettingId::CurrentAncrState,
            Self::AncGestureLoop => raw::SettingId::AncrGestureLoop,
            Self::HoldLeft | Self::HoldRight => raw::SettingId::GestureControl,
            Self::Gestures => raw::SettingId::GestureEnable,
            Self::HeadGestures => raw::SettingId::HeadGestures,
            Self::TapToMute => raw::SettingId::TapToMute,
            Self::WearDetection => raw::SettingId::OhdEnable,
            Self::Multipoint => raw::SettingId::MultipointEnable,
            Self::VolumeEq => raw::SettingId::VolumeEqEnable,
            Self::Balance => raw::SettingId::VolumeAsymmetry,
            Self::Mono => raw::SettingId::SumToMono,
            Self::SpeechDetection => raw::SettingId::SpeechDetection,
            Self::CaseSounds => raw::SettingId::CaseSounds,
            Self::BudReturnSound => raw::SettingId::BudReturnSound,
            Self::VolumeExposureNotifications => raw::SettingId::VolumeExposureNotifications,
            Self::AutoOta => raw::SettingId::AutoOtaEnable,
            Self::Diagnostics => raw::SettingId::DiagnosticsEnable,
            Self::BedtimeMode => raw::SettingId::BedtimeMode,
            Self::LiveTranslateAnc => raw::SettingId::LiveTranslateAnc,
            Self::OobeMode => raw::SettingId::OobeMode,
            Self::OobeIsFinished => raw::SettingId::OobeIsFinished,
            Self::BedtimeModeActive => return None,
        };

        Some(id)
    }

    /// Settings contained in a raw setting.
    pub(crate) fn for_raw(id: raw::SettingId) -> impl Iterator<Item = SettingId> {
        Self::ALL.into_iter().filter(move |s| s.raw() == Some(id))
    }

    /// Values the Pixel Buds app offers for this setting on the given model.
    ///
    /// Only the Pixel Buds Pro 2 have been verified. For other models, the
    /// values of the Pixel Buds Pro 2 are assumed.
    pub fn values(&self, _model: Model) -> Values {
        const ANC_MODES: &[SettingValue] = &[
            SettingValue::AncMode(AncState::Off),
            SettingValue::AncMode(AncState::Active),
            SettingValue::AncMode(AncState::Aware),
            SettingValue::AncMode(AncState::Adaptive),
        ];

        match self {
            Self::AncMode => Values::List(ANC_MODES),
            Self::AncGestureLoop => Values::Flags { values: ANC_MODES, min: 2 },
            Self::HoldLeft => Values::List(&[
                SettingValue::HoldLeft(RegularActionTarget::AncControl),
                SettingValue::HoldLeft(RegularActionTarget::AssistantQuery),
            ]),
            Self::HoldRight => Values::List(&[
                SettingValue::HoldRight(RegularActionTarget::AncControl),
                SettingValue::HoldRight(RegularActionTarget::AssistantQuery),
            ]),
            Self::Balance => Values::Range(-100..=100),
            _ => Values::Bool,
        }
    }

    /// Decode the value of this setting from a raw setting value.
    pub(crate) fn decode(&self, value: &raw::SettingValue) -> Option<SettingValue> {
        use raw::SettingValue as R;

        let value = match (self, value) {
            (Self::AncMode, R::CurrentAncrState(x)) => SettingValue::AncMode(*x),
            (Self::AncGestureLoop, R::AncrGestureLoop(x)) => SettingValue::AncGestureLoop(*x),
            (Self::HoldLeft, R::GestureControl(x)) => SettingValue::HoldLeft(x.left),
            (Self::HoldRight, R::GestureControl(x)) => SettingValue::HoldRight(x.right),
            (Self::Gestures, R::GestureEnable(x)) => SettingValue::Gestures(*x),
            (Self::HeadGestures, R::HeadGestures(x)) => match x {
                HeadGestureState::Enabled => SettingValue::HeadGestures(true),
                HeadGestureState::Disabled => SettingValue::HeadGestures(false),
                HeadGestureState::Unknown(_) => return None,
            },
            (Self::TapToMute, R::TapToMute(x)) => SettingValue::TapToMute(*x),
            (Self::WearDetection, R::OhdEnable(x)) => SettingValue::WearDetection(*x),
            (Self::Multipoint, R::MultipointEnable(x)) => SettingValue::Multipoint(*x),
            (Self::VolumeEq, R::VolumeEqEnable(x)) => SettingValue::VolumeEq(*x),
            (Self::Balance, R::VolumeAsymmetry(x)) => SettingValue::Balance(x.value()),
            (Self::Mono, R::SumToMono(x)) => SettingValue::Mono(*x),
            (Self::SpeechDetection, R::SpeechDetection(x)) => SettingValue::SpeechDetection(*x),
            (Self::CaseSounds, R::CaseSounds(x)) => SettingValue::CaseSounds(*x),
            (Self::BudReturnSound, R::BudReturnSound(x)) => SettingValue::BudReturnSound(*x),
            (Self::VolumeExposureNotifications, R::VolumeExposureNotifications(x)) => {
                SettingValue::VolumeExposureNotifications(*x)
            },
            (Self::AutoOta, R::AutoOtaEnable(x)) => SettingValue::AutoOta(*x),
            (Self::Diagnostics, R::DiagnosticsEnable(x)) => SettingValue::Diagnostics(*x),
            (Self::BedtimeMode, R::BedtimeMode(x)) => SettingValue::BedtimeMode(*x),
            (Self::LiveTranslateAnc, R::LiveTranslateAnc(x)) => SettingValue::LiveTranslateAnc(*x),
            (Self::OobeMode, R::OobeMode(x)) => SettingValue::OobeMode(*x),
            (Self::OobeIsFinished, R::OobeIsFinished(x)) => SettingValue::OobeIsFinished(*x),
            _ => return None,
        };

        Some(value)
    }

    /// Parse a value of this setting: `on`/`off` (or `true`/`false`) for
    /// switches, a number for ranges, value names separated by commas for
    /// sets of values, and the value names otherwise.
    pub fn parse_value(&self, s: &str) -> Result<SettingValue, InvalidValue> {
        let value = match self {
            Self::AncMode => SettingValue::AncMode(parse_anc_state(s)?),
            Self::AncGestureLoop => {
                let mut modes = raw::AncrGestureLoop { active: false, off: false, aware: false, adaptive: false };

                for mode in s.split(',').filter(|s| !s.is_empty()) {
                    *loop_mode(&mut modes, parse_anc_state(mode.trim())?).ok_or(InvalidValue)? = true;
                }

                SettingValue::AncGestureLoop(modes)
            },
            Self::HoldLeft => SettingValue::HoldLeft(parse_action(s)?),
            Self::HoldRight => SettingValue::HoldRight(parse_action(s)?),
            Self::Balance => SettingValue::Balance(s.parse().map_err(|_| InvalidValue)?),
            id => id.with_bool(parse_bool(s)?).ok_or(InvalidValue)?,
        };

        Ok(value)
    }

    /// Value for switches.
    fn with_bool(&self, on: bool) -> Option<SettingValue> {
        let value = match self {
            Self::Gestures => SettingValue::Gestures(on),
            Self::HeadGestures => SettingValue::HeadGestures(on),
            Self::TapToMute => SettingValue::TapToMute(on),
            Self::WearDetection => SettingValue::WearDetection(on),
            Self::Multipoint => SettingValue::Multipoint(on),
            Self::VolumeEq => SettingValue::VolumeEq(on),
            Self::Mono => SettingValue::Mono(on),
            Self::SpeechDetection => SettingValue::SpeechDetection(on),
            Self::CaseSounds => SettingValue::CaseSounds(on),
            Self::BudReturnSound => SettingValue::BudReturnSound(on),
            Self::VolumeExposureNotifications => SettingValue::VolumeExposureNotifications(on),
            Self::AutoOta => SettingValue::AutoOta(on),
            Self::Diagnostics => SettingValue::Diagnostics(on),
            Self::BedtimeMode => SettingValue::BedtimeMode(on),
            Self::BedtimeModeActive => SettingValue::BedtimeModeActive(on),
            Self::LiveTranslateAnc => SettingValue::LiveTranslateAnc(on),
            Self::OobeMode => SettingValue::OobeMode(on),
            Self::OobeIsFinished => SettingValue::OobeIsFinished(on),
            Self::AncMode | Self::AncGestureLoop | Self::HoldLeft | Self::HoldRight | Self::Balance => return None,
        };

        Some(value)
    }
}

impl SettingId {
    /// Short human-readable name of this setting.
    pub fn label(&self) -> &'static str {
        match self {
            Self::AncMode => "Noise control",
            Self::AncGestureLoop => "Noise control gesture",
            Self::HoldLeft => "Touch and hold: left",
            Self::HoldRight => "Touch and hold: right",
            Self::Gestures => "Touch controls",
            Self::HeadGestures => "Head gestures",
            Self::TapToMute => "Tap to mute",
            Self::WearDetection => "In-ear detection",
            Self::Multipoint => "Multipoint",
            Self::VolumeEq => "Volume EQ",
            Self::Balance => "Volume balance",
            Self::Mono => "Mono audio",
            Self::SpeechDetection => "Conversation detection",
            Self::CaseSounds => "Case sounds",
            Self::BudReturnSound => "Bud return sound",
            Self::VolumeExposureNotifications => "Volume exposure notifications",
            Self::AutoOta => "Automatic updates",
            Self::Diagnostics => "Diagnostics",
            Self::BedtimeMode => "Bedtime mode",
            Self::BedtimeModeActive => "Bedtime mode active",
            Self::LiveTranslateAnc => "Noise cancellation for live translation",
            Self::OobeMode => "Setup mode",
            Self::OobeIsFinished => "Setup completed",
        }
    }

    /// Human-readable description of this setting.
    pub fn description(&self) -> &'static str {
        match self {
            Self::AncMode => "Active noise cancellation, transparency, adaptive, or neither.",
            Self::AncGestureLoop => "Modes the noise control gesture switches between. At least two modes must be included.",
            Self::HoldLeft => "Action when touching and holding the left bud.",
            Self::HoldRight => "Action when touching and holding the right bud.",
            Self::Gestures => "Control playback and noise control by touching the buds.",
            Self::HeadGestures => "Accept or reject calls by nodding or shaking the head.",
            Self::TapToMute => "Mute the microphone during calls by tapping a bud.",
            Self::WearDetection => "Pause playback when taking a bud out and resume it when putting it back in.",
            Self::Multipoint => "Connect to two devices at the same time.",
            Self::VolumeEq => "Adjust bass and treble depending on the volume.",
            Self::Balance => "Volume of the left bud relative to the right one, from -100 (left only) to 100 (right only).",
            Self::Mono => "Play the same audio on both buds.",
            Self::SpeechDetection => "Lower the volume and switch to transparency when you start speaking.",
            Self::CaseSounds => "Sounds of the charging case.",
            Self::BudReturnSound => "Sound when putting a bud back into the case.",
            Self::VolumeExposureNotifications => "Notifications about the exposure to loud audio.",
            Self::AutoOta => "Install firmware updates automatically.",
            Self::Diagnostics => "Send diagnostics data to Google.",
            Self::BedtimeMode => "Allow bedtime mode, normally controlled via a Pixel Watch.",
            Self::BedtimeModeActive => "Whether bedtime mode is currently active.",
            Self::LiveTranslateAnc => "Turn on noise cancellation during live translation.",
            Self::OobeMode => "Mode used by the app during setup.",
            Self::OobeIsFinished => "Whether setup in the app has been completed.",
        }
    }

    /// Value of this setting from its number form, see
    /// [`SettingValue::to_number`].
    pub fn from_number(&self, value: i64) -> Result<SettingValue, InvalidValue> {
        let raw = || i32::try_from(value).map_err(|_| InvalidValue);

        let value = match self {
            Self::AncMode => SettingValue::AncMode(AncState::from_primitive(raw()?)),
            Self::AncGestureLoop => {
                let mut modes = raw::AncrGestureLoop { active: false, off: false, aware: false, adaptive: false };

                for bit in (0..63).filter(|bit| value & (1 << bit) != 0) {
                    *loop_mode(&mut modes, AncState::from_primitive(bit)).ok_or(InvalidValue)? = true;
                }

                SettingValue::AncGestureLoop(modes)
            },
            Self::HoldLeft => SettingValue::HoldLeft(RegularActionTarget::from_primitive(raw()?)),
            Self::HoldRight => SettingValue::HoldRight(RegularActionTarget::from_primitive(raw()?)),
            Self::Balance => SettingValue::Balance(raw()?),
            id => match value {
                0 => id.with_bool(false).ok_or(InvalidValue)?,
                1 => id.with_bool(true).ok_or(InvalidValue)?,
                _ => return Err(InvalidValue),
            },
        };

        Ok(value)
    }
}

/// Group of related settings, see [`SettingId::group`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    NoiseControl,
    Sound,
    Controls,
    Calls,
    Hearing,
    Connection,
    Device,
}

impl Group {
    /// All groups, in the order to show them.
    pub const ALL: [Group; 7] = [
        Group::NoiseControl,
        Group::Sound,
        Group::Controls,
        Group::Calls,
        Group::Hearing,
        Group::Connection,
        Group::Device,
    ];

    /// Name of this group, in kebab case.
    pub fn name(&self) -> &'static str {
        match self {
            Self::NoiseControl => "noise-control",
            Self::Sound => "sound",
            Self::Controls => "controls",
            Self::Calls => "calls",
            Self::Hearing => "hearing",
            Self::Connection => "connection",
            Self::Device => "device",
        }
    }

    /// Short human-readable name of this group.
    pub fn label(&self) -> &'static str {
        match self {
            Self::NoiseControl => "Noise control",
            Self::Sound => "Sound",
            Self::Controls => "Controls",
            Self::Calls => "Calls",
            Self::Hearing => "Hearing wellness",
            Self::Connection => "Connection",
            Self::Device => "Device",
        }
    }
}

impl fmt::Display for Group {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}


impl fmt::Display for SettingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl FromStr for SettingId {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL.into_iter()
            .find(|id| id.name() == s)
            .ok_or(InvalidValue)
    }
}

/// The flag of the given mode in the ANC gesture loop.
fn loop_mode(value: &mut raw::AncrGestureLoop, mode: AncState) -> Option<&mut bool> {
    match mode {
        AncState::Off => Some(&mut value.off),
        AncState::Active => Some(&mut value.active),
        AncState::Aware => Some(&mut value.aware),
        AncState::Adaptive => Some(&mut value.adaptive),
        AncState::Unknown(_) => None,
    }
}

/// Modes enabled in the ANC gesture loop, in the order of their numbers.
fn loop_modes(value: &raw::AncrGestureLoop) -> impl Iterator<Item = AncState> + use<> {
    let modes = [
        (AncState::Off, value.off),
        (AncState::Active, value.active),
        (AncState::Aware, value.aware),
        (AncState::Adaptive, value.adaptive),
    ];

    modes.into_iter().filter(|(_, on)| *on).map(|(mode, _)| mode)
}

fn parse_bool(s: &str) -> Result<bool, InvalidValue> {
    match s {
        "on" | "true" => Ok(true),
        "off" | "false" => Ok(false),
        _ => Err(InvalidValue),
    }
}

fn parse_anc_state(s: &str) -> Result<AncState, InvalidValue> {
    [AncState::Off, AncState::Active, AncState::Aware, AncState::Adaptive]
        .into_iter()
        .find(|state| state.as_str() == s)
        .ok_or(InvalidValue)
}

fn parse_action(s: &str) -> Result<RegularActionTarget, InvalidValue> {
    use RegularActionTarget as A;

    [A::CheckNotifications, A::PreviousTrackRepeat, A::NextTrack, A::PlayPauseTrack, A::AncControl, A::AssistantQuery]
        .into_iter()
        .find(|action| action.as_str() == s)
        .ok_or(InvalidValue)
}


/// Values offered for a setting, see [`SettingId::values`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Values {
    /// On or off.
    Bool,

    /// Numbers in the given range.
    Range(RangeInclusive<i32>),

    /// One of the given values.
    List(&'static [SettingValue]),

    /// Any combination of the given values, with at least `min` of them, as
    /// one value of the setting. Its number form is a bit mask with the bit
    /// of the number form of each value set.
    Flags { values: &'static [SettingValue], min: usize },
}

impl Values {
    /// Whether the given value is offered. Only checks the value, not the
    /// setting it belongs to.
    pub fn contains(&self, value: &SettingValue) -> bool {
        match (self, value) {
            (Self::List(values), value) => values.contains(value),
            (Self::Flags { min, .. }, SettingValue::AncGestureLoop(x)) => loop_modes(x).count() >= *min,
            (Self::Flags { .. }, _) => false,
            (Self::Range(range), SettingValue::Balance(x)) => range.contains(x),
            (Self::Range(_), _) => false,
            (Self::Bool, _) => true,
        }
    }
}


/// Value of a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingValue {
    AncMode(AncState),
    AncGestureLoop(raw::AncrGestureLoop),
    HoldLeft(RegularActionTarget),
    HoldRight(RegularActionTarget),
    Gestures(bool),
    HeadGestures(bool),
    TapToMute(bool),
    WearDetection(bool),
    Multipoint(bool),
    VolumeEq(bool),

    /// -100 (left only) to 100 (right only).
    Balance(i32),

    Mono(bool),
    SpeechDetection(bool),
    CaseSounds(bool),
    BudReturnSound(bool),
    VolumeExposureNotifications(bool),
    AutoOta(bool),
    Diagnostics(bool),
    BedtimeMode(bool),
    BedtimeModeActive(bool),
    LiveTranslateAnc(bool),
    OobeMode(bool),
    OobeIsFinished(bool),
}

impl SettingValue {
    pub fn id(&self) -> SettingId {
        match self {
            Self::AncMode(_) => SettingId::AncMode,
            Self::AncGestureLoop(_) => SettingId::AncGestureLoop,
            Self::HoldLeft(_) => SettingId::HoldLeft,
            Self::HoldRight(_) => SettingId::HoldRight,
            Self::Gestures(_) => SettingId::Gestures,
            Self::HeadGestures(_) => SettingId::HeadGestures,
            Self::TapToMute(_) => SettingId::TapToMute,
            Self::WearDetection(_) => SettingId::WearDetection,
            Self::Multipoint(_) => SettingId::Multipoint,
            Self::VolumeEq(_) => SettingId::VolumeEq,
            Self::Balance(_) => SettingId::Balance,
            Self::Mono(_) => SettingId::Mono,
            Self::SpeechDetection(_) => SettingId::SpeechDetection,
            Self::CaseSounds(_) => SettingId::CaseSounds,
            Self::BudReturnSound(_) => SettingId::BudReturnSound,
            Self::VolumeExposureNotifications(_) => SettingId::VolumeExposureNotifications,
            Self::AutoOta(_) => SettingId::AutoOta,
            Self::Diagnostics(_) => SettingId::Diagnostics,
            Self::BedtimeMode(_) => SettingId::BedtimeMode,
            Self::BedtimeModeActive(_) => SettingId::BedtimeModeActive,
            Self::LiveTranslateAnc(_) => SettingId::LiveTranslateAnc,
            Self::OobeMode(_) => SettingId::OobeMode,
            Self::OobeIsFinished(_) => SettingId::OobeIsFinished,
        }
    }

    /// The value as raw setting value, for settings that are not split.
    pub(crate) fn to_raw(self) -> Option<raw::SettingValue> {
        use raw::SettingValue as R;

        let value = match self {
            Self::AncMode(AncState::Unknown(_)) => return None,
            Self::AncMode(x) => R::CurrentAncrState(x),
            Self::Gestures(x) => R::GestureEnable(x),
            Self::HeadGestures(x) => R::HeadGestures(x.into()),
            Self::TapToMute(x) => R::TapToMute(x),
            Self::WearDetection(x) => R::OhdEnable(x),
            Self::Multipoint(x) => R::MultipointEnable(x),
            Self::VolumeEq(x) => R::VolumeEqEnable(x),
            Self::AncGestureLoop(x) if x.is_valid() => R::AncrGestureLoop(x),
            Self::Balance(x @ -100..=100) => R::VolumeAsymmetry(raw::VolumeAsymmetry::from_normalized(x)),
            Self::Mono(x) => R::SumToMono(x),
            Self::SpeechDetection(x) => R::SpeechDetection(x),
            Self::CaseSounds(x) => R::CaseSounds(x),
            Self::BudReturnSound(x) => R::BudReturnSound(x),
            Self::VolumeExposureNotifications(x) => R::VolumeExposureNotifications(x),
            Self::AutoOta(x) => R::AutoOtaEnable(x),
            Self::Diagnostics(x) => R::DiagnosticsEnable(x),
            Self::BedtimeMode(x) => R::BedtimeMode(x),
            Self::LiveTranslateAnc(x) => R::LiveTranslateAnc(x),
            Self::OobeMode(x) => R::OobeMode(x),
            Self::OobeIsFinished(x) => R::OobeIsFinished(x),
            Self::Balance(_)
            | Self::AncGestureLoop(_)
            | Self::HoldLeft(_)
            | Self::HoldRight(_)
            | Self::BedtimeModeActive(_) => return None,
        };

        Some(value)
    }
}

impl SettingValue {
    /// The value as number: 0 or 1 for switches, the balance, a bit mask of
    /// the numbers of the modes for the ANC gesture loop, and the value sent
    /// to the buds otherwise. Inverse of [`SettingId::from_number`].
    pub fn to_number(&self) -> i64 {
        match *self {
            Self::AncMode(state) => i32::from(state).into(),
            Self::AncGestureLoop(x) => loop_modes(&x).map(|mode| 1 << i32::from(mode)).sum(),
            Self::HoldLeft(action) | Self::HoldRight(action) => i32::from(action).into(),
            Self::Balance(value) => value.into(),
            Self::Gestures(on)
            | Self::HeadGestures(on)
            | Self::TapToMute(on)
            | Self::WearDetection(on)
            | Self::Multipoint(on)
            | Self::VolumeEq(on)
            | Self::Mono(on)
            | Self::SpeechDetection(on)
            | Self::CaseSounds(on)
            | Self::BudReturnSound(on)
            | Self::VolumeExposureNotifications(on)
            | Self::AutoOta(on)
            | Self::Diagnostics(on)
            | Self::BedtimeMode(on)
            | Self::BedtimeModeActive(on)
            | Self::LiveTranslateAnc(on)
            | Self::OobeMode(on)
            | Self::OobeIsFinished(on) => on.into(),
        }
    }

    /// Short human-readable name of this value.
    pub fn label(&self) -> String {
        use RegularActionTarget as A;

        let label = match self {
            Self::AncMode(AncState::Off) => "Off",
            Self::AncMode(AncState::Active) => "Active noise cancellation",
            Self::AncMode(AncState::Aware) => "Transparency",
            Self::AncMode(AncState::Adaptive) => "Adaptive",
            Self::HoldLeft(action) | Self::HoldRight(action) => match action {
                A::CheckNotifications => "Check notifications",
                A::PreviousTrackRepeat => "Previous track",
                A::NextTrack => "Next track",
                A::PlayPauseTrack => "Play or pause",
                A::AncControl => "Noise control",
                A::AssistantQuery => "Assistant",
                A::Unknown(_) => return self.to_string(),
            },
            Self::AncGestureLoop(x) => {
                let labels: Vec<_> = loop_modes(x).map(|mode| SettingValue::AncMode(mode).label()).collect();
                return labels.join(", ");
            },
            _ => return self.to_string(),
        };

        label.into()
    }

    /// Human-readable description of this value, if it needs one.
    pub fn description(&self) -> Option<&'static str> {
        use RegularActionTarget as A;

        match self {
            Self::AncMode(AncState::Active) => Some("Reduce noise from the surroundings."),
            Self::AncMode(AncState::Aware) => Some("Hear the surroundings."),
            Self::AncMode(AncState::Adaptive) => Some("Adjust the noise cancellation to the surroundings."),
            Self::HoldLeft(A::AncControl) | Self::HoldRight(A::AncControl) => {
                Some("Switch between the noise control modes of the noise control gesture.")
            },
            Self::HoldLeft(A::AssistantQuery) | Self::HoldRight(A::AssistantQuery) => {
                Some("Talk to the assistant of the connected phone.")
            },
            _ => None,
        }
    }
}

impl fmt::Display for SettingValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AncMode(x) => write!(f, "{x}"),
            Self::HoldLeft(x) | Self::HoldRight(x) => write!(f, "{x}"),
            Self::Balance(x) => write!(f, "{x}"),
            Self::AncGestureLoop(x) => {
                let names: Vec<_> = loop_modes(x).map(|mode| mode.as_str()).collect();
                write!(f, "{}", names.join(","))
            },
            Self::Gestures(on)
            | Self::HeadGestures(on)
            | Self::TapToMute(on)
            | Self::WearDetection(on)
            | Self::Multipoint(on)
            | Self::VolumeEq(on)
            | Self::Mono(on)
            | Self::SpeechDetection(on)
            | Self::CaseSounds(on)
            | Self::BudReturnSound(on)
            | Self::VolumeExposureNotifications(on)
            | Self::AutoOta(on)
            | Self::Diagnostics(on)
            | Self::BedtimeMode(on)
            | Self::BedtimeModeActive(on)
            | Self::LiveTranslateAnc(on)
            | Self::OobeMode(on)
            | Self::OobeIsFinished(on) => write!(f, "{}", if *on { "on" } else { "off" }),
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_names() {
        for id in SettingId::ALL {
            assert_eq!(id.name().parse::<SettingId>(), Ok(id));
        }

        assert_eq!("hold".parse::<SettingId>(), Err(InvalidValue));
    }

    #[test]
    fn test_parse() {
        let id = SettingId::AncMode;
        assert_eq!(id.parse_value("aware"), Ok(SettingValue::AncMode(AncState::Aware)));
        assert_eq!(id.parse_value("on"), Err(InvalidValue));

        let modes = raw::AncrGestureLoop { active: true, off: true, aware: false, adaptive: false };
        let id = SettingId::AncGestureLoop;
        assert_eq!(id.parse_value("off,active"), Ok(SettingValue::AncGestureLoop(modes)));
        assert_eq!(id.parse_value("active, off"), Ok(SettingValue::AncGestureLoop(modes)));
        assert_eq!(id.parse_value("on"), Err(InvalidValue));
        assert_eq!(SettingValue::AncGestureLoop(modes).to_string(), "off,active");

        assert_eq!(SettingId::Balance.parse_value("-20"), Ok(SettingValue::Balance(-20)));
        assert_eq!(SettingId::HoldLeft.parse_value("assistant"), Ok(SettingValue::HoldLeft(RegularActionTarget::AssistantQuery)));

        // Values round-trip through their display form.
        for id in SettingId::ALL {
            if let Values::List(values) = id.values(Model::PixelBudsPro2) {
                for value in values {
                    assert_eq!(id.parse_value(&value.to_string()), Ok(*value));
                }
            }
        }
    }

    #[test]
    fn test_supported() {
        let supported = SettingId::supported(Model::PixelBudsPro2).unwrap();
        assert!(!supported.contains(&SettingId::AutoOta));
        assert_eq!(supported.len(), SettingId::ALL.len() - 1);

        // In the order of all settings.
        let ordered: Vec<_> = SettingId::ALL.into_iter().filter(|id| supported.contains(id)).collect();
        assert_eq!(ordered, supported);

        assert_eq!(SettingId::supported(Model::PixelBudsPro), None);
    }

    #[test]
    fn test_numbers() {
        for id in SettingId::ALL {
            let values = match id.values(Model::PixelBudsPro2) {
                Values::Bool => vec![id.from_number(0).unwrap(), id.from_number(1).unwrap()],
                Values::Range(range) => vec![id.from_number((*range.start()).into()).unwrap()],
                Values::List(values) => values.to_vec(),
                Values::Flags { .. } => vec![id.parse_value("off,adaptive").unwrap()],
            };

            for value in values {
                assert_eq!(value.id(), id);
                assert_eq!(id.from_number(value.to_number()), Ok(value));
            }
        }

        assert_eq!(SettingId::Mono.from_number(2), Err(InvalidValue));
        assert_eq!(SettingId::AncMode.from_number(2), Ok(SettingValue::AncMode(AncState::Active)));

        // Bits 1 (off) and 3 (aware), bit 5 is not a mode.
        let modes = raw::AncrGestureLoop { active: false, off: true, aware: true, adaptive: false };
        assert_eq!(SettingId::AncGestureLoop.from_number(0b1010), Ok(SettingValue::AncGestureLoop(modes)));
        assert_eq!(SettingId::AncGestureLoop.from_number(0b100010), Err(InvalidValue));
    }

    #[test]
    fn test_values() {
        let balance = SettingId::Balance.values(Model::PixelBudsPro2);
        assert!(balance.contains(&SettingValue::Balance(-100)));
        assert!(!balance.contains(&SettingValue::Balance(101)));

        let hold = SettingId::HoldLeft.values(Model::PixelBudsPro2);
        assert!(hold.contains(&SettingValue::HoldLeft(RegularActionTarget::AncControl)));
        assert!(!hold.contains(&SettingValue::HoldLeft(RegularActionTarget::NextTrack)));
    }

    #[test]
    fn test_gesture_loop() {
        let values = SettingId::AncGestureLoop.values(Model::PixelBudsPro2);

        // At least two modes must be enabled.
        let two = raw::AncrGestureLoop { active: true, off: false, aware: true, adaptive: false };
        let one = raw::AncrGestureLoop { aware: false, ..two };

        assert!(values.contains(&SettingValue::AncGestureLoop(two)));
        assert!(!values.contains(&SettingValue::AncGestureLoop(one)));
        assert!(SettingValue::AncGestureLoop(two).to_raw().is_some());
        assert_eq!(SettingValue::AncGestureLoop(one).to_raw(), None);
        assert_eq!(SettingValue::AncGestureLoop(two).label(), "Active noise cancellation, Transparency");
    }

    #[test]
    fn test_raw() {
        let value = raw::SettingValue::GestureControl(raw::GestureControl {
            left: RegularActionTarget::AncControl,
            right: RegularActionTarget::AssistantQuery,
        });

        assert_eq!(SettingId::HoldRight.decode(&value), Some(SettingValue::HoldRight(RegularActionTarget::AssistantQuery)));
        assert_eq!(SettingId::Gestures.decode(&value), None);

        let ids: Vec<_> = SettingId::for_raw(raw::SettingId::GestureControl).collect();
        assert_eq!(ids, [SettingId::HoldLeft, SettingId::HoldRight]);

        assert_eq!(SettingValue::Balance(101).to_raw(), None);
        assert!(SettingValue::Balance(-20).to_raw().is_some());
    }
}
