//! Generic value model: types of values, the values offered, and how values
//! are parsed and shown.

use std::fmt;

use crate::action::{FieldInfo, Record};
use crate::eq::{EqBandInfo, EqPresetCurve};
use crate::{ChoiceName, Error};


/// Unit of a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Unit {
    Percent,
    Decibel,
    Seconds,
    Minutes,

    /// Sound dose, i.e. sound pressure squared over time, as used for
    /// limits of sound exposure.
    PascalSquaredHours,
}

impl Unit {
    /// Symbol shown after a number, e.g. `%`.
    pub fn symbol(&self) -> &'static str {
        match self {
            Self::Percent => "%",
            Self::Decibel => " dB",
            Self::Seconds => " s",
            Self::Minutes => " min",
            Self::PascalSquaredHours => " Pa²h",
        }
    }
}


/// Type of values, and the values offered.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum ValueKind {
    /// On or off, e.g. settings.
    Switch,

    /// Yes or no, e.g. whether a bud is in its case.
    Bool,

    /// Whole numbers in the given range. Bounds are optional, e.g. for
    /// counters.
    Int { min: Option<i64>, max: Option<i64>, unit: Option<Unit> },

    /// Numbers in the given range, in steps from the minimum (or zero) if
    /// given. Bounds are optional, e.g. for measurements.
    Float { min: Option<f64>, max: Option<f64>, step: Option<f64>, unit: Option<Unit> },

    /// One of the given choices.
    Choice(Vec<Choice>),

    /// Any combination of the given choices, with at least `min` of them,
    /// e.g. the modes a gesture switches between.
    Flags { choices: Vec<Choice>, min: u32 },

    /// Gains of the bands of an EQ in dB, one for each band, in the given
    /// range, and in steps from the lowest one if the vendor uses any.
    Gains {
        bands: Vec<EqBandInfo>,
        min: f32,
        max: f32,
        step: Option<f32>,

        /// Curves of the presets, as far as these are known.
        #[cfg_attr(feature = "serde", serde(default))]
        presets: Vec<EqPresetCurve>,
    },

    /// Text of the given length in bytes, as UTF-8. The maximum is optional,
    /// e.g. for text reported by the device.
    Text { min_bytes: u32, max_bytes: Option<u32> },

    /// Record with the given fields, e.g. the results of a test for one bud
    /// of earbuds. Fields without value are not available.
    Record(Vec<FieldInfo>),
}

impl ValueKind {
    /// Parse a value of this type:
    ///
    /// - `on`/`off` for switches and `yes`/`no` for booleans, or
    ///   `true`/`false` for both,
    /// - a number for numbers,
    /// - the name or number of a choice,
    /// - names or numbers of choices separated by commas for flags, or
    ///   `none`,
    /// - numbers separated by commas for gains,
    /// - the text itself for text.
    ///
    /// Records cannot be parsed. Does not check whether the value is
    /// offered.
    pub fn parse(&self, s: &str) -> Result<Value, Error> {
        let choice = |choices: &[Choice], s: &str| match choices.iter().find(|c| c.name == s) {
            Some(choice) => Ok(choice.number),
            None => s.parse().map_err(|_| Error::InvalidValue),
        };

        let value = match self {
            Self::Switch => match s {
                "on" | "true" => Value::Bool(true),
                "off" | "false" => Value::Bool(false),
                _ => return Err(Error::InvalidValue),
            },
            Self::Bool => match s {
                "yes" | "true" => Value::Bool(true),
                "no" | "false" => Value::Bool(false),
                _ => return Err(Error::InvalidValue),
            },
            Self::Int { .. } => Value::Int(s.parse().map_err(|_| Error::InvalidValue)?),
            Self::Float { .. } => Value::Float(s.parse().map_err(|_| Error::InvalidValue)?),
            Self::Choice(choices) => Value::Choice(choice(choices, s)?),
            Self::Flags { choices, .. } => match s {
                "none" | "" => Value::Flags(Vec::new()),
                s => Value::Flags(s.split(',').map(|s| choice(choices, s.trim())).collect::<Result<_, _>>()?),
            },
            Self::Gains { .. } => {
                let gains = s.split(',').map(|s| s.trim().parse()).collect::<Result<_, _>>();
                Value::Gains(gains.map_err(|_| Error::InvalidValue)?)
            },
            Self::Text { .. } => Value::Text(s.into()),
            Self::Record(_) => return Err(Error::InvalidValue),
        };

        Ok(value)
    }

