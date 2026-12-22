//! Information reported by the buds, which can only be read and may change
//! by itself, e.g. whether a bud is in the case.

use std::fmt;
use std::str::FromStr;

use crate::settings::{Group, InvalidValue};
use crate::types::Model;


/// ID of a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateId {
    /// Whether the left bud is in the case.
    LeftInCase,

    /// Whether the right bud is in the case.
    RightInCase,

    /// Whether the low latency mode is on, e.g. turned on by a game.
    LowLatency,

    /// Whether another connected device is playing audio.
    OtherDevicePlaying,

    /// Current volume, in dB.
    Volume,

    /// Sound exposure of the left bud in the last 24 hours, in percent of
    /// the recommended limit.
    LeftDailyExposure,

    /// Sound exposure of the left bud in the last seven days, in percent of
    /// the recommended limit.
    LeftWeeklyExposure,

    /// Sound exposure of the right bud in the last 24 hours, in percent of
    /// the recommended limit.
    RightDailyExposure,

    /// Sound exposure of the right bud in the last seven days, in percent of
    /// the recommended limit.
    RightWeeklyExposure,
}

impl StateId {
    pub const ALL: [StateId; 9] = [
        StateId::LeftInCase,
        StateId::RightInCase,
        StateId::LowLatency,
        StateId::OtherDevicePlaying,
        StateId::Volume,
        StateId::LeftDailyExposure,
        StateId::LeftWeeklyExposure,
        StateId::RightDailyExposure,
        StateId::RightWeeklyExposure,
    ];

    /// States supported by the given model. The volume and sound exposure
    /// are only known to be supported by the Pixel Buds Pro 2.
    pub fn supported(model: Model) -> &'static [StateId] {
        match model {
            Model::PixelBudsPro2 => &Self::ALL,
            Model::PixelBudsPro | Model::Unknown(_) => &Self::ALL[..4],
        }
    }

    /// Name of this state, as used by [`FromStr`].
    pub fn name(&self) -> &'static str {
        match self {
            Self::LeftInCase => "left-in-case",
            Self::RightInCase => "right-in-case",
            Self::LowLatency => "low-latency",
            Self::OtherDevicePlaying => "other-device-playing",
            Self::Volume => "volume",
            Self::LeftDailyExposure => "left-daily-exposure",
            Self::LeftWeeklyExposure => "left-weekly-exposure",
            Self::RightDailyExposure => "right-daily-exposure",
            Self::RightWeeklyExposure => "right-weekly-exposure",
        }
    }

    /// Short human-readable name of this state.
    pub fn label(&self) -> &'static str {
        match self {
            Self::LeftInCase => "Left bud in case",
            Self::RightInCase => "Right bud in case",
            Self::LowLatency => "Low latency mode",
            Self::OtherDevicePlaying => "Other device playing",
            Self::Volume => "Volume",
            Self::LeftDailyExposure => "Left bud: exposure in the last 24 hours",
            Self::LeftWeeklyExposure => "Left bud: exposure in the last 7 days",
            Self::RightDailyExposure => "Right bud: exposure in the last 24 hours",
            Self::RightWeeklyExposure => "Right bud: exposure in the last 7 days",
        }
    }

    /// Human-readable description of this state.
    pub fn description(&self) -> &'static str {
        match self {
            Self::LeftInCase | Self::RightInCase => {
                "Whether the bud is in the case. A bud in the closed case may be reported as not in the case."
            },
            Self::LowLatency => "Whether the low latency mode is on, e.g. turned on by a game.",
            Self::OtherDevicePlaying => {
                "Whether another connected device is playing audio, instead of this one or none."
            },
            Self::Volume => "Current volume of the audio played. Not available while nothing is played.",
            Self::LeftDailyExposure | Self::RightDailyExposure => {
                "Sound exposure measured by the bud in the last 24 hours, relative to the limit recommended by the WHO. Not available while the bud is not reachable, e.g. in the closed case."
            },
            Self::LeftWeeklyExposure | Self::RightWeeklyExposure => {
                "Sound exposure measured by the bud in the last 7 days, relative to the limit recommended by the WHO. Not available while the bud is not reachable, e.g. in the closed case."
            },
        }
    }

    /// Whether changes of this state are reported, see
    /// [`Service::events`](crate::Service::events). The placement of the buds
    /// and the low latency mode are part of the runtime information the buds
    /// send, other states have to be read again.
    pub fn notifies(&self) -> bool {
        matches!(self, Self::LeftInCase | Self::RightInCase | Self::LowLatency)
    }

    /// Group this state belongs to.
    pub fn group(&self) -> Group {
        match self {
            Self::LeftInCase | Self::RightInCase => Group::Device,
            Self::LowLatency | Self::OtherDevicePlaying => Group::Connection,
            Self::Volume
            | Self::LeftDailyExposure
            | Self::LeftWeeklyExposure
            | Self::RightDailyExposure
            | Self::RightWeeklyExposure => Group::Hearing,
        }
    }

    /// Values this state can have.
    pub fn values(&self) -> StateValues {
        match self {
            Self::LeftInCase | Self::RightInCase | Self::LowLatency | Self::OtherDevicePlaying => StateValues::Bool,
            Self::Volume => StateValues::Decibel,
            Self::LeftDailyExposure
            | Self::LeftWeeklyExposure
            | Self::RightDailyExposure
            | Self::RightWeeklyExposure => StateValues::Percent,
        }
    }
}

