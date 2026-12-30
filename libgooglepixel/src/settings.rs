//! Settings that can be read and changed.
//!
//! Settings that the buds store together are split into separate settings
//! here, e.g. the action of the hold gesture on each side. These are changed
//! by reading and writing the combined setting. The custom EQ is not a setting
//! here, see
//! [`Service::custom_eq`](crate::Service::custom_eq).

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use maestro::service::settings::{self as raw, AncState, HeadGestureState, RegularActionTarget};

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
    /// All settings, in the order to show them.
    pub const ALL: [SettingId; 23] = [
        SettingId::AncMode,
        SettingId::SpeechDetection,
        SettingId::LiveTranslateAnc,
        SettingId::Gestures,
        SettingId::HoldLeft,
        SettingId::HoldRight,
        SettingId::AncGestureLoop,
        SettingId::HeadGestures,
        SettingId::TapToMute,
        SettingId::VolumeEq,
        SettingId::Mono,
        SettingId::Balance,
        SettingId::VolumeExposureNotifications,
        SettingId::WearDetection,
        SettingId::CaseSounds,
        SettingId::BudReturnSound,
        SettingId::Multipoint,
        SettingId::BedtimeMode,
        SettingId::BedtimeModeActive,
        SettingId::Diagnostics,
        SettingId::AutoOta,
        SettingId::OobeMode,
        SettingId::OobeIsFinished,
    ];

    /// Settings supported by the given model, if known. For other models,
    /// they need to be determined by reading them, see
    /// [`Service::supported_settings`](crate::Service::supported_settings).
    pub fn supported(model: Model) -> Option<&'static [SettingId]> {
        const PIXEL_BUDS_PRO_2: &[SettingId] = &[
            SettingId::AncMode,
            SettingId::SpeechDetection,
            SettingId::LiveTranslateAnc,
            SettingId::Gestures,
            SettingId::HoldLeft,
            SettingId::HoldRight,
            SettingId::AncGestureLoop,
            SettingId::HeadGestures,
            SettingId::TapToMute,
            SettingId::VolumeEq,
            SettingId::Mono,
            SettingId::Balance,
            SettingId::VolumeExposureNotifications,
            SettingId::WearDetection,
            SettingId::CaseSounds,
            SettingId::BudReturnSound,
            SettingId::Multipoint,
            SettingId::BedtimeMode,
            SettingId::BedtimeModeActive,
            SettingId::Diagnostics,
            SettingId::OobeMode,
            SettingId::OobeIsFinished,
        ];

        // With firmware 5.11.
        const PIXEL_BUDS_PRO: &[SettingId] = &[
            SettingId::AncMode,
            SettingId::SpeechDetection,
            SettingId::Gestures,
            SettingId::HoldLeft,
            SettingId::HoldRight,
            SettingId::AncGestureLoop,
            SettingId::VolumeEq,
            SettingId::Mono,
            SettingId::Balance,
            SettingId::VolumeExposureNotifications,
            SettingId::WearDetection,
            SettingId::Multipoint,
            SettingId::Diagnostics,
            SettingId::AutoOta,
            SettingId::OobeMode,
            SettingId::OobeIsFinished,
        ];

        match model {
            Model::PixelBudsPro => Some(PIXEL_BUDS_PRO),
            Model::PixelBudsPro2 => Some(PIXEL_BUDS_PRO_2),
            Model::Unknown(_) => None,
        }
    }

    /// Name of this setting, as used by [`FromStr`].
    pub fn name(&self) -> &'static str {
        match self {
            Self::AncMode => "anc-mode",
            Self::AncGestureLoop => "anc-gesture-loop",
            Self::HoldLeft => "touch-left-long-press",
            Self::HoldRight => "touch-right-long-press",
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
            Self::AncMode | Self::SpeechDetection | Self::LiveTranslateAnc => Group::NoiseControl,
            Self::Gestures | Self::HoldLeft | Self::HoldRight | Self::AncGestureLoop => Group::TouchControls,
            Self::HeadGestures | Self::TapToMute => Group::Calls,
            Self::VolumeEq | Self::Balance | Self::Mono => Group::Sound,
            Self::VolumeExposureNotifications => Group::Hearing,
            Self::WearDetection => Group::Wearing,
            Self::CaseSounds | Self::BudReturnSound => Group::Case,
            Self::Multipoint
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
    /// For unknown models, the values of the Pixel Buds Pro 2 are assumed.
    pub fn values(&self, model: Model) -> Values {
        const ANC_MODES: &[SettingValue] = &[
            SettingValue::AncMode(AncState::Off),
            SettingValue::AncMode(AncState::Active),
            SettingValue::AncMode(AncState::Aware),
            SettingValue::AncMode(AncState::Adaptive),
        ];

        // The Pixel Buds Pro reject the adaptive mode, and leave it out of the
        // gesture loop without an error.
        let anc_modes = match model {
            Model::PixelBudsPro => &ANC_MODES[..3],
            Model::PixelBudsPro2 | Model::Unknown(_) => ANC_MODES,
        };

        match self {
            Self::AncMode => Values::List(anc_modes),
            Self::AncGestureLoop => Values::Flags { values: anc_modes, min: 2 },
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

    /// Value for switches.
    pub(crate) fn with_bool(&self, on: bool) -> Option<SettingValue> {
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
            Self::AncGestureLoop => "Noise control modes to switch between",
            Self::HoldLeft | Self::HoldRight => "Touch and hold",
            Self::Gestures => "Touch controls",
            Self::HeadGestures => "Head gestures",
            Self::TapToMute => "Tap to mute",
            Self::WearDetection => "In-ear detection",
            Self::Multipoint => "Multipoint",
            Self::VolumeEq => "Volume EQ",
            Self::Balance => "Balance",
            Self::Mono => "Mono",
            Self::SpeechDetection => "Conversation detection",
            Self::CaseSounds => "Case sounds",
            Self::BudReturnSound => "Bud return sound",
            Self::VolumeExposureNotifications => "Volume exposure notifications",
            Self::AutoOta => "Automatic updates",
            Self::Diagnostics => "Diagnostics",
            Self::BedtimeMode => "Bedtime mode",
            Self::BedtimeModeActive => "Bedtime mode active",
            Self::LiveTranslateAnc => "Noise cancelling for live translation",
            Self::OobeMode => "Setup mode",
            Self::OobeIsFinished => "Setup completed",
        }
    }

    /// Human-readable description of this setting.
    pub fn description(&self) -> &'static str {
        match self {
            Self::AncMode => "How to handle sound from the surroundings.",
            Self::AncGestureLoop => "Modes that touching and holding a bud switches between. At least two modes must be included.",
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
            Self::LiveTranslateAnc => "Turn on noise cancelling during live translation.",
            Self::OobeMode => "Mode used by the app during setup.",
            Self::OobeIsFinished => "Whether setup in the app has been completed.",
        }
    }
}

