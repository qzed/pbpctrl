//! Types of the information provided by the buds.

use std::fmt;

use maestro::protocol::types::{
    BatteryInfo, BatteryState, DeviceBatteryInfo, HardwareVersion,
};

use crate::settings::SettingValue;
use crate::states::{StateId, StateValue};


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


/// Name of the color of the buds, from the SKU in the hardware info. `None` if
/// not known.
///
/// The numbers are the ones in the Pixel Buds app (version 1.0.996096625), which
/// has code names for the colors: carbon, fog, real red, limoncello, porcelain,
/// and sky, and for the second generation porcelain, dark haze, raspberry,
/// mojito, and sterling.
pub fn color_name(model: Model, sku: i32) -> Option<&'static str> {
    let name = match (model, sku) {
        (Model::PixelBudsPro, 1) => "Charcoal",
        (Model::PixelBudsPro, 2) => "Fog",
        (Model::PixelBudsPro, 4) => "Coral",
        (Model::PixelBudsPro, 5) => "Lemongrass",
        (Model::PixelBudsPro, 6) => "Porcelain",
        (Model::PixelBudsPro, 9) => "Bay",
        (Model::PixelBudsPro2, 6) => "Porcelain",
        (Model::PixelBudsPro2, 10) => "Hazel",
        (Model::PixelBudsPro2, 11) => "Peony",
        (Model::PixelBudsPro2, 12) => "Wintergreen",
        (Model::PixelBudsPro2, 17) => "Moonstone",
        _ => return None,
    };

    Some(name)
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

    /// The gains of the custom EQ have changed, in dB, one for each band of
    /// [`EQ_BANDS`].
    CustomEq([f32; EQ_BANDS.len()]),

    /// Battery levels have changed.
    Battery(Battery),

    /// A state has changed, e.g. a bud has been put into the case.
    State(StateValue),

    /// A state is not known anymore, e.g. whether a bud is in the case while
    /// the case is closed.
    StateUnknown(StateId),

    /// Changes of settings may have been missed, e.g. because the buds
    /// stopped reporting them for a while. Read the settings again.
    Missed,
}


/// Names of the bands of the custom EQ, from low to high frequencies.
pub const EQ_BANDS: [&str; 5] = ["low bass", "bass", "mid", "treble", "upper treble"];

/// Gains offered for the bands of the custom EQ, in dB.
pub const EQ_GAIN_RANGE: std::ops::RangeInclusive<f32> = -6.0..=6.0;

/// Preset of the EQ. The buds only store gains, so presets are up to the app.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqPreset {
    /// Name, in kebab case.
    pub name: &'static str,

    /// Short human-readable name.
    pub label: &'static str,

    /// Gains in dB, one for each band of [`EQ_BANDS`].
    pub gains: [f32; EQ_BANDS.len()],
}

/// Presets of the Pixel Buds app, where the flat one is the default.
///
/// The gains are the ones the app sets on the Pixel Buds Pro. We assume that
/// they are the same for other models.
pub const EQ_PRESETS: &[EqPreset] = &[
    EqPreset { name: "flat", label: "Flat", gains: [0.0; EQ_BANDS.len()] },
    EqPreset { name: "heavy-bass", label: "Heavy bass", gains: [5.0, 3.0, 0.0, 0.0, 0.0] },
    EqPreset { name: "light-bass", label: "Light bass", gains: [-5.0, -1.5, 0.0, 0.0, 0.0] },
    EqPreset { name: "balanced", label: "Balanced", gains: [-3.5, 0.5, 1.0, -1.0, 2.5] },
    EqPreset { name: "vocal-boost", label: "Vocal boost", gains: [-1.0, 0.0, 4.0, 2.0, 0.0] },
    EqPreset { name: "clarity", label: "Clarity", gains: [-2.0, 0.0, 2.0, 3.0, 5.0] },
];

impl EqPreset {
    /// Whether the given gains are the ones of this preset, apart from
    /// rounding.
    pub fn matches(&self, gains: &[f32]) -> bool {
        self.gains.len() == gains.len()
            && self.gains.iter().zip(gains).all(|(a, b)| (a - b).abs() < 0.01)
    }
}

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
            left: info.left.as_ref().and_then(BatteryLevel::from_info),
            right: info.right.as_ref().and_then(BatteryLevel::from_info),
            case: info.case.as_ref().and_then(BatteryLevel::from_info),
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
    /// The level, if known.
    ///
    /// A bud reports 0% for a moment when it is taken out of the case,
    /// before its actual level. A bud that is really empty is off and does
    /// not report anything, so a level of 0% is unknown unless charging.
    pub fn from_info(info: &DeviceBatteryInfo) -> Option<Self> {
        let level = Self {
            percent: info.level.clamp(0, 100) as u8,
            charging: ChargingState::from_raw(info.state),
        };

        let charging = matches!(level.charging, ChargingState::Charging | ChargingState::ChargingWireless);
        (level.percent > 0 || charging).then_some(level)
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

        assert_eq!(color_name(Model::PixelBudsPro, 4), Some("Coral"));
        assert_eq!(color_name(Model::PixelBudsPro, 3), None);
        assert_eq!(color_name(Model::PixelBudsPro2, 10), Some("Hazel"));
        assert_eq!(color_name(Model::PixelBudsPro2, 4), None);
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

        // Reported for a moment when a bud is taken out of the case.
        let empty = |state: BatteryState| DeviceBatteryInfo { level: 0, state: state.into() };
        assert_eq!(BatteryLevel::from_info(&empty(BatteryState::BatteryNotCharging)), None);
        assert_eq!(BatteryLevel::from_info(&empty(BatteryState::Unknown)), None);
        assert_eq!(
            BatteryLevel::from_info(&empty(BatteryState::BatteryCharging)),
            Some(BatteryLevel { percent: 0, charging: ChargingState::Charging }),
        );
    }
}
