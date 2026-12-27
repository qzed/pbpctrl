//! Conditions on the current state of a device, e.g. under which a setting can
//! be changed or is relevant.

use crate::info::{Battery, Part};
use crate::value::Value;
use crate::PropertyId;


/// Condition on the current state of a device: the values of its properties,
/// and which of its parts can be reached.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Condition {
    /// The property has one of the given values.
    Is { property: PropertyId, values: Vec<Value> },

    /// The part can be reached, see [`Battery::is_available`].
    Available(Part),

    /// All of the conditions hold.
    All(Vec<Condition>),

    /// At least one of the conditions holds.
    Any(Vec<Condition>),
}

impl Condition {
    /// Condition that the property has the given value.
    pub fn is(property: PropertyId, value: Value) -> Self {
        Self::Is { property, values: vec![value] }
    }

    /// Condition that both buds can be reached.
    pub fn both_buds() -> Self {
        Self::All(vec![Self::Available(Part::Left), Self::Available(Part::Right)])
    }

    /// Whether the condition holds for the given current values and battery
    /// levels, which tell what can be reached. `None` if that depends on
    /// something that is not known.
    pub fn holds(&self, current: &dyn Fn(&PropertyId) -> Option<Value>, battery: Option<&Battery>) -> Option<bool> {
        // A single condition with the result `decisive` decides. Otherwise,
        // the result is unknown if any of them is.
        let decide = |conditions: &[Condition], decisive: bool| {
            let mut unknown = false;

            for condition in conditions {
                match condition.holds(current, battery) {
                    Some(holds) if holds == decisive => return Some(decisive),
                    Some(_) => {},
                    None => unknown = true,
                }
            }

            (!unknown).then_some(!decisive)
        };

        match self {
            Self::Is { property, values } => current(property).map(|value| values.contains(&value)),
            Self::Available(part) => battery?.get(*part).map(|level| level.percent.is_some()),
            Self::All(conditions) => decide(conditions, false),
            Self::Any(conditions) => decide(conditions, true),
        }
    }

    /// The properties this depends on. May contain some repeatedly.
    pub fn properties(&self) -> Vec<&PropertyId> {
        match self {
            Self::Is { property, .. } => vec![property],
            Self::Available(_) => Vec::new(),
            Self::All(conditions) | Self::Any(conditions) => {
                conditions.iter().flat_map(Self::properties).collect()
            },
        }
    }

    /// Whether this depends on the given property.
    pub fn depends_on(&self, id: &PropertyId) -> bool {
        self.properties().contains(&id)
    }

    /// Whether this depends on what can be reached, i.e. the battery levels.
    pub fn depends_on_battery(&self) -> bool {
        match self {
            Self::Is { .. } => false,
            Self::Available(_) => true,
            Self::All(conditions) | Self::Any(conditions) => conditions.iter().any(Self::depends_on_battery),
        }
    }
}

/// Condition that needs to be met, e.g. for changing a setting, with the
/// reason to show if it is not.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Requirement {
    pub condition: Condition,

    /// Human-readable reason, e.g. `Only applied in noise cancelling mode.`
    pub reason: String,
}

impl Requirement {
    /// The reason if this is not met for the given current values and battery
    /// levels, see [`Condition::holds`]. `None` if it is met, or if that depends
    /// on something that is not known.
    pub fn unmet(&self, current: &dyn Fn(&PropertyId) -> Option<Value>, battery: Option<&Battery>) -> Option<&str> {
        match self.condition.holds(current, battery) {
            Some(false) => Some(&self.reason),
            Some(true) | None => None,
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_holds() {
        let on = |id| Condition::is(PropertyId::from_static(id), Value::Bool(true));

        // `on` is on, `off` is off, and others are not known.
        let current = |id: &PropertyId| match id.as_str() {
            "on" => Some(Value::Bool(true)),
            "off" => Some(Value::Bool(false)),
            _ => None,
        };

        let holds = |condition: Condition| condition.holds(&current, None);

        assert_eq!(holds(on("on")), Some(true));
        assert_eq!(holds(on("off")), Some(false));
        assert_eq!(holds(on("other")), None);

        assert_eq!(holds(Condition::All(vec![on("on"), on("on")])), Some(true));
        assert_eq!(holds(Condition::All(vec![on("other"), on("off")])), Some(false));
        assert_eq!(holds(Condition::All(vec![on("on"), on("other")])), None);

        assert_eq!(holds(Condition::Any(vec![on("off"), on("on")])), Some(true));
        assert_eq!(holds(Condition::Any(vec![on("other"), on("on")])), Some(true));
        assert_eq!(holds(Condition::Any(vec![on("off"), on("off")])), Some(false));
        assert_eq!(holds(Condition::Any(vec![on("off"), on("other")])), None);
    }

    #[test]
    fn test_available() {
        use crate::info::BatteryLevel;

        let level = |part, percent| BatteryLevel { part, percent, charging: None, remaining: None };
        let holds = |condition: Condition, left| {
            let battery = Battery { levels: vec![level(Part::Left, left), level(Part::Right, Some(100))] };
            condition.holds(&|_| None, Some(&battery))
        };

        assert_eq!(holds(Condition::both_buds(), Some(80)), Some(true));
        assert_eq!(holds(Condition::both_buds(), None), Some(false));
        assert_eq!(holds(Condition::Available(Part::Right), None), Some(true));

        // Not known without battery levels, or for a part these do not have.
        assert_eq!(Condition::both_buds().holds(&|_| None, None), None);
        assert_eq!(holds(Condition::Available(Part::Case), None), None);
    }

    #[test]
    fn test_depends_on() {
        let on = |id| Condition::is(PropertyId::from_static(id), Value::Bool(true));
        let condition = Condition::All(vec![on("a"), Condition::Any(vec![on("b"), on("c")])]);

        assert!(condition.depends_on(&PropertyId::from_static("a")));
        assert!(condition.depends_on(&PropertyId::from_static("c")));
        assert!(!condition.depends_on(&PropertyId::from_static("d")));
        assert!(!condition.depends_on_battery());
        assert!(Condition::Any(vec![condition, Condition::both_buds()]).depends_on_battery());
    }
}