    /// Show a value in the form accepted by [`ValueKind::parse`]. Records
    /// are shown as `{<field>=<value> ...}`.
    pub fn format(&self, value: &Value) -> String {
        let choice = |choices: &[Choice], number: u32| match choices.iter().find(|c| c.number == number) {
            Some(choice) => choice.name.to_string(),
            None => format!("unknown ({number})"),
        };

        match (self, value) {
            (Self::Switch, Value::Bool(on)) => if *on { "on" } else { "off" }.into(),
            (Self::Bool, Value::Bool(on)) => if *on { "yes" } else { "no" }.into(),
            (Self::Choice(choices), Value::Choice(number)) => choice(choices, *number),
            (Self::Flags { .. }, Value::Flags(numbers)) if numbers.is_empty() => "none".into(),
            (Self::Flags { choices, .. }, Value::Flags(numbers)) => {
                numbers.iter().map(|n| choice(choices, *n)).collect::<Vec<_>>().join(",")
            },
            (Self::Record(fields), Value::Record(record)) => {
                let values: Vec<_> = record.iter()
                    .map(|(id, value)| match fields.iter().find(|f| f.id == *id) {
                        Some(field) => format!("{id}={}", field.kind.format(value)),
                        None => format!("{id}={value}"),
                    })
                    .collect();

                format!("{{{}}}", values.join(" "))
            },
            (_, value) => value.to_string(),
        }
    }

    /// Human-readable form of a value, e.g. the label of a choice or a number
    /// with its unit.
    pub fn label(&self, value: &Value) -> String {
        let choice = |choices: &[Choice], number: u32| match choices.iter().find(|c| c.number == number) {
            Some(choice) => choice.label.clone(),
            None => format!("Unknown ({number})"),
        };

        let unit = |unit: &Option<Unit>| unit.map(|u| u.symbol()).unwrap_or_default();

        match (self, value) {
            (Self::Switch, Value::Bool(on)) => if *on { "On" } else { "Off" }.into(),
            (Self::Bool, Value::Bool(on)) => if *on { "Yes" } else { "No" }.into(),
            (Self::Choice(choices), Value::Choice(number)) => choice(choices, *number),
            (Self::Flags { .. }, Value::Flags(numbers)) if numbers.is_empty() => "None".into(),
            (Self::Flags { choices, .. }, Value::Flags(numbers)) => {
                numbers.iter().map(|n| choice(choices, *n)).collect::<Vec<_>>().join(", ")
            },
            (Self::Int { unit: u, .. }, Value::Int(v)) => format!("{v}{}", unit(u)),
            (Self::Float { step, unit: u, .. }, Value::Float(v)) => format!("{}{}", round(*v, *step), unit(u)),
            (Self::Gains { .. }, Value::Gains(gains)) => {
                let gains: Vec<_> = gains.iter().map(|gain| round((*gain).into(), None)).collect();
                format!("{}{}", gains.join(", "), Unit::Decibel.symbol())
            },
            (Self::Record(fields), Value::Record(record)) => {
                let values: Vec<_> = record.iter()
                    .map(|(id, value)| match fields.iter().find(|f| f.id == *id) {
                        Some(field) => format!("{}: {}", field.info.label, field.kind.label(value)),
                        None => format!("{id}: {value}"),
                    })
                    .collect();

                values.join(", ")
            },
            (_, value) => value.to_string(),
        }
    }

