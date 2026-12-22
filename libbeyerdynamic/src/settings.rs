//! Settings that can be read and changed.
//!
//! Each setting has a read command and a write command, the latter having the
//! ID of the former plus one. Only settings whose values are known are
//! included here. Others can be accessed via [`Service::read_raw`] and
//! [`Service::write_raw`].
//!
//! [`Service::read_raw`]: crate::Service::read_raw
//! [`Service::write_raw`]: crate::Service::write_raw

use std::fmt;
use std::str::FromStr;

use num_enum::FromPrimitive;

use crate::types::{AncMode, EqPreset, InvalidPayload};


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

    /// Low latency (gaming) mode.
    LowLatency,

    /// Use of the LDAC codec. The device restarts after changing this.
    Ldac,
}

impl SettingId {
    pub const ALL: [SettingId; 9] = [
        SettingId::AncMode,
        SettingId::AncLevel,
        SettingId::TransparencyLevel,
        SettingId::WindNoiseReduction,
        SettingId::AdaptiveAnc,
        SettingId::EqPreset,
        SettingId::AutoOff,
        SettingId::LowLatency,
        SettingId::Ldac,
    ];

    /// ID of the command for reading this setting.
    pub fn read_command(&self) -> u8 {
        match self {
            Self::AncLevel => 0x30,
            Self::TransparencyLevel => 0x32,
            Self::WindNoiseReduction => 0x34,
            Self::AdaptiveAnc => 0x37,
            Self::EqPreset => 0x44,
            Self::AutoOff => 0x4c,
            Self::AncMode => 0x60,
            Self::LowLatency => 0x62,
            Self::Ldac => 0x7e,
        }
    }

    /// ID of the command for writing this setting.
    pub fn write_command(&self) -> u8 {
        self.read_command() + 1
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
            Self::LowLatency => "low-latency",
            Self::Ldac => "ldac",
        }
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
            Self::LowLatency => SettingValue::LowLatency(bool(payload)?),
            Self::Ldac => SettingValue::Ldac(bool(payload)?),
        };

        Ok(value)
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


/// Value of a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingValue {
    AncMode(AncMode),

    /// 1 to 5.
    AncLevel(u8),

    /// 0 to 5.
    TransparencyLevel(u8),

    WindNoiseReduction(bool),
    AdaptiveAnc(bool),
    EqPreset(EqPreset),
    AutoOff(AutoOff),
    LowLatency(bool),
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
            Self::LowLatency(_) => SettingId::LowLatency,
            Self::Ldac(_) => SettingId::Ldac,
        }
    }

    /// Encode this value as payload of the write command. Fails for unknown
    /// or out-of-range values.
    pub fn encode(&self) -> Result<Vec<u8>, InvalidValue> {
        let payload = match *self {
            Self::AncMode(AncMode::Unknown(_)) => return Err(InvalidValue),
            Self::AncMode(mode) => vec![mode.into()],
            Self::AncLevel(level @ 1..=5) => vec![level],
            Self::AncLevel(_) => return Err(InvalidValue),
            Self::TransparencyLevel(level @ 0..=5) => vec![level],
            Self::TransparencyLevel(_) => return Err(InvalidValue),
            Self::EqPreset(EqPreset::Unknown(_)) => return Err(InvalidValue),
            Self::EqPreset(preset) => vec![preset.into()],
            Self::AutoOff(auto_off) => {
                // Values above 255 minutes are encoded as 16-bit value
                // according to PairFree. Untested, as the app only offers
                // up to 120 minutes.
                match auto_off.minutes() {
                    m @ 0..=255 => vec![m as u8],
                    m => m.to_be_bytes().to_vec(),
                }
            },
            Self::WindNoiseReduction(value)
            | Self::AdaptiveAnc(value)
            | Self::LowLatency(value)
            | Self::Ldac(value) => vec![value as u8],
        };

        Ok(payload)
    }
}

impl fmt::Display for SettingValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AncMode(mode) => write!(f, "{mode}"),
            Self::AncLevel(level) | Self::TransparencyLevel(level) => write!(f, "{level}"),
            Self::EqPreset(preset) => write!(f, "{preset}"),
            Self::AutoOff(auto_off) => write!(f, "{auto_off}"),
            Self::WindNoiseReduction(value)
            | Self::AdaptiveAnc(value)
            | Self::LowLatency(value)
            | Self::Ldac(value) => write!(f, "{}", if *value { "on" } else { "off" }),
        }
    }
}


/// Auto-off timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoOff {
    Never,

    /// Turn off after the given number of minutes. The app offers 15, 30, 60,
    /// and 120 minutes.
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
            Self::After { minutes } => write!(f, "{minutes} min"),
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_commands() {
        assert_eq!(SettingId::AncMode.read_command(), 0x60);
        assert_eq!(SettingId::AncMode.write_command(), 0x61);
        assert_eq!(SettingId::AutoOff.write_command(), 0x4d);
    }

    #[test]
    fn test_names() {
        for id in SettingId::ALL {
            assert_eq!(id.name().parse(), Ok(id));
        }
        assert_eq!("foo".parse::<SettingId>(), Err(InvalidValue));
    }

    #[test]
    fn test_decode() {
        assert_eq!(SettingId::AncMode.decode(&[0x01]), Ok(SettingValue::AncMode(AncMode::Transparency)));
        assert_eq!(SettingId::AutoOff.decode(&[0x1e]), Ok(SettingValue::AutoOff(AutoOff::After { minutes: 30 })));
        assert_eq!(SettingId::AutoOff.decode(&[0x00]), Ok(SettingValue::AutoOff(AutoOff::Never)));
        assert_eq!(SettingId::AutoOff.decode(&[0x01, 0x2c]), Ok(SettingValue::AutoOff(AutoOff::After { minutes: 300 })));
        assert_eq!(SettingId::Ldac.decode(&[0x02]), Err(InvalidPayload));
        assert_eq!(SettingId::AncLevel.decode(&[]), Err(InvalidPayload));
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

        assert_eq!(SettingValue::AutoOff(AutoOff::After { minutes: 300 }).encode(), Ok(vec![0x01, 0x2c]));

        assert_eq!(SettingValue::AncMode(AncMode::Unknown(3)).encode(), Err(InvalidValue));
        assert_eq!(SettingValue::AncLevel(0).encode(), Err(InvalidValue));
        assert_eq!(SettingValue::TransparencyLevel(6).encode(), Err(InvalidValue));
        assert_eq!(SettingValue::EqPreset(EqPreset::Unknown(1)).encode(), Err(InvalidValue));
    }
}
