//! What frontends show about an item, e.g. a setting, parts of a device, and
//! battery levels.

use std::fmt;
use std::time::Duration;

use crate::condition::Condition;
use crate::value::Value;
use crate::{GroupId, PropertyId};


/// How to show an item to the user: a property, action, monitor, or field.
///
/// Together with [`Description::groups`](crate::Description::groups), this
/// is all a frontend needs to lay out its controls: the groups are the
/// sections, in order, and contain the items in the order of the
/// description. Vendor crates choose what suits each model.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Info {
    /// Short human-readable name, e.g. `Noise control`. Does not contain the
    /// part, see [`Self::title`].
    pub label: String,

    /// Human-readable description, e.g. for tooltips, or what the user needs
    /// to do.
    pub description: Option<String>,

    /// ID of the group this belongs to, see
    /// [`Description::groups`](crate::Description::groups).
    pub group: Option<GroupId>,

    /// Heading within the group, e.g. `Volume` for some of many voice prompts.
    /// Items with the same heading follow each other. Not needed to tell items
    /// apart, so frontends may leave it out.
    #[cfg_attr(feature = "serde", serde(default))]
    pub heading: Option<String>,

    /// Part of the device this is about, if there are separate items for
    /// different parts, e.g. the action of a gesture on the left bud. These
    /// have the same label and group, so that frontends can show them next to
    /// each other.
    #[cfg_attr(feature = "serde", serde(default))]
    pub part: Option<Part>,

    /// How prominently to show this.
    #[cfg_attr(feature = "serde", serde(default))]
    pub prominence: Prominence,

    /// Condition under which this is of any use, e.g. the language of voice
    /// prompts while these are on. Frontends may hide it otherwise, see
    /// [`Self::is_relevant`]. Always relevant if `None`.
    ///
    /// This does not tell whether a setting can be changed, see
    /// [`PropertyInfo::writable_when`](crate::PropertyInfo::writable_when).
    #[cfg_attr(feature = "serde", serde(default))]
    pub relevant_when: Option<Condition>,
}

impl Info {
    /// Item with the given label, and defaults otherwise.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: None,
            group: None,
            heading: None,
            part: None,
            prominence: Prominence::default(),
            relevant_when: None,
        }
    }

    pub fn description(self, description: impl Into<String>) -> Self {
        Self { description: Some(description.into()), ..self }
    }

    pub fn group(self, group: GroupId) -> Self {
        Self { group: Some(group), ..self }
    }

    pub fn heading(self, heading: impl Into<String>) -> Self {
        Self { heading: Some(heading.into()), ..self }
    }

    pub fn part(self, part: Part) -> Self {
        Self { part: Some(part), ..self }
    }

    pub fn prominence(self, prominence: Prominence) -> Self {
        Self { prominence, ..self }
    }

    pub fn relevant_when(self, condition: Condition) -> Self {
        Self { relevant_when: Some(condition), ..self }
    }

    /// The label with the part, e.g. `Double tap (left bud)`, to be shown on
    /// its own.
    pub fn title(&self) -> String {
        match self.part {
            None | Some(Part::Device) => self.label.clone(),
            Some(part) => format!("{} ({})", self.label, part.label().to_lowercase()),
        }
    }

    /// Whether this is of any use for the given current values and battery
    /// levels, see [`Self::relevant_when`]. Also if that depends on something
    /// that is not known.
    pub fn is_relevant(&self, current: &dyn Fn(&PropertyId) -> Option<Value>, battery: Option<&Battery>) -> bool {
        self.relevant_when.as_ref().is_none_or(|c| c.holds(current, battery).unwrap_or(true))
    }
}


/// How prominently to show an item, from most to least.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Prominence {
    /// Used often or of interest at a glance, e.g. the noise control mode.
    /// Shown right away, e.g. in the menu of a status bar.
    Main,

    /// Shown with all other settings, e.g. in a settings window.
    #[default]
    Normal,

    /// Rarely needed, e.g. whether single voice prompts are played. Folded
    /// away, or left out if it cannot be changed.
    Detail,

    /// Only relevant for diagnostics or setup. Not shown unless asked for.
    Internal,
}


