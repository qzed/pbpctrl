//! Text and JSON forms of the values of devices.

use std::io::Write;

use serde_json::{json, Map, Value as Json};

use headphones::{
    Battery, BatteryLevel, Choice, Condition, Description, EqBandInfo, EqPresetCurve, Error, FieldInfo, Interruption,
    PropertyId, PropertyInfo, Record, Value, ValueKind,
};


/// Print a line to stdout, failing instead of panicking if it is closed.
pub fn print_line(line: impl std::fmt::Display) -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}")?;
    stdout.flush()?;
    Ok(())
}

/// Print a message about what is happening to stderr. Ignored if that is
/// closed, e.g. together with the terminal, as the device may still need to be
/// restored.
pub fn print_note(note: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr(), "{note}");
}


/// JSON form of a value: choices by their names, numbers as numbers, and
/// records as objects.
pub fn value(kind: &ValueKind, value: &Value) -> Json {
    let choice = |choices: &[Choice], number: u32| match choices.iter().find(|c| c.number == number) {
        Some(choice) => json!(choice.name.as_str()),
        None => json!(number),
    };

    match (kind, value) {
        (ValueKind::Choice(choices), Value::Choice(number)) => choice(choices, *number),
        (ValueKind::Flags { choices, .. }, Value::Flags(numbers)) => {
            numbers.iter().map(|n| choice(choices, *n)).collect()
        },
        (_, Value::Bool(on)) => json!(on),
        (_, Value::Int(v)) => json!(v),
        (_, Value::Float(v)) => json!(v),
        (_, Value::Choice(number)) => json!(number),
        (_, Value::Flags(numbers)) => json!(numbers),
        (_, Value::Gains(gains)) => json!(gains),
        (_, Value::Text(text)) => json!(text),
        (ValueKind::Record(fields), Value::Record(r)) => record(fields, r),
        (_, Value::Record(r)) => record(&[], r),
    }
}

/// JSON form of a record, as object of its fields.
pub fn record(fields: &[FieldInfo], record: &Record) -> Json {
    let values = record.iter()
        .map(|(id, v)| {
            let v = match fields.iter().find(|f| f.id == *id) {
                Some(field) => value(&field.kind, v),
                None => json!(v.to_string()),
            };

            (id.to_string(), v)
        })
        .collect::<Map<_, _>>();

    Json::Object(values)
}

/// Text form of a record, as `<field>=<value>` pairs, e.g. for scripts.
/// Fields of records in the record are named by their path, e.g.
/// `left.seal=good`.
pub fn record_pairs(fields: &[FieldInfo], record: &Record) -> String {
    let mut pairs = Vec::new();
    push_pairs(&mut pairs, "", fields, record);
    pairs.join(" ")
}

fn push_pairs(pairs: &mut Vec<String>, prefix: &str, fields: &[FieldInfo], record: &Record) {
    // Declared fields in their order, `none` if missing, e.g. the volume
    // while nothing is played.
    for field in fields {
        match (&field.kind, record.get(&field.id)) {
            (ValueKind::Record(inner), Some(Value::Record(r))) => {
                push_pairs(pairs, &format!("{prefix}{}.", field.id), inner, r);
            },
            (kind, Some(v)) => pairs.push(format!("{prefix}{}={}", field.id, show(kind, v))),
            (_, None) => pairs.push(format!("{prefix}{}=none", field.id)),
        }
    }

    for (id, v) in record.iter().filter(|(id, _)| !fields.iter().any(|f| f.id == **id)) {
        match v {
            Value::Record(r) => push_pairs(pairs, &format!("{prefix}{id}."), &[], r),
            v => pairs.push(format!("{prefix}{id}={v}")),
        }
    }
}

/// Line of the text form of a record, see [`record_lines`].
pub enum Line {
    /// A field with its label and value.
    Value(String, String),

    /// A record in the record, with its label and the lines of its fields.
    Record(String, Vec<Line>),
}

