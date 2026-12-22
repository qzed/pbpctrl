//! Properties of a device: settings that can be changed, and states the
//! device reports.

use crate::value::{Value, ValueKind};
use crate::{Error, GroupId, PropertyId};


/// Description of a property of a device: a named value that can be read,
/// changed, or is reported, depending on its [`Access`]. Settings, e.g. the
/// noise control mode, can be changed. States, e.g. whether a bud is in the
/// case, can only be read.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PropertyInfo {
    /// Stable ID, in kebab case, e.g. `anc-mode`. Properties of different
    /// vendors with the same ID have the same meaning, but may offer
    /// different values, and may differ in access.
    pub id: PropertyId,

    /// Short human-readable name, e.g. `Noise control`.
    pub label: String,

    /// Human-readable description, e.g. for tooltips.
    pub description: Option<String>,

    /// ID of the group this belongs to, see
    /// [`Description::groups`](crate::Description::groups).
    pub group: Option<GroupId>,

    /// Type of the values and the values offered.
    pub kind: ValueKind,

    /// How the value can be accessed.
    pub access: Access,

    /// Whether the device closes the connection after changing this
    /// property, e.g. because it restarts. Connecting again may fail for a
    /// while.
    pub disconnects: bool,

    /// Whether this is only relevant for diagnostics or setup, and should not
    /// be shown by default.
    pub advanced: bool,

    /// Condition under which a setting can be changed, e.g. a level that
    /// only applies in one mode. Frontends may check it against the current
    /// values, see [`Condition::holds`]. It can always be changed if `None`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub writable_when: Option<Condition>,
}

impl PropertyInfo {
    /// Whether this is a setting, i.e. can be changed.
    pub fn is_setting(&self) -> bool {
        self.access.write
    }

    /// Parse a value, see [`ValueKind::parse`].
    pub fn parse(&self, s: &str) -> Result<Value, Error> {
        self.kind.parse(s)
    }

    /// Show a value in the form accepted by [`PropertyInfo::parse`], see
    /// [`ValueKind::format`].
    pub fn format(&self, value: &Value) -> String {
        self.kind.format(value)
    }

    /// Human-readable form of a value, see [`ValueKind::label`].
    pub fn label(&self, value: &Value) -> String {
        self.kind.label(value)
    }

    /// Why this setting cannot be changed right now, given the current
    /// value of the property its condition depends on, see
    /// [`Self::writable_when`]. `None` if it can be changed, or if that value
    /// is not known.
    pub fn blocked_by(&self, current: impl FnOnce(&PropertyId) -> Option<Value>) -> Option<&str> {
        let condition = self.writable_when.as_ref()?;

        if condition.holds(current(&condition.property).as_ref()) {
            None
        } else {
            Some(&condition.reason)
        }
    }
}


/// Condition under which a setting can be changed: another property, or the
/// setting itself, has one of the given values. For example, a level that
/// only applies in one mode, or a mode that cannot be changed while the
/// device reports that it is not worn.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Condition {
    /// The property it depends on.
    pub property: PropertyId,

    /// Values of that property under which the setting can be changed.
    pub values: Vec<Value>,

    /// Human-readable reason why it cannot be changed otherwise, e.g. `Only
    /// applied in noise cancelling mode.`
    pub reason: String,
}

impl Condition {
    /// Whether the setting can be changed with the given value of the
    /// property it depends on. Holds if that value is not known.
    pub fn holds(&self, value: Option<&Value>) -> bool {
        value.is_none_or(|v| self.values.contains(v))
    }
}


/// How the value of a property can be accessed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Access {
    /// Whether the value can be read, see `Device::get`.
    pub read: bool,

    /// Whether the value can be changed, see `Device::set`.
    pub write: bool,

    /// Whether the device reports changes, e.g. made via its controls, see
    /// [`Change::Property`](crate::Change::Property). Changes of other
    /// properties are only noticed by reading them again.
    pub notify: bool,
}

impl Access {
    /// Setting that can be read and changed, without reported changes.
    pub const SETTING: Self = Self { read: true, write: true, notify: false };

    /// State that can only be read, without reported changes.
    pub const STATE: Self = Self { read: true, write: false, notify: false };

    /// The same access, with or without reported changes.
    pub const fn notify(self, notify: bool) -> Self {
        Self { notify, ..self }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_blocked_by() {
        let mode = PropertyId::from_static("anc-mode");
        let level = PropertyInfo {
            id: PropertyId::from_static("anc-level"),
            label: "ANC level".into(),
            description: None,
            group: None,
            kind: ValueKind::Int { min: Some(0), max: Some(5), unit: None },
            access: Access::SETTING,
            disconnects: false,
            advanced: false,
            writable_when: Some(Condition {
                property: mode.clone(),
                values: vec![Value::Choice(2)],
                reason: "Only applied in noise cancelling mode.".into(),
            }),
        };

        assert_eq!(level.blocked_by(|_| Some(Value::Choice(2))), None);
        assert_eq!(level.blocked_by(|_| Some(Value::Choice(1))), Some("Only applied in noise cancelling mode."));
        assert_eq!(level.blocked_by(|_| None), None);

        let other = PropertyInfo { writable_when: None, ..level };
        assert_eq!(other.blocked_by(|_| Some(Value::Choice(1))), None);
    }
}
