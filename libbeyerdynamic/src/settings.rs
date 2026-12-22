//! Settings that can be read and changed.
//!
//! Each setting has a read command and a write command, the latter having the
//! ID of the former plus one. Some commands hold multiple settings as a list
//! of entries, each one byte `(type << 2) | status`, e.g. the functions of the
//! wearing detection. These are written one entry at a time.
//!
//! Only settings whose values are known are included here. Others can be
//! accessed via [`Service::read_raw`] and [`Service::write_raw`].
//!
//! [`Service::read_raw`]: crate::Service::read_raw
//! [`Service::write_raw`]: crate::Service::write_raw

use std::fmt;
use std::ops::RangeInclusive;
use std::str::FromStr;

use num_enum::{FromPrimitive, IntoPrimitive};

use crate::types::{AncMode, EqPreset, InvalidPayload, Model};


/// Error returned when a setting value cannot be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidValue;

impl fmt::Display for InvalidValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid setting value")
    }
}

impl std::error::Error for InvalidValue {}


/// ID of a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingId {
    /// Noise control mode.
    AncMode,

    /// Strength of active noise cancelling, if not adaptive.
    AncLevel,

    /// Strength of the transparency mode.
    TransparencyLevel,

    /// Wind noise reduction (presumably).
    WindNoiseReduction,

    /// Adaptive active noise cancelling.
    AdaptiveAnc,

    /// EQ preset.
    EqPreset,

    /// Time after which the device turns off when not in use.
    AutoOff,

    /// Voice assistant of the connected phone.
    VoiceAssistant,

    /// Voice prompts, e.g. when changing the ANC mode.
    VoicePrompts,

    /// Language of the voice prompts. The AVENTHO 300 restarts after changing
    /// this, and is not available for about 25 seconds.
    VoicePromptLanguage,

    /// Wearing detection: Pause and resume playback.
    WearingPlayPause,

    /// Wearing detection: Accept and end calls.
    WearingCalls,

    /// Wearing detection: Turn off the touch controls.
    WearingTouchControls,

    /// Low latency (gaming) mode.
    LowLatency,

    /// LED brightness.
    LedBrightness,

    /// Sidetone, i.e. hearing your own voice during calls.
    Sidetone,

    /// Volume of the sidetone.
    SidetoneLevel,

    /// Dolby Atmos (stereo virtualizer).
    DolbyAtmos,

    /// Dolby head tracking.
    HeadTracking,

    /// Use of the LDAC codec. The device restarts after changing this.
    Ldac,
}

/// Wearing detection.
const WEARING: u8 = 0x64;

/// Dolby features.
const DOLBY: u8 = 0x7c;

impl SettingId {
    pub const ALL: [SettingId; 20] = [
        SettingId::AncMode,
        SettingId::AncLevel,
        SettingId::TransparencyLevel,
        SettingId::WindNoiseReduction,
        SettingId::AdaptiveAnc,
        SettingId::EqPreset,
        SettingId::AutoOff,
        SettingId::VoiceAssistant,
        SettingId::VoicePrompts,
        SettingId::VoicePromptLanguage,
        SettingId::WearingPlayPause,
        SettingId::WearingCalls,
        SettingId::WearingTouchControls,
        SettingId::LowLatency,
        SettingId::LedBrightness,
        SettingId::Sidetone,
        SettingId::SidetoneLevel,
        SettingId::DolbyAtmos,
        SettingId::HeadTracking,
        SettingId::Ldac,
    ];

    /// Settings supported by the given model, according to the app. Devices
    /// do not necessarily reject other settings, and the AMIRON 300 does not
    /// respond at all to unsupported commands.
    pub fn supported(model: Model) -> &'static [SettingId] {
        const AMIRON_300: &[SettingId] = &[
            SettingId::AncMode,
            SettingId::AncLevel,
            SettingId::TransparencyLevel,
            SettingId::WindNoiseReduction,
            SettingId::AdaptiveAnc,
            SettingId::EqPreset,
            SettingId::AutoOff,
            SettingId::VoiceAssistant,
            SettingId::VoicePrompts,
            SettingId::VoicePromptLanguage,
            SettingId::WearingPlayPause,
            SettingId::WearingCalls,
            SettingId::WearingTouchControls,
            SettingId::LowLatency,
            SettingId::Sidetone,
            SettingId::Ldac,
        ];

        const AVENTHO_300: &[SettingId] = &[
            SettingId::AncMode,
            SettingId::AncLevel,
            SettingId::TransparencyLevel,
            SettingId::EqPreset,
            SettingId::AutoOff,
            SettingId::VoiceAssistant,
            SettingId::VoicePrompts,
            SettingId::VoicePromptLanguage,
            SettingId::WearingPlayPause,
            SettingId::WearingCalls,
            SettingId::WearingTouchControls,
            SettingId::LedBrightness,
            SettingId::Sidetone,
            SettingId::SidetoneLevel,
            SettingId::DolbyAtmos,
            SettingId::HeadTracking,
        ];

