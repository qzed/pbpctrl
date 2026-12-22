//! Conversion of command output to JSON.
//!
//! Values that are unknown or not available are represented as `null`.

use serde_json::{json, Value};

use maestro::protocol::addr::Peer;
use maestro::protocol::types::{
    BatteryInfo, BatteryState, DeviceBatteryInfo, DosimeterLiveDbMsg, DosimeterSummary, FirmwareVersion,
    HardwareConfig, HardwareInfo, HardwareVersion, HeadGestureResult, HeadGestureType, PlacementInfo,
    RuntimeInfo, SoftwareInfo,
};
use maestro::service::settings::{
    AncState, AncrGestureLoop, EqBands, GestureControl, HeadGestureState, RegularActionTarget, VolumeAsymmetry,
};

use crate::{exposure_percent, parse_build_timestamp, EartipVerdict, SealResult};
use crate::time::format_iso;


pub trait ToJson {
    fn to_json(&self) -> Value;
}

impl ToJson for bool {
    fn to_json(&self) -> Value {
        json!(self)
    }
}

impl ToJson for AncState {
    fn to_json(&self) -> Value {
        match self {
            AncState::Unknown(_) => Value::Null,
            state => json!(state.to_string()),
        }
    }
}

impl ToJson for RegularActionTarget {
    fn to_json(&self) -> Value {
        match self {
            RegularActionTarget::Unknown(_) => Value::Null,
            target => json!(target.to_string()),
        }
    }
}

impl ToJson for GestureControl {
    fn to_json(&self) -> Value {
        json!({ "left": self.left.to_json(), "right": self.right.to_json() })
    }
}

impl ToJson for AncrGestureLoop {
    fn to_json(&self) -> Value {
        json!({
            "active": self.active,
            "off": self.off,
            "aware": self.aware,
            "adaptive": self.adaptive,
        })
    }
}

impl ToJson for HeadGestureState {
    fn to_json(&self) -> Value {
        match self {
            HeadGestureState::Disabled => json!(false),
            HeadGestureState::Enabled => json!(true),
            HeadGestureState::Unknown(_) => Value::Null,
        }
    }
}

impl ToJson for EqBands {
    fn to_json(&self) -> Value {
        json!({
            "low_bass": number(self.low_bass()),
            "bass": number(self.bass()),
            "mid": number(self.mid()),
            "treble": number(self.treble()),
            "upper_treble": number(self.upper_treble()),
        })
    }
}

/// Balance as used for changing the setting, and the resulting volume of each
/// bud in percent.
impl ToJson for VolumeAsymmetry {
    fn to_json(&self) -> Value {
        json!({
            "value": self.value(),
            "left": (100 - self.value()).min(100),
            "right": (100 + self.value()).min(100),
        })
    }
}


pub fn error(err: &anyhow::Error) -> Value {
    json!({ "error": format!("{err:#}") })
}

pub fn software(info: &SoftwareInfo) -> Value {
    let firmware = info.firmware.as_ref();

    let version = |fw: Option<&FirmwareVersion>| fw.map(|fw| json!({
        "version": fw.version_string,
        "build_time": parse_build_timestamp(&fw.build_timestamp).map(format_iso),
    }));

    json!({
        "firmware": {
            "case": version(firmware.and_then(|fw| fw.case.as_ref())),
            "left": version(firmware.and_then(|fw| fw.left.as_ref())),
            "right": version(firmware.and_then(|fw| fw.right.as_ref())),
        },
        "clock": clock(info.timestamp_ms),
        "random_id": format!("{:#018x}", info.random_id),
    })
}

pub fn hardware(info: &HardwareInfo) -> Value {
    let version = |version: Option<i32>| match version.map(HardwareVersion::try_from) {
        Some(Ok(HardwareVersion::HwVerUnknown)) | Some(Err(_)) | None => Value::Null,
        Some(Ok(version)) => json!(version.as_str_name().trim_start_matches("HW_VER_")),
    };

    let config = |config: Option<&HardwareConfig>| json!({
        "case": config.and_then(|c| string(&c.case)),
        "left": config.and_then(|c| string(&c.left)),
        "right": config.and_then(|c| string(&c.right)),
    });

    let serial = info.serial_number.as_ref();

    json!({
        "device_type": info.device_type,
        "model": match googlepixel::Model::from_device_type(info.device_type) {
            googlepixel::Model::Unknown(_) => None,
            model => Some(model.to_string()),
        },
        "sku": info.sku,
        "hardware_version": {
            "case": version(info.case_version),
            "buds": version(info.bud_version),
        },
        "fatp_config": config(info.fatp_config.as_ref()),
        "smt_config": config(info.smt_config.as_ref()),
        "serial_number": {
            "case": serial.and_then(|s| string(&s.case)),
            "left": serial.and_then(|s| string(&s.left)),
            "right": serial.and_then(|s| string(&s.right)),
        },
    })
}

pub fn runtime(info: &RuntimeInfo, local: Option<Peer>, remote: Option<Peer>) -> Value {
    json!({
        "clock": clock(info.timestamp_ms),
        "battery": info.battery_info.as_ref().map(battery),
        "in_case": info.placement.as_ref().map(in_case),
        "low_latency_mode": info.placement.as_ref().map(|p| p.low_latency_mode),
        "connection": {
            "local": local.map(|peer| format!("{peer:?}")),
            "remote": remote.map(|peer| format!("{peer:?}")),
        },
    })
}

