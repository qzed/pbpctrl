//! Actions and monitors: commands a device runs, and streams of records it
//! reports while being monitored.
//!
//! Both take parameters and produce [`Record`]s, whose fields are described
//! with the same value types as settings, so that frontends can show them
//! without knowing what they are.
//!
//! Both can be stopped with a
//! `CancellationToken`. They then restore the
//! normal operation of the device, e.g. end a test, before they finish.

use crate::value::{Value, ValueKind};
use crate::{ActionId, Error, FieldId, GroupId, MonitorId};


/// Description of a command a device runs, e.g. skipping to the next track
/// or testing the fit of the eartips.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ActionInfo {
    /// Stable ID, e.g. `next-track`. Actions of different vendors with the
    /// same ID have the same meaning.
    pub id: ActionId,

    /// Short human-readable name, e.g. `Next track`.
    pub label: String,

    /// Human-readable description, e.g. what the user needs to do.
    pub description: Option<String>,

    /// ID of the group this belongs to, see
    /// [`Description::groups`](crate::Description::groups).
    pub group: Option<GroupId>,

    /// Parameters, see `Device::run`.
    pub params: Vec<FieldInfo>,

    /// Fields of the result. Empty if there is none.
    pub result: Vec<FieldInfo>,

    /// Whether the action takes a while, e.g. a test that runs for up to a
    /// minute, instead of completing right away.
    pub long_running: bool,

    /// ID of an action that restores the normal operation of the device if
    /// this one has not completed, e.g. because the connection has been
    /// lost. Run it after connecting again.
    pub recovery: Option<ActionId>,

    /// Whether this is only relevant for diagnostics or setup, and should not
    /// be shown by default.
    pub advanced: bool,
}


/// Description of a stream of records a device reports while being
/// monitored, e.g. detected head gestures.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MonitorInfo {
    /// Stable ID, e.g. `head-gestures`.
    pub id: MonitorId,

    /// Short human-readable name, e.g. `Head gestures`.
    pub label: String,

    /// Human-readable description, e.g. what the user needs to do.
    pub description: Option<String>,

    /// ID of the group this belongs to, see
    /// [`Description::groups`](crate::Description::groups).
    pub group: Option<GroupId>,

    /// Parameters, see `Device::monitor`. A parameter with the ID of a
    /// field is the state to start with, e.g. whether the microphone is
    /// muted. When monitoring again, e.g. after the connection has been
    /// lost, pass the last reported value of that field.
    pub params: Vec<FieldInfo>,

    /// Fields of the reported records.
    pub fields: Vec<FieldInfo>,

    /// Whether this is only relevant for diagnostics or setup, and should not
    /// be shown by default.
    pub advanced: bool,
}


/// Description of a parameter of an action or monitor, or of a field of
/// their records.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FieldInfo {
    /// Stable ID, e.g. `left-fit`.
    pub id: FieldId,

    /// Short human-readable name, e.g. `Fit score`.
    pub label: String,

    /// Human-readable description, e.g. for tooltips.
    pub description: Option<String>,

    /// Group this field belongs to, if any, e.g. `firmware` for a firmware
    /// version in the details. See
    /// [`Description::groups`](crate::Description::groups).
    pub group: Option<GroupId>,

    /// Type of the values and the values offered.
    pub kind: ValueKind,

    /// Value of a parameter if not given. Parameters without default are
    /// required. Not used for fields of records.
    pub default: Option<Value>,
}


/// Values of parameters, results, or reported records, by the IDs of their
/// fields. Fields without value are not available, e.g. the result for a
/// bud that is in the case.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct Record {
    pub values: Vec<(FieldId, Value)>,
}

impl FieldInfo {
    /// Field without description and default.
    pub fn new(id: FieldId, label: impl Into<String>, kind: ValueKind) -> Self {
        Self { id, label: label.into(), description: None, group: None, kind, default: None }
    }