        match model {
            Model::Amiron300 => AMIRON_300,
            Model::Aventho300 => AVENTHO_300,
            Model::Unknown(_) => &Self::ALL,
        }
    }

    /// Values the beyerdynamic app offers for this setting on the given
    /// model. Devices may accept others, e.g. ANC level 0 on the AVENTHO 300.
    pub fn values(&self, model: Model) -> Values {
        const AUTO_OFF: &[SettingValue] = &[
            SettingValue::AutoOff(AutoOff::After { minutes: 15 }),
            SettingValue::AutoOff(AutoOff::After { minutes: 30 }),
            SettingValue::AutoOff(AutoOff::After { minutes: 60 }),
            SettingValue::AutoOff(AutoOff::After { minutes: 120 }),
            SettingValue::AutoOff(AutoOff::Never),
        ];

        const AUTO_OFF_LONG: &[SettingValue] = &[
            SettingValue::AutoOff(AutoOff::After { minutes: 15 }),
            SettingValue::AutoOff(AutoOff::After { minutes: 30 }),
            SettingValue::AutoOff(AutoOff::After { minutes: 60 }),
            SettingValue::AutoOff(AutoOff::After { minutes: 120 }),
            SettingValue::AutoOff(AutoOff::After { minutes: 360 }),
            SettingValue::AutoOff(AutoOff::Never),
        ];

        let levels = match model {
            Model::Aventho300 => 1..=5,
            _ => 0..=5,
        };

        match self {
            Self::AncMode => Values::List(&[
                SettingValue::AncMode(AncMode::Off),
                SettingValue::AncMode(AncMode::Anc),
                SettingValue::AncMode(AncMode::Transparency),
            ]),
            Self::AncLevel | Self::TransparencyLevel => Values::Range(levels),
            Self::EqPreset => Values::List(&[
                SettingValue::EqPreset(EqPreset::Off),
                SettingValue::EqPreset(EqPreset::Bass),
                SettingValue::EqPreset(EqPreset::Smooth),
                SettingValue::EqPreset(EqPreset::Loudness),
                SettingValue::EqPreset(EqPreset::Neutral),
                SettingValue::EqPreset(EqPreset::Speech),
                SettingValue::EqPreset(EqPreset::Custom),
            ]),
            Self::AutoOff => match model {
                Model::Amiron300 => Values::List(AUTO_OFF),
                _ => Values::List(AUTO_OFF_LONG),
            },
            Self::VoicePromptLanguage => Values::List(&[
                SettingValue::VoicePromptLanguage(Language::English),
                SettingValue::VoicePromptLanguage(Language::German),
            ]),
            Self::LedBrightness => Values::List(&[
                SettingValue::LedBrightness(LedBrightness::Dark),
                SettingValue::LedBrightness(LedBrightness::Moderate),
                SettingValue::LedBrightness(LedBrightness::Bright),
            ]),
            Self::SidetoneLevel => Values::Range(1..=5),
            Self::WindNoiseReduction
            | Self::AdaptiveAnc
            | Self::VoiceAssistant
            | Self::VoicePrompts
            | Self::WearingPlayPause
            | Self::WearingCalls
            | Self::WearingTouchControls
            | Self::LowLatency
            | Self::Sidetone
            | Self::DolbyAtmos
            | Self::HeadTracking
            | Self::Ldac => Values::Bool,
        }
    }

    /// Whether the device closes the connection after this setting has been
    /// changed on the given model, e.g. because it restarts. Connecting again
    /// may fail for a while.
    ///
    /// The AMIRON 300 reconnects a few seconds after changing LDAC. The
    /// AVENTHO 300 restarts after changing the voice prompt language and is
    /// not available for about 25 seconds.
    pub fn disconnects(&self, model: Model) -> bool {
        matches!(
            (self, model),
            (Self::Ldac, Model::Amiron300 | Model::Unknown(_))
            | (Self::VoicePromptLanguage, Model::Aventho300 | Model::Unknown(_))
        )
    }

    /// Whether the given model reports changes of this setting, e.g. made via
    /// its controls, see [`Service::events`](crate::Service::events).
    ///
    /// Both models report the ANC mode when it is changed via the touch
    /// controls. Changes made via write commands are not reported by the
    /// AMIRON 300.
    pub fn notifies(&self, _model: Model) -> bool {
        matches!(self, Self::AncMode)
    }

    /// ID of the command for reading this setting.
    pub fn read_command(&self) -> u8 {
        match self {
            Self::AncLevel => 0x30,
            Self::TransparencyLevel => 0x32,
            Self::WindNoiseReduction => 0x34,
            Self::AdaptiveAnc => 0x37,
            Self::EqPreset => 0x44,
            Self::AutoOff => 0x4c,
            Self::VoiceAssistant => 0x4e,
            Self::VoicePromptLanguage => 0x5b,
            Self::VoicePrompts => 0x5e,
            Self::AncMode => 0x60,
            Self::LowLatency => 0x62,
            Self::WearingPlayPause | Self::WearingCalls | Self::WearingTouchControls => WEARING,
            Self::LedBrightness => 0x68,
            Self::Sidetone => 0x70,
            Self::SidetoneLevel => 0x72,
            Self::DolbyAtmos | Self::HeadTracking => DOLBY,
            Self::Ldac => 0x7e,
        }
    }

    /// ID of the command for writing this setting.
    pub fn write_command(&self) -> u8 {
        self.read_command() + 1
    }

    /// Type of the entry holding this setting, for commands with lists of
    /// entries.
    fn entry_type(&self) -> Option<u8> {
        match self {
            Self::WearingPlayPause => Some(0),
            Self::WearingCalls => Some(1),
            Self::WearingTouchControls => Some(2),
            Self::DolbyAtmos => Some(0),
            Self::HeadTracking => Some(1),
            _ => None,
        }
    }

    /// Name of this setting, as used by [`FromStr`].
    pub fn name(&self) -> &'static str {
        match self {
            Self::AncMode => "anc-mode",
            Self::AncLevel => "anc-level",
            Self::TransparencyLevel => "transparency-level",
            Self::WindNoiseReduction => "wind-noise-reduction",
            Self::AdaptiveAnc => "adaptive-anc",
            Self::EqPreset => "eq-preset",
            Self::AutoOff => "auto-off",
            Self::VoiceAssistant => "voice-assistant",
            Self::VoicePrompts => "voice-prompts",
            Self::VoicePromptLanguage => "voice-prompt-language",
            Self::WearingPlayPause => "wearing-play-pause",
            Self::WearingCalls => "wearing-calls",
            Self::WearingTouchControls => "wearing-touch-controls",
            Self::LowLatency => "low-latency",
            Self::LedBrightness => "led-brightness",
            Self::Sidetone => "sidetone",
            Self::SidetoneLevel => "sidetone-level",
            Self::DolbyAtmos => "dolby-atmos",
            Self::HeadTracking => "head-tracking",
            Self::Ldac => "ldac",
        }
    }

    /// Settings read via the given command.
    pub fn for_read_command(command: u8) -> impl Iterator<Item = SettingId> {
        Self::ALL.into_iter().filter(move |id| id.read_command() == command)
    }

    /// Decode the value of this setting from a read response or
    /// notification.
    pub fn decode(&self, payload: &[u8]) -> Result<SettingValue, InvalidPayload> {
        let value = match self {
            Self::AncMode => SettingValue::AncMode(AncMode::from_primitive(byte(payload)?)),
            Self::AncLevel => SettingValue::AncLevel(byte(payload)?),
            Self::TransparencyLevel => SettingValue::TransparencyLevel(byte(payload)?),
            Self::WindNoiseReduction => SettingValue::WindNoiseReduction(bool(payload)?),
            Self::AdaptiveAnc => SettingValue::AdaptiveAnc(bool(payload)?),
            Self::EqPreset => SettingValue::EqPreset(EqPreset::from_primitive(byte(payload)?)),
            Self::AutoOff => {
                let minutes = match *payload {
                    [m] => m as u16,
                    [hi, lo] => u16::from_be_bytes([hi, lo]),
                    _ => return Err(InvalidPayload),
                };
                SettingValue::AutoOff(AutoOff::from_minutes(minutes))
            },
            Self::VoiceAssistant => SettingValue::VoiceAssistant(!bool(payload)?),
            Self::VoicePrompts => SettingValue::VoicePrompts(!bool(payload)?),
            Self::VoicePromptLanguage => {
                // The AVENTHO 300 sets the top bit while the language is
                // being changed.
                let language = byte(payload)? & 0x7f;
                SettingValue::VoicePromptLanguage(Language::from_primitive(language))
            },
            Self::WearingPlayPause => SettingValue::WearingPlayPause(self.wearing(payload)?),
            Self::WearingCalls => SettingValue::WearingCalls(self.wearing(payload)?),
            Self::WearingTouchControls => SettingValue::WearingTouchControls(self.wearing(payload)?),
            Self::LowLatency => SettingValue::LowLatency(bool(payload)?),
            Self::LedBrightness => SettingValue::LedBrightness(LedBrightness::from_primitive(byte(payload)?)),
            Self::Sidetone => SettingValue::Sidetone(!bool(payload)?),
            Self::SidetoneLevel => SettingValue::SidetoneLevel(byte(payload)?),
            Self::DolbyAtmos => SettingValue::DolbyAtmos(self.dolby(payload)?),
            Self::HeadTracking => SettingValue::HeadTracking(self.dolby(payload)?),
            Self::Ldac => SettingValue::Ldac(bool(payload)?),
        };

        Ok(value)
    }

    /// Find the status of this setting in a list of entries.
    fn entry(&self, payload: &[u8]) -> Result<u8, InvalidPayload> {
        let ty = self.entry_type().ok_or(InvalidPayload)?;

        payload.iter()
            .find(|entry| *entry >> 2 == ty)
            .map(|entry| entry & 0x03)
            .ok_or(InvalidPayload)
    }

    /// Wearing detection functions: 0 on, 1 off.
    fn wearing(&self, payload: &[u8]) -> Result<bool, InvalidPayload> {
        match self.entry(payload)? {
            0 => Ok(true),
            1 => Ok(false),
            _ => Err(InvalidPayload),
        }
    }

    /// Dolby features: 0 off, 1 on, 2 on with Dolby decoding on the phone
    /// (only written by the app if the phone has Dolby decoders).
    fn dolby(&self, payload: &[u8]) -> Result<bool, InvalidPayload> {
        match self.entry(payload)? {
            0 => Ok(false),
            1 | 2 => Ok(true),
            _ => Err(InvalidPayload),
        }
    }
}