/// Part of a device, e.g. a bud of earbuds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Part {
    /// The device as a whole, e.g. headphones.
    Device,

    /// Left bud of earbuds.
    Left,

    /// Right bud of earbuds.
    Right,

    /// Charging case of earbuds.
    Case,
}

impl Part {
    /// Stable name, e.g. `left`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Device => "device",
            Self::Left => "left",
            Self::Right => "right",
            Self::Case => "case",
        }
    }

    /// Short human-readable name, e.g. `Left bud`.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Device => "Device",
            Self::Left => "Left bud",
            Self::Right => "Right bud",
            Self::Case => "Case",
        }
    }
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}


/// Battery levels of all parts of a device with a battery.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Battery {
    pub levels: Vec<BatteryLevel>,
}

impl Battery {
    /// Battery level of the given part.
    pub fn get(&self, part: Part) -> Option<&BatteryLevel> {
        self.levels.iter().find(|l| l.part == part)
    }

    /// Whether the given part can be reached right now, i.e. its battery
    /// level is known. A bud in the closed case cannot be reached, nor can
    /// one that is out of range or empty. A bud in the open case can, and
    /// may not be told apart from a worn one.
    ///
    /// Use this e.g. to show either both buds, or one, together with the
    /// case. For the case, it means that its level is known, which some
    /// devices only report while it is open.
    pub fn is_available(&self, part: Part) -> bool {
        self.get(part).is_some_and(|l| l.percent.is_some())
    }

    /// The parts that can be reached right now, see [`Self::is_available`].
    pub fn available(&self) -> impl Iterator<Item = Part> + '_ {
        self.levels.iter().filter(|l| l.percent.is_some()).map(|l| l.part)
    }
}

/// Battery level of a part of a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BatteryLevel {
    pub part: Part,

    /// Level in percent. `None` if not known, e.g. for a closed case or a
    /// bud that is restarting.
    pub percent: Option<u8>,

    /// Whether the battery is being charged, if reported.
    pub charging: Option<ChargingState>,

    /// Remaining time of use, if reported. Serialized in seconds.
    #[cfg_attr(feature = "serde", serde(default, with = "seconds"))]
    pub remaining: Option<Duration>,
}

/// Whether a battery is being charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum ChargingState {
    NotCharging,

    /// Charging via cable, or in the case.
    Charging,

    ChargingWirelessly,
}

impl ChargingState {
    /// Stable name, e.g. `charging`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::NotCharging => "not-charging",
            Self::Charging => "charging",
            Self::ChargingWirelessly => "charging-wirelessly",
        }
    }
}

impl fmt::Display for ChargingState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}


/// Serialization of an optional duration in whole seconds.
#[cfg(feature = "serde")]
pub(crate) mod seconds {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<Duration>, serializer: S) -> Result<S::Ok, S::Error> {
        value.map(|d| d.as_secs()).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Duration>, D::Error> {
        Ok(Option::<u64>::deserialize(deserializer)?.map(Duration::from_secs))
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_info() {
        let mode = PropertyId::from_static("mode");
        let info = Info::new("Double tap")
            .part(Part::Left)
            .relevant_when(Condition::is(mode, Value::Bool(true)));

        assert_eq!(info.title(), "Double tap (left bud)");
        assert_eq!(Info::new("Name").title(), "Name");

        // Shown if not known.
        assert!(info.is_relevant(&|_| Some(Value::Bool(true)), None));
        assert!(!info.is_relevant(&|_| Some(Value::Bool(false)), None));
        assert!(info.is_relevant(&|_| None, None));

        assert!(Prominence::Main < Prominence::Detail);
    }

    #[test]
    fn test_available() {
        let level = |part, percent| BatteryLevel { part, percent, charging: None, remaining: None };

        // The left bud is in the closed case.
        let battery = Battery {
            levels: vec![level(Part::Left, None), level(Part::Right, Some(80)), level(Part::Case, Some(50))],
        };

        assert!(!battery.is_available(Part::Left));
        assert!(battery.is_available(Part::Right));
        assert!(!battery.is_available(Part::Device));
        assert_eq!(battery.available().collect::<Vec<_>>(), [Part::Right, Part::Case]);
    }
}
