//! Generic value model: types of values, the values offered, and how values
//! are parsed and shown.

use std::fmt;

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
}

impl Unit {
    /// Symbol shown after a number, e.g. `%`.
    pub fn symbol(&self) -> &'static str {
        match self {
            Self::Percent => "%",
            Self::Decibel => " dB",
            Self::Seconds => " s",
            Self::Minutes => " min",
        }
    }
}


/// Type of values, and the values offered.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum ValueKind {
    /// On or off.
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
    Flags { choices: Vec<Choice>, min: usize },

    /// Text of the given length in bytes, as UTF-8.
    Text { min_bytes: usize, max_bytes: usize },
}

impl ValueKind {
    /// Parse a value of this type:
    ///
    /// - `on`/`off` (or `true`/`false`) for switches,
    /// - a number for numbers,
    /// - the name or number of a choice,
    /// - names or numbers of choices separated by commas for flags, or
    ///   `none`,
    /// - the text itself for text.
    ///
    /// Does not check whether the value is offered.
    pub fn parse(&self, s: &str) -> Result<Value, Error> {
        let choice = |choices: &[Choice], s: &str| match choices.iter().find(|c| c.name == s) {
            Some(choice) => Ok(choice.number),
            None => s.parse().map_err(|_| Error::InvalidValue),
        };

        let value = match self {
            Self::Bool => match s {
                "on" | "true" => Value::Bool(true),
                "off" | "false" => Value::Bool(false),
                _ => return Err(Error::InvalidValue),
            },
            Self::Int { .. } => Value::Int(s.parse().map_err(|_| Error::InvalidValue)?),
            Self::Float { .. } => Value::Float(s.parse().map_err(|_| Error::InvalidValue)?),
            Self::Choice(choices) => Value::Choice(choice(choices, s)?),
            Self::Flags { choices, .. } => match s {
                "none" | "" => Value::Flags(Vec::new()),
                s => Value::Flags(s.split(',').map(|s| choice(choices, s.trim())).collect::<Result<_, _>>()?),
            },
            Self::Text { .. } => Value::Text(s.into()),
        };

        Ok(value)
    }

