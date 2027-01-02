//! Properties of a device: settings that can be changed, and states the
//! device reports.

use crate::condition::Requirement;
use crate::info::{Battery, Info};
use crate::value::{Value, ValueKind};
use crate::{Error, PropertyId};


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

    #[cfg_attr(feature = "serde", serde(flatten))]
    pub info: Info,

    /// Type of the values and the values offered.
    pub kind: ValueKind,

    /// How the value can be accessed.
    pub access: Access,

    /// Whether changing this interrupts the connection, and for how long.
    #[cfg_attr(feature = "serde", serde(default))]
    pub interruption: Option<Interruption>,

    /// What is required to change a setting, e.g. for a level that is only
    /// applied in one mode, or a curve that is stored on both buds. It can always
    /// be changed if `None`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub writable_when: Option<Requirement>,

    /// What is required for previews to have an effect, see
    /// [`Access::preview`], e.g. that the custom EQ is selected. They always
    /// have one if `None`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub previewable_when: Option<Requirement>,

    /// Other properties that may change when changing this one, e.g. the EQ
    /// preset when changing the custom EQ. Read them again after that, as the
    /// device does not necessarily report it.
    #[cfg_attr(feature = "serde", serde(default))]
    pub affects: Vec<PropertyId>,
}

impl PropertyInfo {
    /// Property that can always be changed if it is a setting, without any
    /// side effects.
    pub fn new(id: PropertyId, info: Info, kind: ValueKind, access: Access) -> Self {
        Self {
            id,
            info,
            kind,
            access,
            interruption: None,
            writable_when: None,
            previewable_when: None,
            affects: Vec::new(),
        }
    }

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

    /// Why this setting cannot be changed right now, given the current values
    /// of other properties and battery levels, see [`Self::writable_when`] and
    /// [`Condition::holds`](crate::Condition::holds). `None` if it can be
    /// changed, or if that depends on something that is not known.
    pub fn blocked_by(
        &self,
        current: &dyn Fn(&PropertyId) -> Option<Value>,
        battery: Option<&Battery>,
    ) -> Option<&str> {
        self.writable_when.as_ref()?.unmet(current, battery)
    }

    /// Same as [`Self::blocked_by`], but for previews, which also require
    /// [`Self::previewable_when`].
    pub fn preview_blocked_by(
        &self,
        current: &dyn Fn(&PropertyId) -> Option<Value>,
        battery: Option<&Battery>,
    ) -> Option<&str> {
        self.blocked_by(current, battery)
            .or_else(|| self.previewable_when.as_ref()?.unmet(current, battery))
    }
}


/// Current status of a property of a device.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PropertyStatus {
    /// Last known value. `None` if it is not known or not available, e.g.
    /// while a bud is in the case.
    pub value: Option<Value>,

    /// Value the setting is being changed to, until the device has applied it.
    /// This may take a few seconds. See also [`Self::shown`].
    #[cfg_attr(feature = "serde", serde(default))]
    pub pending: Option<Value>,

    /// Why the setting cannot be changed right now, e.g. to disable its
    /// control and show the reason, see [`PropertyInfo::writable_when`].
    /// `None` if it can be changed, or if that depends on something that is
    /// not known.
    pub blocked: Option<String>,

    /// Whether values can be previewed right now, e.g. while the user moves a
    /// slider, see [`Access::preview`]. Otherwise, only change the setting.
    #[cfg_attr(feature = "serde", serde(default))]
    pub previewable: bool,

    /// Whether the property is of any use right now, e.g. to hide its control
    /// otherwise, see [`Info::relevant_when`].
    pub relevant: bool,
}

impl PropertyStatus {
    /// The value a control should show: the one the setting is being changed
    /// to, or otherwise the last known one. Goes back to the latter if changing
    /// it fails.
    pub fn shown(&self) -> Option<&Value> {
        self.pending.as_ref().or(self.value.as_ref())
    }
}


/// How changing a setting interrupts the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Interruption {
    /// The device connects again by itself within a few seconds.
    Reconnect,

    /// The device restarts and is not available for a while, e.g. half a
    /// minute. Ask the user before changing it.
    Restart,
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

    /// Whether values can be applied without storing them, e.g. while the
    /// user moves a slider, see `Device::preview`. May require something, see
    /// [`PropertyInfo::previewable_when`].
    #[cfg_attr(feature = "serde", serde(default))]
    pub preview: bool,
}

impl Access {
    /// Setting that can be read and changed, without reported changes.
    pub const SETTING: Self = Self { read: true, write: true, notify: false, preview: false };

    /// State that can only be read, without reported changes.
    pub const STATE: Self = Self { read: true, write: false, notify: false, preview: false };

    /// The same access, with or without reported changes.
    pub const fn notify(self, notify: bool) -> Self {
        Self { notify, ..self }
    }

    /// The same access, with or without applying values without storing them.
    pub const fn preview(self, preview: bool) -> Self {
        Self { preview, ..self }
    }
}


#[cfg(test)]
mod test {
    use crate::condition::Condition;

    use super::*;

    #[test]
    fn test_blocked_by() {
        let level = PropertyInfo {
            writable_when: Some(Requirement {
                condition: Condition::is(PropertyId::from_static("anc-mode"), Value::Choice(2)),
                reason: "Only applied in noise cancelling mode.".into(),
            }),
            ..PropertyInfo::new(
                PropertyId::from_static("anc-level"),
                Info::new("ANC level"),
                ValueKind::Int { min: Some(0), max: Some(5), unit: None },
                Access::SETTING,
            )
        };

        assert_eq!(level.blocked_by(&|_| Some(Value::Choice(2)), None), None);
        assert_eq!(level.blocked_by(&|_| Some(Value::Choice(1)), None), Some("Only applied in noise cancelling mode."));
        assert_eq!(level.blocked_by(&|_| None, None), None);

        let other = PropertyInfo { writable_when: None, previewable_when: level.writable_when.clone(), ..level.clone() };
        assert_eq!(other.blocked_by(&|_| Some(Value::Choice(1)), None), None);

        // Previews require both.
        for property in [&level, &other] {
            assert!(property.preview_blocked_by(&|_| Some(Value::Choice(1)), None).is_some());
            assert_eq!(property.preview_blocked_by(&|_| Some(Value::Choice(2)), None), None);
        }
    }
}
