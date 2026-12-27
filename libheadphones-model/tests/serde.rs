//! Serialization of the data model.
#![cfg(feature = "serde")]

use std::time::Duration;

use headphones_model::{
    Access, Battery, BatteryLevel, Choice, ChoiceName, Condition, EqBandInfo, FieldId, GroupId, Info, Interruption,
    Part, Prominence, PropertyId, PropertyInfo, Record, Requirement, Unit, Value, ValueKind,
};


fn roundtrip<T>(value: &T) -> serde_json::Value
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let json = serde_json::to_value(value).unwrap();
    let back: T = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(&back, value);
    json
}

#[test]
fn test_ids() {
    let id = PropertyId::from_static("anc-mode");
    assert_eq!(roundtrip(&id), serde_json::json!("anc-mode"));

    // Invalid IDs are rejected when reading.
    assert!(serde_json::from_str::<PropertyId>("\"ANC mode\"").is_err());
}

#[test]
fn test_values() {
    assert_eq!(roundtrip(&Value::Choice(2)), serde_json::json!({ "choice": 2 }));
    assert_eq!(roundtrip(&Value::Flags(vec![0, 2])), serde_json::json!({ "flags": [0, 2] }));

    let kind = ValueKind::Choice(vec![Choice {
        number: 1,
        name: ChoiceName::from_static("off"),
        label: "Off".into(),
        description: None,
        read_only: false,
    }]);
    assert_eq!(
        roundtrip(&kind),
        serde_json::json!({
            "choice": [{ "number": 1, "name": "off", "label": "Off", "description": null, "read_only": false }],
        }),
    );

    // Choices are writable unless marked otherwise.
    let json = serde_json::json!({ "choice": [{ "number": 1, "name": "off", "label": "Off", "description": null }] });
    assert_eq!(serde_json::from_value::<ValueKind>(json).unwrap(), kind);
}

#[test]
fn test_property() {
    let on = Condition::is(PropertyId::from_static("on"), Value::Bool(true));

    let property = PropertyInfo {
        interruption: Some(Interruption::Reconnect),
        writable_when: Some(Requirement { condition: on.clone(), reason: "Only while on.".into() }),
        affects: vec![PropertyId::from_static("eq-preset")],
        ..PropertyInfo::new(
            PropertyId::from_static("custom-eq"),
            Info::new("Custom EQ")
                .group(GroupId::from_static("equalizer"))
                .part(Part::Left)
                .prominence(Prominence::Main)
                .relevant_when(Condition::Any(vec![on.clone(), Condition::All(vec![on])])),
            ValueKind::Gains { bands: vec![EqBandInfo::with_frequency(100.0)], min: -6.0, max: 6.0, step: None },
            Access::SETTING.preview(true),
        )
    };

    // How to show it is on the same level as the rest.
    let json = roundtrip(&property);
    assert_eq!(json["id"], "custom-eq");
    assert_eq!(json["label"], "Custom EQ");
    assert_eq!(json["group"], "equalizer");

    assert_eq!(roundtrip(&Value::Gains(vec![0.5, -1.0])), serde_json::json!({ "gains": [0.5, -1.0] }));
}

#[test]
fn test_conditions() {
    assert_eq!(
        roundtrip(&Condition::both_buds()),
        serde_json::json!({ "all": [{ "available": "left" }, { "available": "right" }] }),
    );
}

#[test]
fn test_bounds() {
    // Missing bounds are left out instead of infinite numbers, which JSON
    // does not have.
    let kind = ValueKind::Float { min: Some(0.0), max: None, step: None, unit: Some(Unit::Percent) };
    assert_eq!(
        roundtrip(&kind),
        serde_json::json!({ "float": { "min": 0.0, "max": null, "step": null, "unit": "percent" } }),
    );
}

#[test]
fn test_records() {
    let record = Record::new()
        .with(FieldId::from_static("seal"), Value::Choice(1))
        .with(FieldId::from_static("fit"), Value::Float(0.5));

    assert_eq!(roundtrip(&record), serde_json::json!([["seal", { "choice": 1 }], ["fit", { "float": 0.5 }]]));

    // Records in records, e.g. the results for each bud.
    let nested = Record::new().with(FieldId::from_static("left"), Value::Record(record));
    assert_eq!(
        roundtrip(&nested),
        serde_json::json!([["left", { "record": [["seal", { "choice": 1 }], ["fit", { "float": 0.5 }]] }]]),
    );
}

#[test]
fn test_battery() {
    let battery = Battery {
        levels: vec![BatteryLevel {
            part: Part::Left,
            percent: Some(80),
            charging: None,
            remaining: Some(Duration::from_secs(3600)),
        }],
    };

    assert_eq!(
        roundtrip(&battery),
        serde_json::json!({ "levels": [{ "part": "left", "percent": 80, "charging": null, "remaining": 3600 }] }),
    );
}
