//! Battery levels and device details.

use std::fmt;
use std::time::Duration;


/// Part of a device, e.g. a bud of earbuds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
pub struct Battery {
    pub levels: Vec<BatteryLevel>,
}

impl Battery {
    /// Battery level of the given part.
    pub fn get(&self, part: Part) -> Option<&BatteryLevel> {
        self.levels.iter().find(|l| l.part == part)
    }
}

/// Battery level of a part of a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryLevel {
    pub part: Part,

    /// Level in percent. `None` if not known, e.g. for a closed case or a
    /// bud that is restarting.
    pub percent: Option<u8>,

    /// Whether the battery is being charged, if reported.
    pub charging: Option<ChargingState>,

    /// Remaining time of use, if reported.
    pub remaining: Option<Duration>,
}

/// Whether a battery is being charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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


/// Details about a device, e.g. for an "about" page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Details {
    /// Name stored on the device, if it has one. The name known to the
    /// system may differ.
    pub name: Option<String>,

    /// Firmware versions of the parts of the device.
    pub firmware: Vec<(Part, String)>,

    /// Serial numbers of the parts of the device.
    pub serial_numbers: Vec<(Part, String)>,

    /// Color of the device, if known.
    pub color: Option<String>,

    /// Other information provided by the vendor crate, as pairs of a
    /// human-readable label and value.
    pub other: Vec<(String, String)>,
}