pub fn battery(info: &BatteryInfo) -> Value {
    let device = |battery: Option<&DeviceBatteryInfo>| battery.map(|battery| {
        let state = match BatteryState::try_from(battery.state) {
            Ok(BatteryState::BatteryNotCharging) => Some("not-charging"),
            Ok(BatteryState::BatteryCharging) => Some("charging"),
            Ok(BatteryState::BatteryChargingWireless) => Some("charging-wirelessly"),
            Ok(BatteryState::Unknown) | Err(_) => None,
        };

        json!({ "level": battery.level, "state": state })
    });

    json!({
        "case": device(info.case.as_ref()),
        "left": device(info.left.as_ref()),
        "right": device(info.right.as_ref()),
    })
}

pub fn in_case(info: &PlacementInfo) -> Value {
    json!({ "left": info.left_bud_in_case, "right": info.right_bud_in_case })
}

pub fn hearing(live: &DosimeterLiveDbMsg, left: Option<&DosimeterSummary>, right: Option<&DosimeterSummary>) -> Value {
    let exposure = |value: f32, limit: f32| json!({
        "pa2h": number(value * DosimeterSummary::EXPOSURE_TO_PA2H),
        "who_limit_percent": number(exposure_percent(value, limit)),
    });

    let summary = |summary: Option<&DosimeterSummary>| summary.map(|summary| json!({
        "last_24_hours": exposure(summary.daily_exposure(), DosimeterSummary::DAILY_EXPOSURE_LIMIT),
        "last_7_days": exposure(summary.weekly_exposure(), DosimeterSummary::WEEKLY_EXPOSURE_LIMIT),
    }));

    json!({
        "volume_db": live.volume_db().map(number),
        "exposure": { "left": summary(left), "right": summary(right) },
    })
}

pub fn eartip_seal(left: &SealResult, right: &SealResult) -> Value {
    let bud = |result: &SealResult| match result {
        Ok(result) => {
            let verdict = match EartipVerdict::from(result) {
                EartipVerdict::Good => "good",
                EartipVerdict::NeedsAdjustment => "needs-adjustment",
                EartipVerdict::TooNoisy => "too-noisy",
                EartipVerdict::Invalid => "invalid",
            };

            json!({
                "result": verdict,
                "fit": number(result.fit_score),
                "noise": number(result.noise_score),
            })
        },
        Err(err) => error(err),
    };

    json!({ "left": bud(left), "right": bud(right) })
}

pub fn head_gesture(result: &HeadGestureResult) -> Value {
    let gesture = result.event.as_ref().map_or(result.gesture, |event| event.gesture);

    let name = match HeadGestureType::try_from(gesture) {
        Ok(HeadGestureType::HeadGestureNod) => Some("nod"),
        Ok(HeadGestureType::HeadGestureShake) => Some("shake"),
        _ => None,
    };

    json!({ "gesture": name, "count": result.event.as_ref().map(|event| event.count) })
}


fn clock(timestamp_ms: i64) -> String {
    format_iso(timestamp_ms.div_euclid(1000))
}

fn string(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

/// Convert via the shortest decimal representation, as casting to `f64` adds
/// meaningless digits (e.g., `0.1` turns into `0.10000000149011612`).
fn number(value: f32) -> Value {
    json!(value.to_string().parse::<f64>().ok().filter(|value| value.is_finite()))
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_number() {
        assert_eq!(number(0.1).to_string(), "0.1");
        assert_eq!(number(-2.5).to_string(), "-2.5");
        assert_eq!(number(f32::NAN), Value::Null);
        assert_eq!(number(f32::INFINITY), Value::Null);
    }

    #[test]
    fn test_settings() {
        assert_eq!(AncState::Active.to_json(), json!("active"));
        assert_eq!(AncState::Unknown(42).to_json(), Value::Null);
        assert_eq!(HeadGestureState::Enabled.to_json(), json!(true));
        assert_eq!(
            VolumeAsymmetry::from_normalized(20).to_json(),
            json!({ "value": 20, "left": 80, "right": 100 }),
        );
        assert_eq!(
            VolumeAsymmetry::from_normalized(-20).to_json(),
            json!({ "value": -20, "left": 100, "right": 80 }),
        );
        assert_eq!(
            EqBands::new(0.1, 0.0, -1.5, 6.0, 0.0).to_json(),
            json!({ "low_bass": 0.1, "bass": 0.0, "mid": -1.5, "treble": 6.0, "upper_treble": 0.0 }),
        );
    }

    #[test]
    fn test_battery() {
        let info = BatteryInfo {
            case: None,
            left: Some(DeviceBatteryInfo { level: 0, state: 1 }),
            right: Some(DeviceBatteryInfo { level: 65, state: 42 }),
        };

        assert_eq!(battery(&info), json!({
            "case": null,
            "left": { "level": 0, "state": "not-charging" },
            "right": { "level": 65, "state": null },
        }));
    }

    #[test]
    fn test_eartip_seal() {
        let good = Ok(maestro::protocol::types::EartipFitTestResult { fit_score: 120.5, noise_score: 10.0 });
        let failed = Err(anyhow::anyhow!("bud did not respond"));

        assert_eq!(eartip_seal(&good, &failed), json!({
            "left": { "result": "good", "fit": 120.5, "noise": 10.0 },
            "right": { "error": "bud did not respond" },
        }));
    }

    #[test]
    fn test_error() {
        let err = anyhow::anyhow!("inner").context("outer");
        assert_eq!(error(&err), json!({ "error": "outer: inner" }));
    }
}
