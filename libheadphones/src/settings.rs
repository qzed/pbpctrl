//! Generic setting model: which settings a device has, which values they
//! offer, and how values are parsed and shown.

use std::fmt;

use crate::Error;


/// Description of a setting of a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingInfo {
    /// Stable ID, in kebab case, e.g. `anc-mode`. Settings of different
    /// vendors with the same ID have the same meaning, but may offer
    /// different values.
    pub id: String,

    /// Short human-readable name, e.g. `Noise control`.
    pub label: String,

    /// Human-readable description, e.g. for tooltips.
    pub description: Option<String>,

    /// Type of the values and the values offered.
    pub kind: ValueKind,

    /// Whether the device closes the connection after changing this setting,
    /// e.g. because it restarts. Connecting again may fail for a while.
    pub disconnects: bool,

    /// Whether this setting is only relevant for diagnostics or setup, and
    /// should not be shown by default.
    pub advanced: bool,
}

impl SettingInfo {
    /// Parse a value of this setting: `on`/`off` (or `true`/`false`) for
    /// switches, a number for ranges, and the name or ID of a choice. Does
    /// not check whether the value is offered.
    pub fn parse(&self, s: &str) -> Result<Value, Error> {
        let value = match &self.kind {
            ValueKind::Bool => match s {
                "on" | "true" => Value::Bool(true),
                "off" | "false" => Value::Bool(false),
                _ => return Err(Error::InvalidValue),
            },
            ValueKind::Int { .. } => Value::Int(s.parse().map_err(|_| Error::InvalidValue)?),
            ValueKind::Choice(choices) => match choices.iter().find(|c| c.name == s) {
                Some(choice) => Value::Choice(choice.id),
                None => Value::Choice(s.parse().map_err(|_| Error::InvalidValue)?),
            },
        };

        Ok(value)
    }

    /// Show a value of this setting, in the form accepted by
    /// [`SettingInfo::parse`].
    pub fn format(&self, value: &Value) -> String {
        match (&self.kind, value) {
            (ValueKind::Choice(choices), Value::Choice(id)) => match choices.iter().find(|c| c.id == *id) {
                Some(choice) => choice.name.clone(),
                None => format!("unknown ({id})"),
            },
            (_, value) => value.to_string(),
        }
    }

    /// Human-readable form of a value of this setting, e.g. the label of a
    /// choice.
    pub fn label(&self, value: &Value) -> String {
        match (&self.kind, value) {
            (ValueKind::Choice(choices), Value::Choice(id)) => match choices.iter().find(|c| c.id == *id) {
                Some(choice) => choice.label.clone(),
                None => format!("Unknown ({id})"),
            },
            (_, value) => value.to_string(),
        }
    }
}


/// Type of the values of a setting, and the values offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueKind {
    /// On or off.
    Bool,

    /// Whole numbers in the given range.
    Int { min: i64, max: i64 },

    /// One of the given choices.
    Choice(Vec<Choice>),
}

impl ValueKind {
    /// Whether the value has this type and is offered.
    pub fn contains(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::Bool, Value::Bool(_)) => true,
            (Self::Int { min, max }, Value::Int(v)) => (min..=max).contains(&v),
            (Self::Choice(choices), Value::Choice(id)) => choices.iter().any(|c| c.id == *id),
            _ => false,
        }
    }

    /// The choice with the given ID.
    pub fn choice(&self, id: u32) -> Option<&Choice> {
        match self {
            Self::Choice(choices) => choices.iter().find(|c| c.id == id),
            _ => None,
        }
    }

    /// The value as number, for backends: 0 or 1 for switches, the number
    /// for ranges, and the ID of a choice. `None` if the value has a
    /// different type.
    pub fn to_number(&self, value: &Value) -> Option<i64> {
        match (self, value) {
            (Self::Bool, Value::Bool(on)) => Some((*on).into()),
            (Self::Int { .. }, Value::Int(v)) => Some(*v),
            (Self::Choice(_), Value::Choice(id)) => Some((*id).into()),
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
        }
    }
}


/// Option of a setting with choices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// ID of this choice, unique for the setting. Usually the value sent to
    /// the device.
    pub id: u32,

    /// Stable name, in kebab case, e.g. `transparency`.
    pub name: String,

    /// Short human-readable name, e.g. `Transparency`.
    pub label: String,

    /// Human-readable description, e.g. for tooltips.
    pub description: Option<String>,
}


/// Value of a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    Bool(bool),
    Int(i64),

    /// ID of a choice, see [`Choice::id`]. Devices may report values that are
    /// not offered.
    Choice(u32),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(on) => write!(f, "{}", if *on { "on" } else { "off" }),
            Self::Int(v) => write!(f, "{v}"),
            Self::Choice(id) => write!(f, "{id}"),
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    fn choice(id: u32, name: &str) -> Choice {
        Choice { id, name: name.into(), label: name.to_uppercase(), description: None }
    }

    fn setting(kind: ValueKind) -> SettingInfo {
        SettingInfo {
            id: "test".into(),
            label: "Test".into(),
            description: None,
            kind,
            disconnects: false,
            advanced: false,
        }
    }

    #[test]
    fn test_parse() {
        let switch = setting(ValueKind::Bool);
        assert_eq!(switch.parse("on").unwrap(), Value::Bool(true));
        assert_eq!(switch.parse("false").unwrap(), Value::Bool(false));
        assert!(switch.parse("1").is_err());

        let level = setting(ValueKind::Int { min: 1, max: 5 });
        assert_eq!(level.parse("7").unwrap(), Value::Int(7));
        assert!(level.parse("high").is_err());

        let mode = setting(ValueKind::Choice(vec![choice(0, "off"), choice(2, "anc")]));
        assert_eq!(mode.parse("anc").unwrap(), Value::Choice(2));
        assert_eq!(mode.parse("5").unwrap(), Value::Choice(5));
        assert!(mode.parse("transparency").is_err());

        assert_eq!(mode.format(&Value::Choice(2)), "anc");
        assert_eq!(mode.format(&Value::Choice(5)), "unknown (5)");
        assert_eq!(mode.label(&Value::Choice(2)), "ANC");
        assert_eq!(switch.format(&Value::Bool(true)), "on");
    }

    #[test]
    fn test_contains() {
        let level = ValueKind::Int { min: 1, max: 5 };
        assert!(level.contains(&Value::Int(5)));
        assert!(!level.contains(&Value::Int(0)));
        assert!(!level.contains(&Value::Bool(true)));

        let mode = ValueKind::Choice(vec![choice(0, "off"), choice(2, "anc")]);
        assert!(mode.contains(&Value::Choice(2)));
        assert!(!mode.contains(&Value::Choice(1)));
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
    }
}
