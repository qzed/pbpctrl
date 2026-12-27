//! Conditions on the current values of properties, e.g. under which a setting
//! can be changed or is relevant.

use crate::value::Value;
use crate::PropertyId;


/// Condition on the current values of properties.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Condition {
    /// The property has one of the given values.
    Is { property: PropertyId, values: Vec<Value> },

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

    /// Whether the condition holds for the given current values. `None` if
    /// that depends on values that are not known.
    pub fn holds(&self, current: &dyn Fn(&PropertyId) -> Option<Value>) -> Option<bool> {
        match self {
            Self::Is { property, values } => current(property).map(|value| values.contains(&value)),
            Self::All(conditions) => decide(conditions, current, false),
            Self::Any(conditions) => decide(conditions, current, true),
        }
    }

    /// The properties this depends on. May contain some repeatedly.
    pub fn properties(&self) -> Vec<&PropertyId> {
        match self {
            Self::Is { property, .. } => vec![property],
            Self::All(conditions) | Self::Any(conditions) => {
                conditions.iter().flat_map(Self::properties).collect()
            },
        }
    }

    /// Whether this depends on the given property.
    pub fn depends_on(&self, id: &PropertyId) -> bool {
        self.properties().contains(&id)
    }
}

/// Combine conditions, where a single one with the result `decisive` decides.
/// Otherwise, the result is unknown if any of them is.
fn decide(conditions: &[Condition], current: &dyn Fn(&PropertyId) -> Option<Value>, decisive: bool) -> Option<bool> {
    let mut unknown = false;

    for condition in conditions {
        match condition.holds(current) {
            Some(holds) if holds == decisive => return Some(decisive),
            Some(_) => {},
            None => unknown = true,
        }
    }

    (!unknown).then_some(!decisive)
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

        let holds = |condition: Condition| condition.holds(&current);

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
    fn test_depends_on() {
        let on = |id| Condition::is(PropertyId::from_static(id), Value::Bool(true));
        let condition = Condition::All(vec![on("a"), Condition::Any(vec![on("b"), on("c")])]);

        assert!(condition.depends_on(&PropertyId::from_static("a")));
        assert!(condition.depends_on(&PropertyId::from_static("c")));
        assert!(!condition.depends_on(&PropertyId::from_static("d")));
    }
}
