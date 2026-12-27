//! Actions and monitors: commands a device runs, and streams of records it
//! reports while being monitored.
//!
//! Both take parameters and produce [`Record`]s, whose fields are described
//! with the same value types as settings, so that frontends can show them
//! without knowing what they are.
//!
//! Both can be stopped with a `CancellationToken`, or by dropping them. They
//! then restore the normal operation of the device, e.g. end a test.

use std::time::Duration;

use crate::info::Info;
use crate::value::{Value, ValueKind};
use crate::{ActionId, Error, FieldId, MonitorId};


/// Description of a command a device runs, e.g. skipping to the next track
/// or testing the fit of the eartips.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ActionInfo {
    /// Stable ID, e.g. `next-track`. Actions of different vendors with the
    /// same ID have the same meaning.
    pub id: ActionId,

    #[cfg_attr(feature = "serde", serde(flatten))]
    pub info: Info,

    /// Parameters, see `Device::run`.
    pub params: Vec<FieldInfo>,

    /// Fields of the result. Empty if there is none.
    pub result: Vec<FieldInfo>,

    /// How long the action takes at most, if it does not complete right away,
    /// e.g. to show the progress of a test. Not exact. Serialized in seconds.
    #[cfg_attr(feature = "serde", serde(default, with = "crate::info::seconds"))]
    pub duration: Option<Duration>,

    /// ID of an action that restores the normal operation of the device if
    /// this one has not completed, e.g. because the connection has been
    /// lost. Run it after connecting again.
    pub recovery: Option<ActionId>,
}


/// Description of a stream of records a device reports while being
/// monitored, e.g. detected head gestures.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MonitorInfo {
    /// Stable ID, e.g. `head-gestures`.
    pub id: MonitorId,

    #[cfg_attr(feature = "serde", serde(flatten))]
    pub info: Info,

    /// Parameters, see `Device::monitor`. A parameter with the ID of a
    /// field is the state to start with, e.g. whether the microphone is
    /// muted. When monitoring again, e.g. after the connection has been
    /// lost, pass the last reported value of that field, see
    /// [`Self::resume`].
    pub params: Vec<FieldInfo>,

    /// Fields of the reported records.
    pub fields: Vec<FieldInfo>,

    /// ID of an action that restores the normal operation of the device if
    /// that has not been possible when stopping, e.g. because the connection
    /// has been lost. Run it after connecting again.
    pub recovery: Option<ActionId>,
}


impl MonitorInfo {
    /// Parameters for monitoring again, to continue after the given record,
    /// see [`Self::params`].
    pub fn resume(&self, mut params: Record, last: &Record) -> Record {
        for param in &self.params {
            if let Some(value) = last.get(&param.id) {
                params.set(param.id.clone(), value.clone());
            }
        }

        params
    }
}


/// Current status of an action or monitor of a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct ActionStatus {
    /// Whether it is of any use right now, e.g. to hide its control otherwise,
    /// see [`Info::relevant_when`].
    pub relevant: bool,
}

impl ActionStatus {
    pub fn new(relevant: bool) -> Self {
        Self { relevant }
    }
}


/// Description of a parameter of an action or monitor, or of a field of
/// their records.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FieldInfo {
    /// Stable ID, e.g. `left-fit`.
    pub id: FieldId,

    #[cfg_attr(feature = "serde", serde(flatten))]
    pub info: Info,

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
    pub values: Vec<FieldValue>,
}

/// Value of a field of a [`Record`].
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FieldValue {
    pub id: FieldId,
    pub value: Value,
}

impl FieldInfo {
    /// Field without description and default.
    pub fn new(id: FieldId, label: impl Into<String>, kind: ValueKind) -> Self {
        Self { id, info: Info::new(label), kind, default: None }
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
        self.set(id, value);
        self
    }

    /// The value of the given field.
    pub fn get(&self, id: &FieldId) -> Option<&Value> {
        self.iter().find(|(i, _)| *i == id).map(|(_, v)| v)
    }

    /// Set the value of a field, replacing any previous one.
    pub fn set(&mut self, id: FieldId, value: Value) {
        match self.values.iter_mut().find(|v| v.id == id) {
            Some(field) => field.value = value,
            None => self.values.push(FieldValue { id, value }),
        }
    }

    /// All values, with the IDs of their fields.
    pub fn iter(&self) -> impl Iterator<Item = (&FieldId, &Value)> {
        self.values.iter().map(|v| (&v.id, &v.value))
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}


/// Check the given parameters and fill in defaults, in the order of their
/// descriptions. Fails with [`Error::InvalidParam`] if a parameter is unknown,
/// missing, or its value is not offered.
pub fn check_params(params: &[FieldInfo], given: Record) -> Result<Record, Error> {
    if let Some((id, _)) = given.iter().find(|(id, _)| !params.iter().any(|p| p.id == **id)) {
        return Err(Error::InvalidParam(id.clone()));
    }

    let mut checked = Record::new();

    for param in params {
        let value = match (given.get(&param.id), &param.default) {
            (Some(value), _) => value.clone(),
            (None, Some(default)) => default.clone(),
            (None, None) => return Err(Error::InvalidParam(param.id.clone())),
        };

        if !param.kind.accepts(&value) {
            return Err(Error::InvalidParam(param.id.clone()));
        }

        checked.set(param.id.clone(), value);
    }

    Ok(checked)
}


#[cfg(test)]
mod test {
    use super::*;

    fn param(id: &'static str, default: Option<Value>) -> FieldInfo {
        FieldInfo { default, ..FieldInfo::new(FieldId::from_static(id), id, ValueKind::Switch) }
    }

    fn id(name: &'static str) -> FieldId {
        FieldId::from_static(name)
    }

    #[test]
    fn test_resume() {
        let monitor = MonitorInfo {
            id: MonitorId::from_static("monitor"),
            info: Info::new("Monitor"),
            params: vec![param("on", Some(Value::Bool(false))), param("other", Some(Value::Bool(false)))],
            fields: vec![param("on", None), param("field", None)],
            recovery: None,
        };

        let given = Record::new().with(id("other"), Value::Bool(true));
        let last = Record::new().with(id("on"), Value::Bool(true)).with(id("field"), Value::Bool(true));

        let params = monitor.resume(given.clone(), &last);
        assert_eq!(params, given.clone().with(id("on"), Value::Bool(true)));
        assert!(check_params(&monitor.params, params).is_ok());

        assert_eq!(monitor.resume(given.clone(), &Record::new()), given);
    }

    #[test]
    fn test_record() {
        let mut record = Record::new().with(id("a"), Value::Bool(true));
        record.set(id("b"), Value::Int(1));
        record.set(id("a"), Value::Bool(false));

        assert_eq!(record.get(&FieldId::from_static("a")), Some(&Value::Bool(false)));
        assert_eq!(record.get(&FieldId::from_static("b")), Some(&Value::Int(1)));
        assert_eq!(record.get(&FieldId::from_static("c")), None);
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