/// Group of related settings, see [`SettingId::group`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    NoiseControl,
    Sound,
    Controls,
    Calls,
    VoicePrompts,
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
        Group::VoicePrompts,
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
            Self::VoicePrompts => "voice-prompts",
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
            Self::VoicePrompts => "Voice prompts",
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

fn byte(payload: &[u8]) -> Result<u8, InvalidPayload> {
    match *payload {
        [value] => Ok(value),
        _ => Err(InvalidPayload),
    }
}

fn bool(payload: &[u8]) -> Result<bool, InvalidPayload> {
    match byte(payload)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(InvalidPayload),
    }
}


impl SettingId {
    /// Group this setting belongs to.
    pub fn group(&self) -> Group {
        match self {
            Self::AncMode | Self::AncLevel | Self::TransparencyLevel | Self::WindNoiseReduction | Self::AdaptiveAnc => {
                Group::NoiseControl
            },
            Self::EqPreset | Self::DolbyAtmos | Self::HeadTracking => Group::Sound,
            Self::VoiceAssistant | Self::WearingPlayPause | Self::WearingTouchControls => Group::Controls,
            Self::WearingCalls | Self::Sidetone | Self::SidetoneLevel => Group::Calls,
            Self::VoicePrompts | Self::VoicePromptLanguage => Group::VoicePrompts,
            Self::LowLatency | Self::Ldac => Group::Connection,
            Self::AutoOff | Self::LedBrightness => Group::Device,
        }
    }