/// Group of related settings, see [`SettingId::group`], or details, e.g.
/// firmware versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Source,
    Sound,
    NoiseControl,
    Equalizer,
    TouchControls,
    Calls,
    Hearing,
    Wearing,
    Case,
    Device,
    Firmware,
    SerialNumbers,
    Hardware,
}

impl Group {
    /// All groups, in the order to show them.
    pub const ALL: [Group; 13] = [
        Group::Source,
        Group::Sound,
        Group::NoiseControl,
        Group::Equalizer,
        Group::TouchControls,
        Group::Calls,
        Group::Hearing,
        Group::Wearing,
        Group::Case,
        Group::Device,
        Group::Firmware,
        Group::SerialNumbers,
        Group::Hardware,
    ];

    /// Name of this group, in kebab case.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Sound => "sound",
            Self::NoiseControl => "noise-control",
            Self::Equalizer => "equalizer",
            Self::TouchControls => "touch-controls",
            Self::Calls => "calls",
            Self::Hearing => "hearing",
            Self::Wearing => "wearing",
            Self::Case => "case",
            Self::Device => "device",
            Self::Firmware => "firmware",
            Self::SerialNumbers => "serial-numbers",
            Self::Hardware => "hardware",
        }
    }

    /// Short human-readable name of this group.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Source => "Audio source",
            Self::Sound => "Sound",
            Self::NoiseControl => "Noise control",
            Self::Equalizer => "Equalizer",
            Self::TouchControls => "Touch controls",
            Self::Calls => "Calls",
            Self::Hearing => "Volume exposure",
            Self::Wearing => "Fit",
            Self::Case => "Case",
            Self::Device => "Other",
            Self::Firmware => "Firmware",
            Self::SerialNumbers => "Serial numbers",
            Self::Hardware => "Hardware",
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
pub(crate) fn loop_mode(value: &mut raw::AncrGestureLoop, mode: AncState) -> Option<&mut bool> {
    match mode {
        AncState::Off => Some(&mut value.off),
        AncState::Active => Some(&mut value.active),
        AncState::Aware => Some(&mut value.aware),
        AncState::Adaptive => Some(&mut value.adaptive),
        AncState::Unknown(_) => None,
    }
}

