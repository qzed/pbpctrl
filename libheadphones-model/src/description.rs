//! Description of a connected device: what it is, and which properties,
//! actions, and monitors it has.

use std::fmt;

use crate::action::{ActionInfo, FieldInfo, MonitorInfo};
use crate::id::{ActionId, GroupId, MonitorId, PropertyId};
use crate::property::PropertyInfo;


/// Description of a connected device, see
/// `Device::describe`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Description {
    /// Vendor, e.g. `Google`.
    pub vendor: String,

    /// Model, e.g. `Pixel Buds Pro 2`. Properties and offered values of
    /// unknown models are best guesses.
    pub model: Model,

    /// Earbuds or headphones, if known.
    pub form_factor: Option<FormFactor>,

    /// Settings and states of the device, see [`PropertyInfo::access`].
    pub properties: Vec<PropertyInfo>,

    /// Commands the device runs, see `Device::run`.
    pub actions: Vec<ActionInfo>,

    /// Streams of records the device reports while being monitored, see
    /// `Device::monitor`.
    pub monitors: Vec<MonitorInfo>,

    /// Fields of the details about the device, e.g. firmware versions and
    /// serial numbers, see `Device::details`. Empty if it has none.
    pub details: Vec<FieldInfo>,

    /// Groups of related settings, states, actions, monitors, and details,
    /// in the order to show them, e.g. as sections. Within a group, show
    /// properties before actions, both in the order given here.
    pub groups: Vec<GroupInfo>,
}

impl Description {
    /// The property with the given ID.
    pub fn property(&self, id: &PropertyId) -> Option<&PropertyInfo> {
        self.properties.iter().find(|p| p.id == *id)
    }

    /// The action with the given ID.
    pub fn action(&self, id: &ActionId) -> Option<&ActionInfo> {
        self.actions.iter().find(|a| a.id == *id)
    }

    /// The monitor with the given ID.
    pub fn monitor(&self, id: &MonitorId) -> Option<&MonitorInfo> {
        self.monitors.iter().find(|m| m.id == *id)
    }

    /// The group with the given ID.
    pub fn group(&self, id: &GroupId) -> Option<&GroupInfo> {
        self.groups.iter().find(|g| g.id == *id)
    }
}


/// Group of related properties, actions, and monitors, e.g. `Voice
/// prompts`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GroupInfo {
    /// Stable ID, e.g. `voice-prompts`.
    pub id: GroupId,

    /// Short human-readable name, e.g. `Voice prompts`. May differ between
    /// models, e.g. `Earbuds` or `Headphones` for the device itself.
    pub label: String,

    /// Human-readable description, e.g. for tooltips.
    pub description: Option<String>,
}


/// Model of a device.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Model {
    /// Name of the model, e.g. `Pixel Buds Pro 2`.
    Known(String),

    /// Model the backend does not know, with the ID the device reported,
    /// e.g. a number, to identify it in bug reports.
    Unknown(String),
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Known(name) => write!(f, "{name}"),
            Self::Unknown(id) => write!(f, "unknown ({id})"),
        }
    }
}


/// Type of device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum FormFactor {
    /// Earbuds with a charging case.
    Earbuds,

    /// Headphones.
    Headphones,
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_model() {
        assert_eq!(Model::Known("AMIRON 300".into()).to_string(), "AMIRON 300");
        assert_eq!(Model::Unknown("9".into()).to_string(), "unknown (9)");
    }
}
