//! Types of the information provided by the buds.

use std::fmt;

use maestro::protocol::types::{
    BatteryInfo, BatteryState, DeviceBatteryInfo, HardwareVersion, PlacementInfo,
};

use crate::settings::SettingValue;


/// Model of the buds, from the device type in the hardware info.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    PixelBudsPro,
    PixelBudsPro2,
    Unknown(i32),
}

impl Model {
    pub fn from_device_type(device_type: i32) -> Self {
        match device_type {
            4 | 5 => Self::PixelBudsPro,
            6 => Self::PixelBudsPro2,
            other => Self::Unknown(other),
        }
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PixelBudsPro => write!(f, "Pixel Buds Pro"),
            Self::PixelBudsPro2 => write!(f, "Pixel Buds Pro 2"),
            Self::Unknown(device_type) => write!(f, "unknown ({device_type})"),
        }
    }
}


/// Name of a hardware version of the buds or the case, e.g. `PVT`. `None` if
/// not known.
pub fn hardware_version_name(version: i32) -> Option<String> {
    match HardwareVersion::try_from(version) {
        Ok(HardwareVersion::HwVerUnknown) | Err(_) => None,
        Ok(version) => Some(version.as_str_name().trim_start_matches("HW_VER_").into()),
    }
}


/// Change reported by the buds, see [`Service::events`](crate::Service::events).
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A setting has changed. For settings that the buds store together,
    /// e.g. the hold gesture of both buds, all of them are reported.
    Setting(SettingValue),

    /// Battery levels have changed.
    Battery(Battery),

    /// A bud has been put into or taken out of the case.
    Placement(Placement),

    /// The low latency mode has been turned on or off, e.g. by a game.
    LowLatencyMode(bool),
}

/// Whether the buds are in the case.
///
/// Only reliable for buds the connected bud can reach. A bud in the closed
/// case is reported as not in the case, and its battery level as unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub left_in_case: bool,
    pub right_in_case: bool,
}

impl Placement {
    pub fn from_info(info: &PlacementInfo) -> Self {
        Self { left_in_case: info.left_bud_in_case, right_in_case: info.right_bud_in_case }
    }
}


/// Names of the bands of the custom EQ, from low to high frequencies.
pub const EQ_BANDS: [&str; 5] = ["low bass", "bass", "mid", "treble", "upper treble"];

/// Gains offered for the bands of the custom EQ, in dB.
pub const EQ_GAIN_RANGE: std::ops::RangeInclusive<f32> = -6.0..=6.0;

/// Band of the custom EQ.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqBand {
    pub name: &'static str,

    /// Gain in dB.
    pub gain: f32,
}

impl fmt::Display for EqBand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {:+.1} dB", self.name, self.gain)
    }
}


/// Battery levels. `None` if not known, e.g. for the case while it is
/// closed and no bud is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Battery {
    pub left: Option<BatteryLevel>,
    pub right: Option<BatteryLevel>,
    pub case: Option<BatteryLevel>,
}

impl Battery {
    pub fn from_info(info: &BatteryInfo) -> Self {
        Self {
            left: info.left.as_ref().map(BatteryLevel::from_info),
            right: info.right.as_ref().map(BatteryLevel::from_info),
            case: info.case.as_ref().map(BatteryLevel::from_info),
        }
    }
}

/// Battery level of a bud or the case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryLevel {
    /// Level in percent.
    pub percent: u8,
    pub charging: ChargingState,
}

impl BatteryLevel {
    pub fn from_info(info: &DeviceBatteryInfo) -> Self {
        Self {
            percent: info.level.clamp(0, 100) as u8,
            charging: ChargingState::from_raw(info.state),
        }
    }
}

/// Whether a battery is being charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargingState {
    NotCharging,

    /// Charging via cable, which includes buds in the case.
    Charging,

    ChargingWireless,
    Unknown,
}

impl ChargingState {
    pub fn from_raw(state: i32) -> Self {
        match BatteryState::try_from(state) {
            Ok(BatteryState::BatteryNotCharging) => Self::NotCharging,
            Ok(BatteryState::BatteryCharging) => Self::Charging,
            Ok(BatteryState::BatteryChargingWireless) => Self::ChargingWireless,
            Ok(BatteryState::Unknown) | Err(_) => Self::Unknown,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotCharging => "not charging",
            Self::Charging => "charging",
            Self::ChargingWireless => "charging wirelessly",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for ChargingState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_model() {
        assert_eq!(Model::from_device_type(6), Model::PixelBudsPro2);
        assert_eq!(Model::from_device_type(4), Model::PixelBudsPro);
        assert_eq!(Model::from_device_type(9).to_string(), "unknown (9)");
    }

    #[test]
    fn test_hardware_version() {
        assert_eq!(hardware_version_name(HardwareVersion::HwVerPvt.into()).as_deref(), Some("PVT"));
        assert_eq!(hardware_version_name(HardwareVersion::HwVerUnknown.into()), None);
        assert_eq!(hardware_version_name(1000), None);
    }

    #[test]
    fn test_battery() {
        let info = BatteryInfo {
            case: None,
            left: Some(DeviceBatteryInfo { level: 80, state: BatteryState::BatteryCharging.into() }),
            right: Some(DeviceBatteryInfo { level: 75, state: 7 }),
        };

        let battery = Battery::from_info(&info);
        assert_eq!(battery.case, None);
        assert_eq!(battery.left, Some(BatteryLevel { percent: 80, charging: ChargingState::Charging }));
        assert_eq!(battery.right, Some(BatteryLevel { percent: 75, charging: ChargingState::Unknown }));
    }
}