    /// Short human-readable name of this setting.
    pub fn label(&self) -> &'static str {
        match self {
            Self::AncMode => "Noise control",
            Self::AncLevel => "Noise cancelling level",
            Self::TransparencyLevel => "Transparency level",
            Self::WindNoiseReduction => "Wind noise reduction",
            Self::AdaptiveAnc => "Adaptive noise cancelling",
            Self::EqPreset => "EQ preset",
            Self::AutoOff => "Auto-off",
            Self::VoiceAssistant => "Voice assistant",
            Self::VoicePrompts => "Voice prompts",
            Self::VoicePromptLanguage => "Voice prompt language",
            Self::WearingPlayPause => "Wearing detection: playback",
            Self::WearingCalls => "Wearing detection: calls",
            Self::WearingTouchControls => "Wearing detection: touch controls",
            Self::LowLatency => "Low latency mode",
            Self::LedBrightness => "LED brightness",
            Self::Sidetone => "Sidetone",
            Self::SidetoneLevel => "Sidetone level",
            Self::DolbyAtmos => "Dolby Atmos",
            Self::HeadTracking => "Head tracking",
            Self::Ldac => "LDAC",
        }
    }

    /// Human-readable description of this setting.
    pub fn description(&self) -> &'static str {
        match self {
            Self::AncMode => "Active noise cancelling, transparency, or neither.",
            Self::AncLevel => "Strength of the active noise cancelling.",
            Self::TransparencyLevel => "How much of the surroundings can be heard in transparency mode.",
            Self::WindNoiseReduction => "Reduce noise caused by wind.",
            Self::AdaptiveAnc => "Adjust the noise cancelling to the surroundings.",
            Self::EqPreset => "Sound profile.",
            Self::AutoOff => "Time after which the device turns off when not in use.",
            Self::VoiceAssistant => "Access the voice assistant of the connected phone via the touch controls.",
            Self::VoicePrompts => "Announcements, e.g. when changing the noise control mode.",
            Self::VoicePromptLanguage => "Language of the voice prompts.",
            Self::WearingPlayPause => "Pause playback when taking the device off and resume it when putting it on.",
            Self::WearingCalls => "Accept calls when putting the device on and end them when taking it off.",
            Self::WearingTouchControls => "Turn off the touch controls while the device is not worn.",
            Self::LowLatency => "Reduce the audio delay, e.g. for games.",
            Self::LedBrightness => "Brightness of the status LED.",
            Self::Sidetone => "Hear your own voice during calls.",
            Self::SidetoneLevel => "Volume of your own voice during calls.",
            Self::DolbyAtmos => "Spatial audio via Dolby Atmos.",
            Self::HeadTracking => "Keep the spatial audio in place when turning your head.",
            Self::Ldac => "Use the LDAC codec for higher audio quality, if the phone supports it.",
        }
    }

    /// Value of this setting from its number form, see
    /// [`SettingValue::to_number`].
    pub fn from_number(&self, value: i64) -> Result<SettingValue, InvalidValue> {
        let byte = || u8::try_from(value).map_err(|_| InvalidValue);
        let on = || match value {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(InvalidValue),
        };

        let value = match self {
            Self::AncMode => SettingValue::AncMode(AncMode::from_primitive(byte()?)),
            Self::AncLevel => SettingValue::AncLevel(byte()?),
            Self::TransparencyLevel => SettingValue::TransparencyLevel(byte()?),
            Self::WindNoiseReduction => SettingValue::WindNoiseReduction(on()?),
            Self::AdaptiveAnc => SettingValue::AdaptiveAnc(on()?),
            Self::EqPreset => SettingValue::EqPreset(EqPreset::from_primitive(byte()?)),
            Self::AutoOff => {
                let minutes = u16::try_from(value).map_err(|_| InvalidValue)?;
                SettingValue::AutoOff(AutoOff::from_minutes(minutes))
            },
            Self::VoiceAssistant => SettingValue::VoiceAssistant(on()?),
            Self::VoicePrompts => SettingValue::VoicePrompts(on()?),
            Self::VoicePromptLanguage => SettingValue::VoicePromptLanguage(Language::from_primitive(byte()?)),
            Self::WearingPlayPause => SettingValue::WearingPlayPause(on()?),
            Self::WearingCalls => SettingValue::WearingCalls(on()?),
            Self::WearingTouchControls => SettingValue::WearingTouchControls(on()?),
            Self::LowLatency => SettingValue::LowLatency(on()?),
            Self::LedBrightness => SettingValue::LedBrightness(LedBrightness::from_primitive(byte()?)),
            Self::Sidetone => SettingValue::Sidetone(on()?),
            Self::SidetoneLevel => SettingValue::SidetoneLevel(byte()?),
            Self::DolbyAtmos => SettingValue::DolbyAtmos(on()?),
            Self::HeadTracking => SettingValue::HeadTracking(on()?),
            Self::Ldac => SettingValue::Ldac(on()?),
        };

        Ok(value)
    }
}


