//! Types of the information provided by the buds.

use std::fmt;

use maestro::protocol::types::{BatteryInfo, BatteryState, DeviceBatteryInfo};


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
