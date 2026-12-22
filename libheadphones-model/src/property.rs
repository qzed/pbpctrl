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