    /// Show a value in the form accepted by [`ValueKind::parse`].
    pub fn format(&self, value: &Value) -> String {
        let choice = |choices: &[Choice], number: u32| match choices.iter().find(|c| c.number == number) {
            Some(choice) => choice.name.to_string(),
            None => format!("unknown ({number})"),
        };

        match (self, value) {
            (Self::Choice(choices), Value::Choice(number)) => choice(choices, *number),
            (Self::Flags { .. }, Value::Flags(numbers)) if numbers.is_empty() => "none".into(),
            (Self::Flags { choices, .. }, Value::Flags(numbers)) => {
                numbers.iter().map(|n| choice(choices, *n)).collect::<Vec<_>>().join(",")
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
            (Self::Choice(choices), Value::Choice(number)) => choice(choices, *number),
            (Self::Flags { .. }, Value::Flags(numbers)) if numbers.is_empty() => "None".into(),
            (Self::Flags { choices, .. }, Value::Flags(numbers)) => {
                numbers.iter().map(|n| choice(choices, *n)).collect::<Vec<_>>().join(", ")
            },
            (Self::Int { unit: u, .. }, Value::Int(v)) => format!("{v}{}", unit(u)),
            (Self::Float { step, unit: u, .. }, Value::Float(v)) => format!("{}{}", round(*v, *step), unit(u)),
            (_, value) => value.to_string(),
        }
    }

    /// Whether the value has this type and is offered.
    pub fn contains(&self, value: &Value) -> bool {
        let offered = |choices: &[Choice], number: &u32| choices.iter().any(|c| c.number == *number);

        match (self, value) {
            (Self::Bool, Value::Bool(_)) => true,
            (Self::Int { min, max, .. }, Value::Int(v)) => {
                min.is_none_or(|min| *v >= min) && max.is_none_or(|max| *v <= max)
            },
            (Self::Float { min, max, step, .. }, Value::Float(v)) => {
                let on_step = match step {
                    Some(step) => {
                        let steps = (v - min.unwrap_or(0.0)) / step;
                        (steps - steps.round()).abs() < 1e-6
                    },
                    None => true,
                };

                v.is_finite() && min.is_none_or(|min| *v >= min) && max.is_none_or(|max| *v <= max) && on_step
            },
            (Self::Choice(choices), Value::Choice(number)) => offered(choices, number),
            (Self::Flags { choices, min }, Value::Flags(numbers)) => {
                let unique = numbers.iter().enumerate().all(|(i, n)| !numbers[..i].contains(n));
                numbers.len() >= *min && unique && numbers.iter().all(|n| offered(choices, n))
            },
            (Self::Text { min_bytes, max_bytes }, Value::Text(text)) => {
                (min_bytes..=max_bytes).contains(&&text.len())
            },
            _ => false,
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

    /// The value as number, for backends: 0 or 1 for switches, the number for
    /// whole numbers, the number of a choice, and a bit mask of the numbers
    /// of flags (bit `n` for number `n`). `None` if the value has a different
    /// type or has no number form.
    pub fn to_number(&self, value: &Value) -> Option<i64> {
        match (self, value) {
            (Self::Bool, Value::Bool(on)) => Some((*on).into()),
            (Self::Int { .. }, Value::Int(v)) => Some(*v),
            (Self::Choice(_), Value::Choice(number)) => Some((*number).into()),
            (Self::Flags { .. }, Value::Flags(numbers)) => numbers.iter().try_fold(0i64, |mask, n| {
                (*n < 63).then(|| mask | (1 << n))
            }),
            _ => None,
        }
    }

    /// Value of this type from its number form, for backends. Inverse of
    /// [`ValueKind::to_number`].
    pub fn from_number(&self, value: i64) -> Result<Value, Error> {
        match self {
            Self::Bool => match value {
                0 => Ok(Value::Bool(false)),
                1 => Ok(Value::Bool(true)),
                _ => Err(Error::InvalidValue),
            },
            Self::Int { .. } => Ok(Value::Int(value)),
            Self::Choice(_) => u32::try_from(value)
                .map(Value::Choice)
                .map_err(|_| Error::InvalidValue),
            Self::Flags { choices, .. } if value >= 0 => {
                // Keep the order of the choices, then add unknown flags.
                let set = |n: u32| n < 63 && value & (1 << n) != 0;

                let known: Vec<u32> = choices.iter().map(|c| c.number).filter(|n| set(*n)).collect();
                let unknown = (0..63).filter(|n| set(*n) && !known.contains(n));
                let numbers = known.iter().copied().chain(unknown).collect();

                Ok(Value::Flags(numbers))
            },
            _ => Err(Error::InvalidValue),
        }
    }
}


/// A number with as many decimals as the step has, or two, without trailing
/// zeros.
fn round(value: f64, step: Option<f64>) -> String {
    let decimals = match step {
        Some(step) => {
            let step = format!("{step}");
            step.split_once('.').map_or(0, |(_, decimals)| decimals.len())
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

    Text(String),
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
            Self::Text(text) => write!(f, "{text}"),
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    fn choice(number: u32, name: &'static str) -> Choice {
        Choice { number, name: ChoiceName::from_static(name), label: name.to_uppercase(), description: None }
    }

    #[test]
    fn test_parse() {
        let switch = ValueKind::Bool;
        assert_eq!(switch.parse("on").unwrap(), Value::Bool(true));
        assert_eq!(switch.parse("false").unwrap(), Value::Bool(false));
        assert!(switch.parse("1").is_err());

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

        let text = ValueKind::Text { min_bytes: 1, max_bytes: 30 };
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

        let text = ValueKind::Text { min_bytes: 1, max_bytes: 4 };
        assert!(text.contains(&Value::Text("abcd".into())));
        assert!(!text.contains(&Value::Text("".into())));
        assert!(!text.contains(&Value::Text("äbcd".into())));
    }

    #[test]
    fn test_numbers() {
        assert_eq!(ValueKind::Bool.to_number(&Value::Bool(true)), Some(1));
        assert_eq!(ValueKind::Bool.to_number(&Value::Int(1)), None);
        assert_eq!(ValueKind::Bool.from_number(0).unwrap(), Value::Bool(false));
        assert!(ValueKind::Bool.from_number(2).is_err());

        let mode = ValueKind::Choice(vec![]);
        assert_eq!(mode.from_number(3).unwrap(), Value::Choice(3));
        assert!(mode.from_number(-1).is_err());

        let flags = ValueKind::Flags { choices: vec![choice(3, "c"), choice(1, "a")], min: 0 };
        assert_eq!(flags.to_number(&Value::Flags(vec![1, 3])), Some(0b1010));
        assert_eq!(flags.from_number(0b1010).unwrap(), Value::Flags(vec![3, 1]));
        assert_eq!(flags.from_number(0b10010).unwrap(), Value::Flags(vec![1, 4]));

        let text = ValueKind::Text { min_bytes: 0, max_bytes: 4 };
        assert_eq!(text.to_number(&Value::Text("a".into())), None);
        assert!(text.from_number(1).is_err());
    }
}