/// Text form of a record, as `<label>: <value>` for each field, with records
/// in the record as sections.
pub fn record_lines(fields: &[FieldInfo], record: &Record) -> Vec<Line> {
    record.iter()
        .map(|(id, v)| {
            let field = fields.iter().find(|f| f.id == *id);
            let label = field.map(|f| f.info.title()).unwrap_or_else(|| id.to_string());

            match (field.map(|f| &f.kind), v) {
                (Some(ValueKind::Record(inner)), Value::Record(r)) => Line::Record(label, record_lines(inner, r)),
                (None, Value::Record(r)) => Line::Record(label, record_lines(&[], r)),
                (Some(kind), v) => Line::Value(label, kind.label(v)),
                (None, v) => Line::Value(label, v.to_string()),
            }
        })
        .collect()
}


/// JSON form of battery levels, as object by part.
pub fn battery(battery: &Battery) -> Json {
    let levels = battery.levels.iter()
        .map(|level| {
            let value = json!({
                "percent": level.percent,
                "charging": level.charging.map(|c| c.name()),
                "remaining": level.remaining.map(|t| t.as_secs()),
            });

            (level.part.name().to_string(), value)
        })
        .collect::<Map<_, _>>();

    Json::Object(levels)
}

/// Text form of a battery level, e.g. `64%, charging, 5h 12min left`.
pub fn battery_level(level: &BatteryLevel) -> String {
    let mut text = match level.percent {
        Some(percent) => format!("{percent}%"),
        None => "unknown".into(),
    };

    if let Some(charging) = level.charging {
        text += &format!(", {charging}");
    }

    if let Some(remaining) = level.remaining {
        let minutes = remaining.as_secs() / 60;
        text += &format!(", {}h {:02}min left", minutes / 60, minutes % 60);
    }

    text
}

/// Text form of a value: numbers rounded and with their unit, e.g. `0.2%`,
/// and other values in the form "set" takes, e.g. choices by name.
pub fn show(kind: &ValueKind, value: &Value) -> String {
    match kind {
        ValueKind::Int { .. } | ValueKind::Float { .. } => kind.label(value),
        _ => kind.format(value),
    }
}

/// Text form of battery levels on one line, e.g. `left 64%, charging;
/// right 55%, 3h 10min left`.
pub fn battery_line(battery: &Battery) -> String {
    let levels: Vec<_> = battery.levels.iter()
        .map(|level| format!("{} {}", level.part.name(), battery_level(level)))
        .collect();

    levels.join("; ")
}


/// The values a kind takes, e.g. `off, anc, transparency` or `0..5`.
pub fn offered(kind: &ValueKind) -> String {
    // Read-only choices are only reported by the device.
    let names = |choices: &[Choice]| {
        choices.iter().filter(|c| !c.read_only).map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ")
    };

    let range = |min: Option<String>, max: Option<String>| match (min, max) {
        (Some(min), Some(max)) => format!("{min}..{max}"),
        (Some(min), None) => format!("{min} or more"),
        (None, Some(max)) => format!("up to {max}"),
        (None, None) => "any number".into(),
    };

    match kind {
        ValueKind::Switch => "on, off".into(),
        ValueKind::Bool => "yes, no".into(),
        ValueKind::Int { min, max, unit } => {
            let unit = unit.map(|u| u.symbol()).unwrap_or_default();
            format!("{}{unit}", range(min.map(|v| v.to_string()), max.map(|v| v.to_string())))
        },
        ValueKind::Float { min, max, step, unit } => {
            let unit = unit.map(|u| u.symbol()).unwrap_or_default();
            let step = step.map(|s| format!(" in steps of {s}")).unwrap_or_default();
            format!("{}{unit}{step}", range(min.map(|v| v.to_string()), max.map(|v| v.to_string())))
        },
        ValueKind::Choice(choices) => names(choices),
        ValueKind::Flags { choices, min } => {
            let at_least = if *min > 0 { format!(", at least {min}") } else { String::new() };
            format!("any of {}{at_least}, separated by commas", names(choices))
        },
        ValueKind::Gains { bands, min, max, step, .. } => {
            let step = step.map(|s| format!(" in steps of {s}")).unwrap_or_default();
            format!("{} gains, {min}..{max} dB{step}, separated by commas", bands.len())
        },
        ValueKind::Text { min_bytes, max_bytes } => match max_bytes {
            Some(max) => format!("text of {min_bytes} to {max} bytes"),
            None => "text".into(),
        },
        ValueKind::Record(fields) => {
            let ids: Vec<_> = fields.iter().map(|f| f.id.as_str()).collect();
            format!("record of {}", ids.join(", "))
        },
    }
}

