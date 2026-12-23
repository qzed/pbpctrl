//! Battery levels and device details.

use std::fmt;
use std::time::Duration;


/// Part of a device, e.g. a bud of earbuds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Part {
    /// The device as a whole, e.g. headphones.
    Device,

    /// Left bud of earbuds.
    Left,

    /// Right bud of earbuds.
    Right,

    /// Charging case of earbuds.
    Case,
}

impl Part {
    /// Stable name, e.g. `left`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Device => "device",
            Self::Left => "left",
            Self::Right => "right",
            Self::Case => "case",
        }
    }

    /// Short human-readable name, e.g. `Left bud`.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Device => "Device",
            Self::Left => "Left bud",
            Self::Right => "Right bud",
            Self::Case => "Case",
        }
    }
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}


/// Battery levels of all parts of a device with a battery.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Battery {
    pub levels: Vec<BatteryLevel>,
}

impl Battery {
    /// Battery level of the given part.
    pub fn get(&self, part: Part) -> Option<&BatteryLevel> {
        self.levels.iter().find(|l| l.part == part)
    }

    /// Whether the given part can be reached right now, i.e. its battery
    /// level is known. A bud in the closed case cannot be reached, nor can
    /// one that is out of range or empty. A bud in the open case can, and
    /// may not be told apart from a worn one.
    ///
    /// Use this e.g. to show either both buds, or one, together with the
    /// case. For the case, it means that its level is known, which some
    /// devices only report while it is open.
    pub fn is_available(&self, part: Part) -> bool {
        self.get(part).is_some_and(|l| l.percent.is_some())
    }

    /// The parts that can be reached right now, see [`Self::is_available`].
    pub fn available(&self) -> impl Iterator<Item = Part> + '_ {
        self.levels.iter().filter(|l| l.percent.is_some()).map(|l| l.part)
    }
}

/// Battery level of a part of a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BatteryLevel {
    pub part: Part,

    /// Level in percent. `None` if not known, e.g. for a closed case or a
    /// bud that is restarting.
    pub percent: Option<u8>,

    /// Whether the battery is being charged, if reported.
    pub charging: Option<ChargingState>,

    /// Remaining time of use, if reported. Serialized in seconds.
    #[cfg_attr(feature = "serde", serde(default, with = "seconds"))]
    pub remaining: Option<Duration>,
}

/// Whether a battery is being charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum ChargingState {
    NotCharging,

    /// Charging via cable, or in the case.
    Charging,

    ChargingWirelessly,
}

impl ChargingState {
    /// Stable name, e.g. `charging`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::NotCharging => "not-charging",
            Self::Charging => "charging",
            Self::ChargingWirelessly => "charging-wirelessly",
        }
    }
}

impl fmt::Display for ChargingState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}


/// Serialization of an optional duration in whole seconds.
#[cfg(feature = "serde")]
mod seconds {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<Duration>, serializer: S) -> Result<S::Ok, S::Error> {
        value.map(|d| d.as_secs()).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Duration>, D::Error> {
        Ok(Option::<u64>::deserialize(deserializer)?.map(Duration::from_secs))
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_available() {
        let level = |part, percent| BatteryLevel { part, percent, charging: None, remaining: None };

        // The left bud is in the closed case.
        let battery = Battery {
            levels: vec![level(Part::Left, None), level(Part::Right, Some(80)), level(Part::Case, Some(50))],
        };

        assert!(!battery.is_available(Part::Left));
        assert!(battery.is_available(Part::Right));
        assert!(!battery.is_available(Part::Device));
        assert_eq!(battery.available().collect::<Vec<_>>(), [Part::Right, Part::Case]);
    }
}