impl fmt::Display for StateId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl FromStr for StateId {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL.into_iter()
            .find(|id| id.name() == s)
            .ok_or(InvalidValue)
    }
}


/// Values of a state, see [`StateId::values`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateValues {
    /// Yes or no.
    Bool,

    /// A level in dB, zero or more.
    Decibel,

    /// A share in percent, zero or more. Can exceed 100.
    Percent,
}


/// Value of a state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StateValue {
    LeftInCase(bool),
    RightInCase(bool),
    LowLatency(bool),
    OtherDevicePlaying(bool),
    Volume(f32),
    LeftDailyExposure(f32),
    LeftWeeklyExposure(f32),
    RightDailyExposure(f32),
    RightWeeklyExposure(f32),
}

impl StateValue {
    pub fn id(&self) -> StateId {
        match self {
            Self::LeftInCase(_) => StateId::LeftInCase,
            Self::RightInCase(_) => StateId::RightInCase,
            Self::LowLatency(_) => StateId::LowLatency,
            Self::OtherDevicePlaying(_) => StateId::OtherDevicePlaying,
            Self::Volume(_) => StateId::Volume,
            Self::LeftDailyExposure(_) => StateId::LeftDailyExposure,
            Self::LeftWeeklyExposure(_) => StateId::LeftWeeklyExposure,
            Self::RightDailyExposure(_) => StateId::RightDailyExposure,
            Self::RightWeeklyExposure(_) => StateId::RightWeeklyExposure,
        }
    }

    /// The value as number: 0 or 1 for yes or no, and the level or share
    /// otherwise.
    pub fn to_number(&self) -> f64 {
        match *self {
            Self::LeftInCase(on) | Self::RightInCase(on) | Self::LowLatency(on) | Self::OtherDevicePlaying(on) => {
                if on { 1.0 } else { 0.0 }
            },
            Self::Volume(x)
            | Self::LeftDailyExposure(x)
            | Self::LeftWeeklyExposure(x)
            | Self::RightDailyExposure(x)
            | Self::RightWeeklyExposure(x) => x.into(),
        }
    }
}

impl fmt::Display for StateValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LeftInCase(on) | Self::RightInCase(on) | Self::LowLatency(on) | Self::OtherDevicePlaying(on) => {
                write!(f, "{}", if *on { "yes" } else { "no" })
            },
            Self::Volume(x) => write!(f, "{x:.0} dB"),
            Self::LeftDailyExposure(x)
            | Self::LeftWeeklyExposure(x)
            | Self::RightDailyExposure(x)
            | Self::RightWeeklyExposure(x) => write!(f, "{x:.1}%"),
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_names() {
        for id in StateId::ALL {
            assert_eq!(id.name().parse::<StateId>(), Ok(id));
        }
    }

    #[test]
    fn test_supported() {
        assert_eq!(StateId::supported(Model::PixelBudsPro2).len(), StateId::ALL.len());
        assert!(!StateId::supported(Model::PixelBudsPro).contains(&StateId::Volume));
        assert!(StateId::supported(Model::Unknown(0)).contains(&StateId::LeftInCase));
    }

    #[test]
    fn test_numbers() {
        assert_eq!(StateValue::LeftInCase(true).to_number(), 1.0);
        assert_eq!(StateValue::Volume(62.5).to_number(), 62.5);
        assert_eq!(StateValue::Volume(62.5).id(), StateId::Volume);
    }
}