/// How a property can be accessed, e.g. `read, write, reported`.
pub fn access(property: &PropertyInfo) -> String {
    let access = property.access;
    let names = [
        (access.read, "read"),
        (access.write, "write"),
        (access.preview, "preview"),
        (access.notify, "reported"),
    ];

    names.iter().filter(|(on, _)| *on).map(|(_, name)| *name).collect::<Vec<_>>().join(", ")
}


/// What happens to the connection when changing a setting.
pub fn interruption(interruption: Interruption) -> &'static str {
    match interruption {
        Interruption::Reconnect => "The device disconnects for a moment to apply this change.",
        Interruption::Restart => "The device restarts to apply this change, and is not available for a while.",
    }
}

/// When a condition holds, e.g. `only while anc-mode is anc`, with the values
/// in the form accepted by `set`. Choices are named by the ones excluded if
/// they are fewer, e.g. `not while anc-mode is inactive`.
pub fn condition(description: &Description, condition: &Condition) -> String {
    match condition {
        Condition::Is { property, values } => {
            let (values, excluded) = values_or_excluded(description, property, values);
            let when = if excluded { "not while" } else { "only while" };
            format!("{when} {property} is {values}")
        },
        condition => format!("only while {}", clause(description, condition)),
    }
}

/// A condition as part of a sentence, e.g. `gestures is on and (a is on or b
/// is on)`.
fn clause(description: &Description, condition: &Condition) -> String {
    let join = |conditions: &[Condition], separator: &str| {
        let clauses: Vec<_> = conditions.iter()
            .map(|condition| match condition {
                Condition::Is { .. } | Condition::Available(_) => clause(description, condition),
                condition => format!("({})", clause(description, condition)),
            })
            .collect();

        clauses.join(separator)
    };

    match condition {
        Condition::Is { property, values } => {
            let (values, excluded) = values_or_excluded(description, property, values);
            format!("{property} is {}{values}", if excluded { "not " } else { "" })
        },
        Condition::Available(part) => format!("the {} can be reached", part.label().to_lowercase()),
        Condition::All(conditions) => join(conditions, " and "),
        Condition::Any(conditions) => join(conditions, " or "),
    }
}

/// List of the given values of a property, or of the choices excluded, if
/// these are fewer. Whether it is the latter is returned as well.
fn values_or_excluded(description: &Description, id: &PropertyId, values: &[Value]) -> (String, bool) {
    let property = description.property(id);

    let list = |values: &[Value]| {
        let mut names: Vec<_> = values.iter()
            .map(|v| property.map(|p| p.format(v)).unwrap_or_else(|| v.to_string()))
            .collect();

        match names.pop() {
            Some(last) if !names.is_empty() => format!("{} or {last}", names.join(", ")),
            Some(last) => last,
            None => "nothing".into(),
        }
    };

    let excluded: Vec<_> = match property.map(|p| &p.kind) {
        Some(ValueKind::Choice(choices)) => choices.iter()
            .map(|c| Value::Choice(c.number))
            .filter(|v| !values.contains(v))
            .collect(),
        _ => Vec::new(),
    };

    if !excluded.is_empty() && excluded.len() < values.len() {
        (list(&excluded), true)
    } else {
        (list(values), false)
    }
}

/// JSON form of an error, with the kind of the error if known.
pub fn error(err: &anyhow::Error) -> Json {
    let kind = err.chain()
        .find_map(|e| e.downcast_ref::<Error>())
        .map(|e| e.kind().name());

    match kind {
        Some(kind) => json!({ "error": format!("{err:#}"), "kind": kind }),
        None => json!({ "error": format!("{err:#}") }),
    }
}