/// Values offered for a setting, see [`SettingId::values`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Values {
    /// On or off.
    Bool,

    /// Levels in the given range.
    Range(RangeInclusive<u8>),

    /// One of the given values.
    List(&'static [SettingValue]),
}

impl Values {
    /// Whether the given value is offered. Only checks the value, not the
    /// setting it belongs to.
    pub fn contains(&self, value: &SettingValue) -> bool {
        use SettingValue as V;

        match (self, value) {
            (Self::List(values), value) => values.contains(value),
            (Self::Range(range), V::AncLevel(l) | V::TransparencyLevel(l) | V::SidetoneLevel(l)) => {
                range.contains(l)
            },
            (Self::Range(_), _) => false,
            (Self::Bool, _) => true,
        }
    }
}


/// Value of a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingValue {
    AncMode(AncMode),

    /// 0 to 5.
    AncLevel(u8),

    /// 0 to 5.
    TransparencyLevel(u8),

    WindNoiseReduction(bool),
    AdaptiveAnc(bool),
    EqPreset(EqPreset),
    AutoOff(AutoOff),
    VoiceAssistant(bool),
    VoicePrompts(bool),
    VoicePromptLanguage(Language),
    WearingPlayPause(bool),
    WearingCalls(bool),
    WearingTouchControls(bool),
    LowLatency(bool),
    LedBrightness(LedBrightness),
    Sidetone(bool),

    /// 1 to 5.
    SidetoneLevel(u8),

    DolbyAtmos(bool),
    HeadTracking(bool),
    Ldac(bool),
}

impl SettingValue {
    pub fn id(&self) -> SettingId {
        match self {
            Self::AncMode(_) => SettingId::AncMode,
            Self::AncLevel(_) => SettingId::AncLevel,
            Self::TransparencyLevel(_) => SettingId::TransparencyLevel,
            Self::WindNoiseReduction(_) => SettingId::WindNoiseReduction,
            Self::AdaptiveAnc(_) => SettingId::AdaptiveAnc,
            Self::EqPreset(_) => SettingId::EqPreset,
            Self::AutoOff(_) => SettingId::AutoOff,
            Self::VoiceAssistant(_) => SettingId::VoiceAssistant,
            Self::VoicePrompts(_) => SettingId::VoicePrompts,
            Self::VoicePromptLanguage(_) => SettingId::VoicePromptLanguage,
            Self::WearingPlayPause(_) => SettingId::WearingPlayPause,
            Self::WearingCalls(_) => SettingId::WearingCalls,
            Self::WearingTouchControls(_) => SettingId::WearingTouchControls,
            Self::LowLatency(_) => SettingId::LowLatency,
            Self::LedBrightness(_) => SettingId::LedBrightness,
            Self::Sidetone(_) => SettingId::Sidetone,
            Self::SidetoneLevel(_) => SettingId::SidetoneLevel,
            Self::DolbyAtmos(_) => SettingId::DolbyAtmos,
            Self::HeadTracking(_) => SettingId::HeadTracking,
            Self::Ldac(_) => SettingId::Ldac,
        }
    }

    /// Encode this value as payload of the write command. Fails for unknown
    /// or out-of-range values.
    pub fn encode(&self) -> Result<Vec<u8>, InvalidValue> {
        let id = self.id();

        // Entry of a list, written on its own.
        let entry = |status: u8| vec![(id.entry_type().unwrap() << 2) | status];

        let payload = match *self {
            Self::AncMode(AncMode::Unknown(_)) => return Err(InvalidValue),
            Self::AncMode(mode) => vec![mode.into()],
            Self::AncLevel(level @ 0..=5) => vec![level],
            Self::AncLevel(_) => return Err(InvalidValue),
            Self::TransparencyLevel(level @ 0..=5) => vec![level],
            Self::TransparencyLevel(_) => return Err(InvalidValue),
            Self::EqPreset(EqPreset::Unknown(_)) => return Err(InvalidValue),
            Self::EqPreset(preset) => vec![preset.into()],
            Self::AutoOff(auto_off) => {
                // Values above 255 minutes are encoded as 16-bit value, see
                // the 360 minutes offered for the AVENTHO 300.
                match auto_off.minutes() {
                    m @ 0..=255 => vec![m as u8],
                    m => m.to_be_bytes().to_vec(),
                }
            },
            Self::VoicePromptLanguage(Language::Unknown(_)) => return Err(InvalidValue),
            Self::VoicePromptLanguage(language) => vec![language.into()],
            Self::LedBrightness(LedBrightness::Unknown(_)) => return Err(InvalidValue),
            Self::LedBrightness(brightness) => vec![brightness.into()],
            Self::SidetoneLevel(level @ 1..=5) => vec![level],
            Self::SidetoneLevel(_) => return Err(InvalidValue),
            Self::WearingPlayPause(on)
            | Self::WearingCalls(on)
            | Self::WearingTouchControls(on) => entry(!on as u8),
            Self::DolbyAtmos(on) | Self::HeadTracking(on) => entry(on as u8),
            Self::VoiceAssistant(on)
            | Self::VoicePrompts(on)
            | Self::Sidetone(on) => vec![!on as u8],
            Self::WindNoiseReduction(on)
            | Self::AdaptiveAnc(on)
            | Self::LowLatency(on)
            | Self::Ldac(on) => vec![on as u8],
        };

        Ok(payload)
    }
}