    /// Whether the value has this type and is offered, including read-only
    /// choices, which the device may report. See [`Self::accepts`] for
    /// values that can be set.
    pub fn contains(&self, value: &Value) -> bool {
        let offered = |choices: &[Choice], number: &u32| choices.iter().any(|c| c.number == *number);

        match (self, value) {
            (Self::Switch | Self::Bool, Value::Bool(_)) => true,
            (Self::Int { min, max, .. }, Value::Int(v)) => {
                min.is_none_or(|min| *v >= min) && max.is_none_or(|max| *v <= max)
            },
            (Self::Float { min, max, step, .. }, Value::Float(v)) => {
                let on_step = step.is_none_or(|step| on_step(*v, min.unwrap_or(0.0), step));
                v.is_finite() && min.is_none_or(|min| *v >= min) && max.is_none_or(|max| *v <= max) && on_step
            },
            (Self::Choice(choices), Value::Choice(number)) => offered(choices, number),
            (Self::Flags { choices, min }, Value::Flags(numbers)) => {
                let unique = numbers.iter().enumerate().all(|(i, n)| !numbers[..i].contains(n));
                numbers.len() >= *min as usize && unique && numbers.iter().all(|n| offered(choices, n))
            },
            (Self::Gains { bands, min, max, step, .. }, Value::Gains(gains)) => {
                let offered = |gain: &f32| {
                    (*min..=*max).contains(gain)
                        && step.is_none_or(|step| on_step((*gain).into(), (*min).into(), step.into()))
                };

                gains.len() == bands.len() && gains.iter().all(offered)
            },
            (Self::Text { min_bytes, max_bytes }, Value::Text(text)) => {
                text.len() >= *min_bytes as usize && max_bytes.is_none_or(|max| text.len() <= max as usize)
            },
            (Self::Record(fields), Value::Record(record)) => {
                let values = &record.values;
                let unique = values.iter().enumerate().all(|(i, v)| !values[..i].iter().any(|other| other.id == v.id));

                unique && record.iter().all(|(id, value)| {
                    fields.iter().any(|f| f.id == *id && f.kind.contains(value))
                })
            },
            _ => false,
        }
    }

    /// Whether the value can be set: it has this type, is offered, and none
    /// of its choices is read-only, see [`Choice::read_only`].
    pub fn accepts(&self, value: &Value) -> bool {
        let writable = |n: &u32| self.choice(*n).is_none_or(|c| !c.read_only);

        self.contains(value) && match value {
            Value::Choice(number) => writable(number),
            Value::Flags(numbers) => numbers.iter().all(writable),
            _ => true,
        }
    }

    /// The choice with the given number.
    pub fn choice(&self, number: u32) -> Option<&Choice> {
        match self {
            Self::Choice(choices) | Self::Flags { choices, .. } => choices.iter().find(|c| c.number == number),
            _ => None,
        }
    }

    /// The choice with the given name.
    pub fn choice_named(&self, name: &str) -> Option<&Choice> {
        match self {
            Self::Choice(choices) | Self::Flags { choices, .. } => choices.iter().find(|c| c.name == name),
            _ => None,
        }
    }
}


/// Whether the value is a whole number of steps away from the base. Allows
/// for rounding errors, e.g. of gains given as `f32`.
fn on_step(value: f64, base: f64, step: f64) -> bool {
    let steps = (value - base) / step;
    (steps - steps.round()).abs() < 1e-4
}


/// A number with as many decimals as the step has, or otherwise with two
/// decimals, or two significant digits if smaller than one, without trailing
/// zeros.
fn round(value: f64, step: Option<f64>) -> String {
    let decimals = match step {
        Some(step) => {
            let step = format!("{step}");
            step.split_once('.').map_or(0, |(_, decimals)| decimals.len())
        },
        None if value != 0.0 && value.abs() < 1.0 => {
            let leading = (-value.abs().log10()).ceil() as usize;
            (leading + 1).clamp(2, 12)
        },
        None => 2,
    };

    let value = format!("{value:.decimals$}");

    if value.contains('.') {
        value.trim_end_matches('0').trim_end_matches('.').into()
    } else {
        value
    }
}


