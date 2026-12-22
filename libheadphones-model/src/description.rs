//! Description of a connected device: what it is, and which settings and
//! states it has.

use std::fmt;

use crate::action::{ActionInfo, MonitorInfo};
use crate::eq::EqualizerInfo;
use crate::id::{ActionId, GroupId, MonitorId, SettingId};
use crate::settings::SettingInfo;


/// Description of a connected device, see
/// [`Device::describe`](crate::Device::describe).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Description {
    /// Vendor, e.g. `Google`.
    pub vendor: String,

    /// Model, e.g. `Pixel Buds Pro 2`. Settings and offered values of
    /// unknown models are best guesses.
    pub model: Model,

    /// Earbuds or headphones, if known.
    pub form_factor: Option<FormFactor>,

    /// Features available in addition to the settings.
    pub features: Features,

    /// Settings and states of the device, see [`SettingInfo::category`].
    pub settings: Vec<SettingInfo>,

    /// Commands the device runs, see [`Device::run`](crate::Device::run).
    pub actions: Vec<ActionInfo>,

    /// Streams of records the device reports while being monitored, see
    /// [`Device::monitor`](crate::Device::monitor).
    pub monitors: Vec<MonitorInfo>,

    /// Groups of related settings, states, actions, and monitors, in the
    /// order to show them.
    pub groups: Vec<GroupInfo>,
}

impl Description {
    /// The setting or state with the given ID.
    pub fn setting(&self, id: &SettingId) -> Option<&SettingInfo> {
        self.settings.iter().find(|s| s.id == *id)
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

    /// Settings and states of the given group, or the ones without group.
    pub fn grouped<'a>(&'a self, group: Option<&'a GroupId>) -> impl Iterator<Item = &'a SettingInfo> + 'a {
        self.settings.iter().filter(move |s| s.group.as_ref() == group)
    }
}


/// Group of related settings, states, actions, and monitors, e.g. `Voice
/// prompts`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GroupInfo {
    /// Stable ID, e.g. `voice-prompts`.
    pub id: GroupId,

    /// Short human-readable name, e.g. `Voice prompts`.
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


/// Features available for a device in addition to the settings.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Features {
    /// Battery levels, see [`Device::battery`](crate::Device::battery).
    pub battery: bool,

    /// Device details, see [`Device::details`](crate::Device::details).
    pub details: bool,

    /// Custom EQ, see [`Device::equalizer`](crate::Device::equalizer).
    pub equalizer: Option<EqualizerInfo>,

    /// Reported changes, see [`Device::events`](crate::Device::events).
    pub events: bool,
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