/// Table with the gains of the presets of an EQ in dB, one column per band.
pub fn eq_presets(bands: &[EqBandInfo], presets: &[EqPresetCurve]) -> String {
    let title = "dB";
    let first = presets.iter().map(|curve| curve.preset.as_str().len()).max().unwrap_or(0).max(title.len());
    let width = |band: &EqBandInfo| band.label.chars().count().max(4);

    let mut lines = vec![format!("{title:<first$}")];
    for band in bands {
        lines[0] += &format!("  {:>width$}", band.label, width = width(band));
    }

    for curve in presets {
        let mut line = format!("{:<first$}", curve.preset.as_str());
        for (band, gain) in bands.iter().zip(&curve.gains) {
            line += &format!("  {gain:>+width$.1}", width = width(band));
        }
        lines.push(line);
    }

    lines.join("\n")
}


#[cfg(test)]
mod test {
    use headphones::{ChoiceName, Unit};

    use super::*;

    fn choices() -> Vec<Choice> {
        ["off", "anc"].iter().enumerate()
            .map(|(i, name)| Choice {
                number: i as u32,
                name: ChoiceName::new(*name).unwrap(),
                label: name.to_uppercase(),
                description: None,
                read_only: false,
            })
            .collect()
    }

    #[test]
    fn test_show() {
        let percent = ValueKind::Float { min: Some(0.0), max: None, step: None, unit: Some(Unit::Percent) };
        assert_eq!(show(&percent, &Value::Float(0.20403824746608734)), "0.2%");

        let choice = ValueKind::Choice(choices());
        assert_eq!(show(&choice, &Value::Choice(1)), "anc");
    }

    #[test]
    fn test_battery_line() {
        use std::time::Duration;
        use headphones::{BatteryLevel, ChargingState, Part};

        let level = |part, percent, charging, remaining: Option<u64>| BatteryLevel {
            part,
            percent,
            charging,
            remaining: remaining.map(|m| Duration::from_secs(m * 60)),
        };

        let battery = Battery {
            levels: vec![
                level(Part::Left, None, None, Some(600)),
                level(Part::Right, Some(95), Some(ChargingState::NotCharging), Some(570)),
                level(Part::Case, Some(100), None, None),
            ],
        };

        assert_eq!(
            battery_line(&battery),
            "left unknown, 10h 00min left; right 95%, not-charging, 9h 30min left; case 100%",
        );
    }

    #[test]
    fn test_value() {
        let kind = ValueKind::Choice(choices());
        assert_eq!(value(&kind, &Value::Choice(1)), json!("anc"));
        assert_eq!(value(&kind, &Value::Choice(7)), json!(7));

        let kind = ValueKind::Flags { choices: choices(), min: 1 };
        assert_eq!(value(&kind, &Value::Flags(vec![0, 1])), json!(["off", "anc"]));

        assert_eq!(value(&ValueKind::Switch, &Value::Bool(true)), json!(true));
        assert_eq!(value(&ValueKind::Int { min: None, max: None, unit: None }, &Value::Int(-3)), json!(-3));
    }

    #[test]
    fn test_records() {
        use headphones::FieldId;

        let bud = vec![
            FieldInfo::new(FieldId::from_static("seal"), "Seal", ValueKind::Choice(choices())),
            FieldInfo::new(FieldId::from_static("fit"), "Fit", ValueKind::Float { min: None, max: None, step: None, unit: None }),
        ];
        let fields = vec![FieldInfo::record(FieldId::from_static("left"), "Left bud", bud)];

        let left = Record::new()
            .with(FieldId::from_static("seal"), Value::Choice(1))
            .with(FieldId::from_static("fit"), Value::Float(0.5));
        let results = Record::new().with(FieldId::from_static("left"), Value::Record(left));

        assert_eq!(record(&fields, &results), json!({ "left": { "seal": "anc", "fit": 0.5 } }));
        assert_eq!(record_pairs(&fields, &results), "left.seal=anc left.fit=0.5");

        // Missing fields are shown as such, undeclared ones last.
        let partial = Record::new()
            .with(FieldId::from_static("extra"), Value::Bool(true))
            .with(FieldId::from_static("left"), Value::Record(Record::new().with(FieldId::from_static("fit"), Value::Float(0.5))));
        assert_eq!(record_pairs(&fields, &partial), "left.seal=none left.fit=0.5 extra=on");
        assert_eq!(record_pairs(&fields, &Record::new()), "left=none");

        let lines = record_lines(&fields, &results);
        let [Line::Record(label, lines)] = lines.as_slice() else {
            panic!("expected a section");
        };
        assert_eq!(label, "Left bud");
        assert!(matches!(&lines[0], Line::Value(label, value) if label == "Seal" && value == "ANC"));
    }