/// Modes enabled in the ANC gesture loop, in the order of their numbers.
pub(crate) fn loop_modes(value: &raw::AncrGestureLoop) -> impl Iterator<Item = AncState> + use<> {
    let modes = [
        (AncState::Off, value.off),
        (AncState::Active, value.active),
        (AncState::Aware, value.aware),
        (AncState::Adaptive, value.adaptive),
    ];

    modes.into_iter().filter(|(_, on)| *on).map(|(mode, _)| mode)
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
    /// one value of the setting.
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
    /// Short human-readable name of this value.
    pub fn label(&self) -> String {
        use RegularActionTarget as A;

        let label = match self {
            Self::AncMode(AncState::Off) => "Off",
            Self::AncMode(AncState::Active) => "Noise cancelling",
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
            Self::AncMode(AncState::Adaptive) => Some("Adjust the noise cancelling to the surroundings."),
            Self::HoldLeft(A::AncControl) | Self::HoldRight(A::AncControl) => {
                Some("Switch between the noise control modes selected for this.")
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
    fn test_supported() {
        let supported = SettingId::supported(Model::PixelBudsPro2).unwrap();
        assert!(!supported.contains(&SettingId::AutoOta));
        assert_eq!(supported.len(), SettingId::ALL.len() - 1);

        // In the order of all settings.
        let ordered: Vec<_> = SettingId::ALL.into_iter().filter(|id| supported.contains(id)).collect();
        assert_eq!(ordered, supported);

        // Settings for features that the first generation does not have.
        let supported = SettingId::supported(Model::PixelBudsPro).unwrap();
        assert!(supported.contains(&SettingId::AutoOta));
        assert!(!supported.contains(&SettingId::HeadGestures));
        let ordered: Vec<_> = SettingId::ALL.into_iter().filter(|id| supported.contains(id)).collect();
        assert_eq!(ordered, supported);

        assert_eq!(SettingId::supported(Model::Unknown(0)), None);
    }

    #[test]
    fn test_values() {
        let balance = SettingId::Balance.values(Model::PixelBudsPro2);
        assert!(balance.contains(&SettingValue::Balance(-100)));
        assert!(!balance.contains(&SettingValue::Balance(101)));

        // Only the second generation has the adaptive mode.
        let adaptive = SettingValue::AncMode(AncState::Adaptive);
        for (model, offered) in [(Model::PixelBudsPro, false), (Model::PixelBudsPro2, true)] {
            assert_eq!(SettingId::AncMode.values(model).contains(&adaptive), offered);
            assert!(SettingId::AncMode.values(model).contains(&SettingValue::AncMode(AncState::Aware)));

            let Values::Flags { values, .. } = SettingId::AncGestureLoop.values(model) else { panic!() };
            assert_eq!(values.contains(&adaptive), offered);
        }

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
        assert_eq!(SettingValue::AncGestureLoop(two).label(), "Noise cancelling, Transparency");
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