    /// Field with a record of the given fields, e.g. the results for one bud.
    pub fn record(id: FieldId, label: impl Into<String>, fields: Vec<FieldInfo>) -> Self {
        Self::new(id, label, ValueKind::Record(fields))
    }

    /// Field with text reported by the device, e.g. a firmware version.
    pub fn text(id: FieldId, label: impl Into<String>) -> Self {
        Self::new(id, label, ValueKind::Text { min_bytes: 0, max_bytes: None })
    }
}

impl Record {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a value.
    pub fn with(mut self, id: FieldId, value: Value) -> Self {
        self.push(id, value);
        self
    }

    /// Add or replace a value.
    pub fn push(&mut self, id: FieldId, value: Value) {
        match self.values.iter_mut().find(|(i, _)| *i == id) {
            Some((_, v)) => *v = value,
            None => self.values.push((id, value)),
        }
    }

    /// The value of the given field.
    pub fn get(&self, id: &str) -> Option<&Value> {
        self.values.iter().find(|(i, _)| *i == id).map(|(_, v)| v)
    }

    /// Set the value of a field, replacing any previous one.
    pub fn set(&mut self, id: FieldId, value: Value) {
        match self.values.iter_mut().find(|(i, _)| *i == id) {
            Some((_, v)) => *v = value,
            None => self.values.push((id, value)),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}


/// Check the given parameters and fill in defaults, in the order of their
/// descriptions. Fails with [`Error::InvalidParam`] if a parameter is unknown,
/// missing, or its value is not offered.
pub fn check_params(params: &[FieldInfo], given: Record) -> Result<Record, Error> {
    if let Some((id, _)) = given.values.iter().find(|(id, _)| !params.iter().any(|p| p.id == *id)) {
        return Err(Error::InvalidParam(id.clone()));
    }

    let mut checked = Record::new();

    for param in params {
        let value = match (given.get(&param.id), &param.default) {
            (Some(value), _) => value.clone(),
            (None, Some(default)) => default.clone(),
            (None, None) => return Err(Error::InvalidParam(param.id.clone())),
        };

        if !param.kind.contains(&value) {
            return Err(Error::InvalidParam(param.id.clone()));
        }

        checked.push(param.id.clone(), value);
    }

    Ok(checked)
}


#[cfg(test)]
mod test {
    use super::*;

    fn param(id: &'static str, default: Option<Value>) -> FieldInfo {
        FieldInfo {
            id: FieldId::from_static(id),
            label: id.into(),
            description: None,
            group: None,
            kind: ValueKind::Switch,
            default,
        }
    }

    fn id(name: &'static str) -> FieldId {
        FieldId::from_static(name)
    }

    #[test]
    fn test_record() {
        let mut record = Record::new().with(id("a"), Value::Bool(true));
        record.push(id("b"), Value::Int(1));
        record.push(id("a"), Value::Bool(false));

        assert_eq!(record.get("a"), Some(&Value::Bool(false)));
        assert_eq!(record.get("b"), Some(&Value::Int(1)));
        assert_eq!(record.get("c"), None);
        assert_eq!(record.values.len(), 2);
    }

    #[test]
    fn test_check_params() {
        let params = [param("sound", Some(Value::Bool(true))), param("left", None)];

        let given = Record::new().with(id("left"), Value::Bool(false));
        let checked = check_params(&params, given).unwrap();
        assert_eq!(checked, Record::new().with(id("sound"), Value::Bool(true)).with(id("left"), Value::Bool(false)));

        // Missing, unknown, and invalid parameters.
        assert!(matches!(check_params(&params, Record::new()), Err(Error::InvalidParam(id)) if id == "left"));

        let given = Record::new().with(id("left"), Value::Bool(true)).with(id("right"), Value::Bool(true));
        assert!(matches!(check_params(&params, given), Err(Error::InvalidParam(id)) if id == "right"));

        let given = Record::new().with(id("left"), Value::Int(1));
        assert!(matches!(check_params(&params, given), Err(Error::InvalidParam(id)) if id == "left"));
    }
}