    #[test]
    fn test_condition() {
        use headphones::{Access, Description, Info, Model};

        let mode = PropertyInfo::new(
            PropertyId::from_static("anc-mode"),
            Info::new("Noise control"),
            ValueKind::Choice(choices()),
            Access::SETTING,
        );
        let description = Description {
            vendor: "test".into(),
            model: Model::Known("test".into()),
            form_factor: None,
            properties: vec![mode],
            actions: Vec::new(),
            monitors: Vec::new(),
            details: Vec::new(),
            groups: Vec::new(),
        };

        let when = |values| Condition::Is { property: PropertyId::from_static("anc-mode"), values };
        assert_eq!(condition(&description, &when(vec![Value::Choice(1)])), "only while anc-mode is anc");
        assert_eq!(
            condition(&description, &when(vec![Value::Choice(0), Value::Choice(1)])),
            "only while anc-mode is off or anc",
        );

        let on = |id| Condition::is(PropertyId::from_static(id), Value::Bool(true));
        let nested = Condition::All(vec![when(vec![Value::Choice(1)]), Condition::Any(vec![on("left"), on("right")])]);
        assert_eq!(condition(&description, &nested), "only while anc-mode is anc and (left is on or right is on)");

        assert_eq!(
            condition(&description, &Condition::both_buds()),
            "only while the left bud can be reached and the right bud can be reached",
        );

        // Named by what is excluded if that is shorter.
        let mut three = choices();
        three.push(Choice { number: 2, name: ChoiceName::new("inactive").unwrap(), label: "Inactive".into(), description: None, read_only: true });
        let description = Description {
            properties: vec![PropertyInfo { kind: ValueKind::Choice(three), ..description.properties[0].clone() }],
            ..description
        };
        assert_eq!(
            condition(&description, &when(vec![Value::Choice(0), Value::Choice(1)])),
            "not while anc-mode is inactive",
        );

        // Read-only choices are not offered.
        let mut with_inactive = choices();
        with_inactive[0].read_only = true;
        assert_eq!(offered(&ValueKind::Choice(with_inactive)), "anc");
    }

    #[test]
    fn test_offered() {
        assert_eq!(offered(&ValueKind::Choice(choices())), "off, anc");
        assert_eq!(offered(&ValueKind::Int { min: Some(0), max: Some(5), unit: None }), "0..5");

        let kind = ValueKind::Float { min: Some(-6.0), max: Some(6.0), step: Some(0.5), unit: Some(Unit::Decibel) };
        assert_eq!(offered(&kind), "-6..6 dB in steps of 0.5");
    }

    #[test]
    fn test_eq_presets() {
        let bands = [150.0, 1000.0].map(EqBandInfo::with_frequency);
        let presets = [("bass", [4.5, 0.0]), ("loudness", [3.5, -1.5])]
            .map(|(name, gains)| EqPresetCurve { preset: ChoiceName::from_static(name), gains: gains.to_vec() });

        assert_eq!(eq_presets(&bands, &presets), concat!(
            "dB        150 Hz  1 kHz\n",
            "bass        +4.5   +0.0\n",
            "loudness    +3.5   -1.5",
        ));
    }

    #[test]
    fn test_error() {
        let err = anyhow::Error::from(Error::Unsupported).context("reading anc-mode");
        assert_eq!(error(&err), json!({ "error": "reading anc-mode: not supported by the device", "kind": "unsupported" }));
    }
}