impl SettingValue {
    /// The value as number: 0 or 1 for switches, the level for levels, and
    /// the value sent to the device otherwise, e.g. minutes for the auto-off
    /// timer. Inverse of [`SettingId::from_number`].
    pub fn to_number(&self) -> i64 {
        match *self {
            Self::AncMode(mode) => u8::from(mode).into(),
            Self::AncLevel(level)
            | Self::TransparencyLevel(level)
            | Self::SidetoneLevel(level) => level.into(),
            Self::EqPreset(preset) => u8::from(preset).into(),
            Self::AutoOff(auto_off) => auto_off.minutes().into(),
            Self::VoicePromptLanguage(language) => u8::from(language).into(),
            Self::LedBrightness(brightness) => u8::from(brightness).into(),
            Self::WindNoiseReduction(on)
            | Self::AdaptiveAnc(on)
            | Self::VoiceAssistant(on)
            | Self::VoicePrompts(on)
            | Self::WearingPlayPause(on)
            | Self::WearingCalls(on)
            | Self::WearingTouchControls(on)
            | Self::LowLatency(on)
            | Self::Sidetone(on)
            | Self::DolbyAtmos(on)
            | Self::HeadTracking(on)
            | Self::Ldac(on) => on.into(),
        }
    }

    /// Short human-readable name of this value.
    pub fn label(&self) -> String {
        let label = match self {
            Self::AncMode(AncMode::Off) => "Off",
            Self::AncMode(AncMode::Anc) => "Noise cancelling",
            Self::AncMode(AncMode::Transparency) => "Transparency",
            Self::EqPreset(EqPreset::Off) => "Off",
            Self::EqPreset(EqPreset::Custom) => "Custom",
            Self::EqPreset(EqPreset::Bass) => "Bass",
            Self::EqPreset(EqPreset::Smooth) => "Smooth",
            Self::EqPreset(EqPreset::Loudness) => "Loudness",
            Self::EqPreset(EqPreset::Neutral) => "Neutral",
            Self::EqPreset(EqPreset::Speech) => "Speech",
            Self::AutoOff(AutoOff::Never) => "Never",
            Self::AutoOff(AutoOff::After { minutes }) => return format!("{minutes} minutes"),
            Self::VoicePromptLanguage(Language::Chinese) => "Chinese",
            Self::VoicePromptLanguage(Language::English) => "English",
            Self::VoicePromptLanguage(Language::German) => "German",
            Self::LedBrightness(LedBrightness::Dark) => "Dark",
            Self::LedBrightness(LedBrightness::Moderate) => "Moderate",
            Self::LedBrightness(LedBrightness::Bright) => "Bright",
            _ => return self.to_string(),
        };

        label.into()
    }

    /// Human-readable description of this value, if it needs one.
    pub fn description(&self) -> Option<&'static str> {
        match self {
            Self::AncMode(AncMode::Anc) => Some("Reduce noise from the surroundings."),
            Self::AncMode(AncMode::Transparency) => Some("Hear the surroundings."),
            Self::EqPreset(EqPreset::Custom) => Some("The custom EQ curve."),
            _ => None,
        }
    }
}

impl fmt::Display for SettingValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AncMode(mode) => write!(f, "{mode}"),
            Self::AncLevel(level)
            | Self::TransparencyLevel(level)
            | Self::SidetoneLevel(level) => write!(f, "{level}"),
            Self::EqPreset(preset) => write!(f, "{preset}"),
            Self::AutoOff(auto_off) => write!(f, "{auto_off}"),
            Self::LedBrightness(brightness) => write!(f, "{brightness}"),
            Self::VoicePromptLanguage(language) => write!(f, "{language}"),
            Self::WindNoiseReduction(on)
            | Self::AdaptiveAnc(on)
            | Self::VoiceAssistant(on)
            | Self::VoicePrompts(on)
            | Self::WearingPlayPause(on)
            | Self::WearingCalls(on)
            | Self::WearingTouchControls(on)
            | Self::LowLatency(on)
            | Self::Sidetone(on)
            | Self::DolbyAtmos(on)
            | Self::HeadTracking(on)
            | Self::Ldac(on) => write!(f, "{}", if *on { "on" } else { "off" }),
        }
    }
}


/// Auto-off timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoOff {
    Never,

    /// Turn off after the given number of minutes. The app offers 15, 30, 60,
    /// and 120 minutes, and additionally 360 minutes for the AVENTHO 300.
    After { minutes: u16 },
}