/// Option of a value with choices.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Choice {
    /// Number of this choice, unique for the property, as used in
    /// [`Value::Choice`]. Usually the value sent to the device.
    pub number: u32,

    /// Stable name, unique for the property, e.g. `transparency`.
    pub name: ChoiceName,

    /// Short human-readable name, e.g. `Transparency`.
    pub label: String,

    /// Human-readable description, e.g. for tooltips.
    pub description: Option<String>,

    /// Whether this is only reported by the device and cannot be set, e.g.
    /// a state the device is in while it is not worn.
    #[cfg_attr(feature = "serde", serde(default))]
    pub read_only: bool,
}


/// Value of a property, parameter, or field.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),

    /// Number of a choice, see [`Choice::number`]. Devices may report values
    /// that are not offered.
    Choice(u32),

    /// Numbers of the choices that are set.
    Flags(Vec<u32>),

    /// Gains of the bands of an EQ in dB, from low to high frequencies.
    Gains(Vec<f32>),

    Text(String),

    /// Values of the fields of a record, see [`ValueKind::Record`].
    Record(Record),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(on) => write!(f, "{}", if *on { "on" } else { "off" }),
            Self::Int(v) => write!(f, "{v}"),
            Self::Float(v) => write!(f, "{v}"),
            Self::Choice(number) => write!(f, "{number}"),
            Self::Flags(numbers) => {
                let numbers: Vec<_> = numbers.iter().map(|n| n.to_string()).collect();
                write!(f, "{}", numbers.join(","))
            },
            Self::Gains(gains) => {
                let gains: Vec<_> = gains.iter().map(|gain| round((*gain).into(), None)).collect();
                write!(f, "{}", gains.join(","))
            },
            Self::Text(text) => write!(f, "{text}"),
            Self::Record(record) => {
                let values: Vec<_> = record.iter().map(|(id, value)| format!("{id}={value}")).collect();
                write!(f, "{{{}}}", values.join(" "))
            },
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    fn choice(number: u32, name: &'static str) -> Choice {
        Choice { number, name: ChoiceName::from_static(name), label: name.to_uppercase(), description: None, read_only: false }
    }

    #[test]
    fn test_read_only() {
        let inactive = Choice { read_only: true, ..choice(0, "inactive") };
        let mode = ValueKind::Choice(vec![inactive, choice(1, "anc")]);

        // Reported by the device, but cannot be set.
        assert!(mode.contains(&Value::Choice(0)));
        assert!(!mode.accepts(&Value::Choice(0)));
        assert!(mode.accepts(&Value::Choice(1)));
        assert!(!mode.accepts(&Value::Choice(2)));
    }

    #[test]
    fn test_record() {
        use crate::FieldId;

        let score = ValueKind::Float { min: Some(0.0), max: None, step: None, unit: None };
        let bud = ValueKind::Record(vec![
            FieldInfo::new(FieldId::from_static("seal"), "Seal", ValueKind::Choice(vec![choice(0, "good")])),
            FieldInfo::new(FieldId::from_static("fit"), "Fit score", score),
        ]);

        let value = Value::Record(Record::new()
            .with(FieldId::from_static("seal"), Value::Choice(0))
            .with(FieldId::from_static("fit"), Value::Float(0.5)));

        assert!(bud.contains(&value));
        assert_eq!(bud.format(&value), "{seal=good fit=0.5}");
        assert_eq!(bud.label(&value), "Seal: GOOD, Fit score: 0.5");
        assert_eq!(value.to_string(), "{seal=0 fit=0.5}");

        // Fields may be missing, but must be known and offered.
        assert!(bud.contains(&Value::Record(Record::new())));
        assert!(!bud.contains(&Value::Record(Record::new().with(FieldId::from_static("noise"), Value::Float(1.0)))));
        assert!(!bud.contains(&Value::Record(Record::new().with(FieldId::from_static("seal"), Value::Choice(3)))));

        assert!(bud.parse("{}").is_err());
    }

    #[test]
    fn test_gains() {
        let bands = vec![EqBandInfo::with_frequency(100.0), EqBandInfo::with_frequency(1000.0)];
        let gains = |step| ValueKind::Gains { bands: bands.clone(), min: -6.0, max: 6.0, step, presets: vec![] };

        let eq = gains(Some(0.5));
        assert!(eq.contains(&Value::Gains(vec![-6.0, 2.5])));
        assert!(!eq.contains(&Value::Gains(vec![0.0, 2.4])));
        assert!(!eq.contains(&Value::Gains(vec![0.0, 6.5])));
        assert!(!eq.contains(&Value::Gains(vec![0.0])));
        assert!(!eq.contains(&Value::Gains(vec![0.0, 0.0, 0.0])));

        assert!(gains(None).contains(&Value::Gains(vec![0.0, 2.4])));
        assert!(!gains(None).contains(&Value::Gains(vec![0.0, f32::NAN])));

        // Steps not exactly representable as `f32`.
        assert!(gains(Some(0.1)).contains(&Value::Gains(vec![0.0, 0.3])));
        assert!(!gains(Some(0.1)).contains(&Value::Gains(vec![0.0, 0.35])));

        let value = Value::Gains(vec![-2.0, 0.5]);
        assert_eq!(eq.parse("-2, 0.5").unwrap(), value);
        assert_eq!(eq.format(&value), "-2,0.5");
        assert_eq!(eq.label(&value), "-2, 0.5 dB");
        assert!(eq.parse("1,bass").is_err());
    }

    #[test]
    fn test_parse() {
        let switch = ValueKind::Switch;
        assert_eq!(switch.parse("on").unwrap(), Value::Bool(true));
        assert_eq!(switch.parse("false").unwrap(), Value::Bool(false));
        assert!(switch.parse("1").is_err());
        assert!(switch.parse("yes").is_err());

        let boolean = ValueKind::Bool;
        assert_eq!(boolean.parse("yes").unwrap(), Value::Bool(true));
        assert_eq!(boolean.parse("true").unwrap(), Value::Bool(true));
        assert!(boolean.parse("off").is_err());
        assert_eq!(boolean.format(&Value::Bool(false)), "no");
        assert_eq!(boolean.label(&Value::Bool(true)), "Yes");
        assert_eq!(ValueKind::Switch.format(&Value::Bool(true)), "on");

        let level = ValueKind::Int { min: Some(1), max: Some(5), unit: None };
        assert_eq!(level.parse("7").unwrap(), Value::Int(7));
        assert!(level.parse("high").is_err());

        let gain = ValueKind::Float { min: Some(-6.0), max: Some(6.0), step: Some(0.5), unit: Some(Unit::Decibel) };
        assert_eq!(gain.parse("-2.5").unwrap(), Value::Float(-2.5));
        assert_eq!(gain.label(&Value::Float(-2.5)), "-2.5 dB");
        assert_eq!(gain.label(&Value::Float(2.0)), "2 dB");

        let share = ValueKind::Float { min: Some(0.0), max: None, step: None, unit: Some(Unit::Percent) };
        assert_eq!(share.label(&Value::Float(0.180545_f32.into())), "0.18%");
        assert_eq!(share.label(&Value::Float(12.0)), "12%");

        // Small numbers keep two significant digits.
        let dose = ValueKind::Float { min: Some(0.0), max: None, step: None, unit: Some(Unit::PascalSquaredHours) };
        assert_eq!(dose.label(&Value::Float(0.0123)), "0.012 Pa²h");
        assert_eq!(dose.label(&Value::Float(0.000_123_4)), "0.00012 Pa²h");
        assert_eq!(dose.label(&Value::Float(0.0)), "0 Pa²h");

        let mode = ValueKind::Choice(vec![choice(0, "off"), choice(2, "anc")]);
        assert_eq!(mode.parse("anc").unwrap(), Value::Choice(2));
        assert_eq!(mode.parse("5").unwrap(), Value::Choice(5));
        assert!(mode.parse("transparency").is_err());

        assert_eq!(mode.format(&Value::Choice(2)), "anc");
        assert_eq!(mode.format(&Value::Choice(5)), "unknown (5)");
        assert_eq!(mode.label(&Value::Choice(2)), "ANC");
        assert_eq!(switch.format(&Value::Bool(true)), "on");

        let flags = ValueKind::Flags { choices: vec![choice(1, "off"), choice(2, "anc")], min: 0 };
        assert_eq!(flags.parse("anc, off").unwrap(), Value::Flags(vec![2, 1]));
        assert_eq!(flags.parse("none").unwrap(), Value::Flags(vec![]));
        assert_eq!(flags.format(&Value::Flags(vec![1, 2])), "off,anc");
        assert_eq!(flags.format(&Value::Flags(vec![])), "none");
        assert_eq!(flags.label(&Value::Flags(vec![1, 2])), "OFF, ANC");

        let text = ValueKind::Text { min_bytes: 1, max_bytes: Some(30) };
        assert_eq!(text.parse("My buds").unwrap(), Value::Text("My buds".into()));
        assert_eq!(text.format(&Value::Text("My buds".into())), "My buds");
    }

    #[test]
    fn test_contains() {
        let level = ValueKind::Int { min: Some(1), max: Some(5), unit: None };
        assert!(level.contains(&Value::Int(5)));
        assert!(!level.contains(&Value::Int(0)));
        assert!(!level.contains(&Value::Bool(true)));

        let gain = ValueKind::Float { min: Some(-6.0), max: Some(6.0), step: Some(0.5), unit: None };
        assert!(gain.contains(&Value::Float(2.5)));
        assert!(!gain.contains(&Value::Float(2.4)));
        assert!(!gain.contains(&Value::Float(6.5)));

        let count = ValueKind::Int { min: Some(0), max: None, unit: None };
        assert!(count.contains(&Value::Int(i64::MAX)));
        assert!(!count.contains(&Value::Int(-1)));

        let score = ValueKind::Float { min: None, max: None, step: None, unit: None };
        assert!(score.contains(&Value::Float(-1e9)));
        assert!(!score.contains(&Value::Float(f64::NAN)));

        let mode = ValueKind::Choice(vec![choice(0, "off"), choice(2, "anc")]);
        assert!(mode.contains(&Value::Choice(2)));
        assert_eq!(mode.choice_named("anc").map(|c| c.number), Some(2));
        assert!(!mode.contains(&Value::Choice(1)));

        let flags = ValueKind::Flags { choices: vec![choice(1, "a"), choice(2, "b"), choice(3, "c")], min: 2 };
        assert!(flags.contains(&Value::Flags(vec![1, 3])));
        assert!(!flags.contains(&Value::Flags(vec![1])));
        assert!(!flags.contains(&Value::Flags(vec![1, 1])));
        assert!(!flags.contains(&Value::Flags(vec![1, 4])));

        let text = ValueKind::Text { min_bytes: 1, max_bytes: Some(4) };
        assert!(text.contains(&Value::Text("abcd".into())));
        assert!(!text.contains(&Value::Text("".into())));
        assert!(!text.contains(&Value::Text("äbcd".into())));

        let text = ValueKind::Text { min_bytes: 0, max_bytes: None };
        assert!(text.contains(&Value::Text("".into())));
        assert!(text.contains(&Value::Text("x".repeat(1000))));
    }
}