impl AutoOff {
    pub fn from_minutes(minutes: u16) -> Self {
        match minutes {
            0 => Self::Never,
            minutes => Self::After { minutes },
        }
    }

    pub fn minutes(&self) -> u16 {
        match self {
            Self::Never => 0,
            Self::After { minutes } => *minutes,
        }
    }
}

impl fmt::Display for AutoOff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Never => write!(f, "never"),
            Self::After { minutes } => write!(f, "{minutes}min"),
        }
    }
}


/// Language of the voice prompts. The app offers English and German.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum Language {
    Chinese = 1,
    English = 2,
    German = 3,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl Language {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chinese => "chinese",
            Self::English => "english",
            Self::German => "german",
            Self::Unknown(_) => "unknown",
        }
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(value) => write!(f, "unknown ({value})"),
            _ => write!(f, "{}", self.as_str()),
        }
    }
}


/// LED brightness.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum LedBrightness {
    Dark = 0,
    Moderate = 1,
    Bright = 2,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl LedBrightness {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Moderate => "moderate",
            Self::Bright => "bright",
            Self::Unknown(_) => "unknown",
        }
    }
}

impl fmt::Display for LedBrightness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(value) => write!(f, "unknown ({value})"),
            _ => write!(f, "{}", self.as_str()),
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_values() {
        let level = |l| SettingValue::AncLevel(l);
        assert!(SettingId::AncLevel.values(Model::Amiron300).contains(&level(0)));
        assert!(!SettingId::AncLevel.values(Model::Aventho300).contains(&level(0)));
        assert!(SettingId::AncLevel.values(Model::Aventho300).contains(&level(5)));
        assert!(!SettingId::AncLevel.values(Model::Aventho300).contains(&level(6)));

        let auto_off = |minutes| SettingValue::AutoOff(AutoOff::After { minutes });
        assert!(SettingId::AutoOff.values(Model::Aventho300).contains(&auto_off(360)));
        assert!(!SettingId::AutoOff.values(Model::Amiron300).contains(&auto_off(360)));
        assert!(!SettingId::AutoOff.values(Model::Aventho300).contains(&auto_off(45)));

        // Every setting has offered values, and offered values can be encoded.
        for model in [Model::Amiron300, Model::Aventho300] {
            for id in SettingId::supported(model) {
                if let Values::List(values) = id.values(model) {
                    for value in values {
                        assert_eq!(value.id(), *id);
                        value.encode().unwrap();
                    }
                }
            }
        }

        assert!(SettingId::Ldac.disconnects(Model::Amiron300));
        assert!(!SettingId::VoicePromptLanguage.disconnects(Model::Amiron300));
        assert!(SettingId::VoicePromptLanguage.disconnects(Model::Aventho300));
        assert!(!SettingId::AncMode.disconnects(Model::Aventho300));
    }

    #[test]
    fn test_numbers() {
        for model in [Model::Amiron300, Model::Aventho300] {
            for id in SettingId::supported(model) {
                let values = match id.values(model) {
                    Values::Bool => vec![id.from_number(0).unwrap(), id.from_number(1).unwrap()],
                    Values::Range(range) => vec![id.from_number((*range.start()).into()).unwrap()],
                    Values::List(values) => values.to_vec(),
                };

                for value in values {
                    assert_eq!(value.id(), *id);
                    assert_eq!(id.from_number(value.to_number()), Ok(value));
                }
            }
        }

        assert_eq!(SettingId::AutoOff.from_number(360), Ok(SettingValue::AutoOff(AutoOff::After { minutes: 360 })));
        assert_eq!(SettingId::AutoOff.from_number(0), Ok(SettingValue::AutoOff(AutoOff::Never)));
        assert_eq!(SettingId::Ldac.from_number(2), Err(InvalidValue));
        assert_eq!(SettingId::AncLevel.from_number(-1), Err(InvalidValue));
        assert_eq!(SettingValue::AutoOff(AutoOff::After { minutes: 15 }).to_string(), "15min");
        assert_eq!(SettingValue::AutoOff(AutoOff::After { minutes: 15 }).label(), "15 minutes");
    }

    #[test]
    fn test_commands() {
        assert_eq!(SettingId::AncMode.read_command(), 0x60);
        assert_eq!(SettingId::AncMode.write_command(), 0x61);
        assert_eq!(SettingId::AutoOff.write_command(), 0x4d);
        assert_eq!(SettingId::HeadTracking.write_command(), 0x7d);

        let wearing: Vec<_> = SettingId::for_read_command(0x64).collect();
        assert_eq!(wearing, [SettingId::WearingPlayPause, SettingId::WearingCalls, SettingId::WearingTouchControls]);
    }

    #[test]
    fn test_names() {
        for id in SettingId::ALL {
            assert_eq!(id.name().parse(), Ok(id));
        }
        assert_eq!("foo".parse::<SettingId>(), Err(InvalidValue));
    }

    #[test]
    fn test_supported() {
        for model in [Model::Amiron300, Model::Aventho300, Model::Unknown(0)] {
            assert!(SettingId::supported(model).contains(&SettingId::AncMode));
        }

        assert!(!SettingId::supported(Model::Amiron300).contains(&SettingId::DolbyAtmos));
        assert!(!SettingId::supported(Model::Aventho300).contains(&SettingId::Ldac));
    }

    #[test]
    fn test_decode() {
        assert_eq!(SettingId::AncMode.decode(&[0x01]), Ok(SettingValue::AncMode(AncMode::Transparency)));
        assert_eq!(SettingId::AutoOff.decode(&[0x1e]), Ok(SettingValue::AutoOff(AutoOff::After { minutes: 30 })));
        assert_eq!(SettingId::AutoOff.decode(&[0x00]), Ok(SettingValue::AutoOff(AutoOff::Never)));
        assert_eq!(SettingId::AutoOff.decode(&[0x01, 0x2c]), Ok(SettingValue::AutoOff(AutoOff::After { minutes: 300 })));
        assert_eq!(SettingId::Ldac.decode(&[0x02]), Err(InvalidPayload));
        assert_eq!(SettingId::AncLevel.decode(&[]), Err(InvalidPayload));

        // Inverted values: 0 on, 1 off.
        assert_eq!(SettingId::VoicePrompts.decode(&[0x00]), Ok(SettingValue::VoicePrompts(true)));
        assert_eq!(SettingId::Sidetone.decode(&[0x01]), Ok(SettingValue::Sidetone(false)));
        assert_eq!(SettingId::VoiceAssistant.decode(&[0x00]), Ok(SettingValue::VoiceAssistant(true)));

        // Values read from the AVENTHO 300.
        let wearing = [0x00, 0x05, 0x08];
        assert_eq!(SettingId::WearingPlayPause.decode(&wearing), Ok(SettingValue::WearingPlayPause(true)));
        assert_eq!(SettingId::WearingCalls.decode(&wearing), Ok(SettingValue::WearingCalls(false)));
        assert_eq!(SettingId::WearingTouchControls.decode(&wearing), Ok(SettingValue::WearingTouchControls(true)));

        let dolby = [0x01, 0x04];
        assert_eq!(SettingId::DolbyAtmos.decode(&dolby), Ok(SettingValue::DolbyAtmos(true)));
        assert_eq!(SettingId::HeadTracking.decode(&dolby), Ok(SettingValue::HeadTracking(false)));
        assert_eq!(SettingId::DolbyAtmos.decode(&[0x02, 0x05]), Ok(SettingValue::DolbyAtmos(true)));
        assert_eq!(SettingId::HeadTracking.decode(&[0x00]), Err(InvalidPayload));

        assert_eq!(SettingId::LedBrightness.decode(&[0x01]), Ok(SettingValue::LedBrightness(LedBrightness::Moderate)));
        assert_eq!(SettingId::SidetoneLevel.decode(&[0x03]), Ok(SettingValue::SidetoneLevel(3)));

        // Read from the AVENTHO 300 right after changing the language.
        let german = SettingValue::VoicePromptLanguage(Language::German);
        assert_eq!(SettingId::VoicePromptLanguage.decode(&[0x83]), Ok(german));
        assert_eq!(SettingId::VoicePromptLanguage.decode(&[0x03]), Ok(german));
    }

    #[test]
    fn test_encode() {
        // Values as sent by the app.
        assert_eq!(SettingValue::AncMode(AncMode::Anc).encode(), Ok(vec![0x02]));
        assert_eq!(SettingValue::AncLevel(4).encode(), Ok(vec![0x04]));
        assert_eq!(SettingValue::EqPreset(EqPreset::Speech).encode(), Ok(vec![0x0a]));
        assert_eq!(SettingValue::AutoOff(AutoOff::After { minutes: 120 }).encode(), Ok(vec![0x78]));
        assert_eq!(SettingValue::AutoOff(AutoOff::Never).encode(), Ok(vec![0x00]));
        assert_eq!(SettingValue::Ldac(true).encode(), Ok(vec![0x01]));
        assert_eq!(SettingValue::WearingCalls(false).encode(), Ok(vec![0x05]));
        assert_eq!(SettingValue::VoicePrompts(false).encode(), Ok(vec![0x01]));

        // Single Dolby entries, verified with the AVENTHO 300.
        assert_eq!(SettingValue::DolbyAtmos(true).encode(), Ok(vec![0x01]));
        assert_eq!(SettingValue::HeadTracking(false).encode(), Ok(vec![0x04]));

        assert_eq!(SettingValue::AutoOff(AutoOff::After { minutes: 360 }).encode(), Ok(vec![0x01, 0x68]));

        assert_eq!(SettingValue::AncMode(AncMode::Unknown(3)).encode(), Err(InvalidValue));
        assert_eq!(SettingValue::AncLevel(6).encode(), Err(InvalidValue));
        assert_eq!(SettingValue::TransparencyLevel(6).encode(), Err(InvalidValue));
        assert_eq!(SettingValue::EqPreset(EqPreset::Unknown(1)).encode(), Err(InvalidValue));
        assert_eq!(SettingValue::SidetoneLevel(0).encode(), Err(InvalidValue));
        assert_eq!(SettingValue::LedBrightness(LedBrightness::Unknown(3)).encode(), Err(InvalidValue));
        assert_eq!(SettingValue::VoicePromptLanguage(Language::English).encode(), Ok(vec![0x02]));
        assert_eq!(SettingValue::VoicePromptLanguage(Language::Unknown(0)).encode(), Err(InvalidValue));
    }
}
