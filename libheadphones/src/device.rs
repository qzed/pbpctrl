//! Access to a connected device.

use std::any::Any;
use std::sync::Arc;

use tokio::sync::OnceCell;

use tokio_util::sync::CancellationToken;

use crate::action::{check_params, Record};
use crate::backend::{ChangeStream, DeviceOps, RecordStream};
use crate::description::Description;
use crate::info::Battery;
use crate::property::PropertyInfo;
use crate::value::Value;
use crate::{ActionId, Error, MonitorId, PropertyId};


/// A connected device. Cheap to clone, all clones access the same
/// connection.
#[derive(Clone)]
pub struct Device {
    inner: Arc<Inner>,
}

struct Inner {
    backend: &'static str,
    ops: Box<dyn DeviceOps>,
    description: OnceCell<Arc<Description>>,
}

impl Device {
    /// Create a device, for backends.
    pub fn new(backend: &'static str, ops: impl DeviceOps + 'static) -> Self {
        let inner = Inner {
            backend,
            ops: Box::new(ops),
            description: OnceCell::new(),
        };

        Self { inner: Arc::new(inner) }
    }

    /// Whether both access the same connection.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// ID of the backend used for this device, see
    /// [`Backend::id`](crate::Backend::id).
    pub fn backend(&self) -> &'static str {
        self.inner.backend
    }

    /// The service of the vendor crate, for features not covered here.
    /// Downcast it to the service type of the backend, e.g.
    /// `googlepixel::Service`.
    pub fn vendor(&self) -> &dyn Any {
        self.inner.ops.vendor()
    }

    /// What the device is and which properties it has. Determined once, which
    /// may take a moment, e.g. to check which settings the device supports.
    pub async fn describe(&self) -> Result<Arc<Description>, Error> {
        let description = self.inner.description
            .get_or_try_init(|| async { self.inner.ops.describe().await.map(Arc::new) })
            .await?;

        Ok(description.clone())
    }

    /// Description of the property with the given ID.
    pub async fn property(&self, id: &PropertyId) -> Result<PropertyInfo, Error> {
        let description = self.describe().await?;
        property(&description, id).cloned()
    }

    /// Read a property. Fails with [`Error::NotReadable`] if its changes are
    /// only reported, see [`Access::read`](crate::Access::read).
    pub async fn get(&self, id: &PropertyId) -> Result<Value, Error> {
        let description = self.describe().await?;
        let property = property(&description, id)?;

        if !property.access.read {
            return Err(Error::NotReadable(property.id.clone()));
        }

        self.inner.ops.get(property).await
    }

    /// Read several properties, e.g. all of them, and return their values in
    /// the given order. Faster than reading them one by one if the device
    /// stores some of them together. Each value fails on its own, e.g. with
    /// [`Error::UnknownProperty`].
    pub async fn get_many(&self, ids: &[PropertyId]) -> Result<Vec<Result<Value, Error>>, Error> {
        let description = self.describe().await?;

        let checked: Vec<_> = ids.iter()
            .map(|id| {
                let property = property(&description, id)?;

                if property.access.read {
                    Ok(property)
                } else {
                    Err(Error::NotReadable(property.id.clone()))
                }
            })
            .collect();

        let readable: Vec<_> = checked.iter().filter_map(|p| p.as_ref().ok().copied()).collect();
        let mut values = self.inner.ops.get_many(&readable).await.into_iter();

        let values = checked.into_iter()
            .map(|property| match property {
                Ok(_) => values.next().unwrap_or(Err(Error::Unavailable)),
                Err(err) => Err(err),
            })
            .collect();

        Ok(values)
    }

    /// Change a setting. Only accepts the values offered by the vendor, see
    /// [`PropertyInfo::kind`], except read-only choices. Fails with
    /// [`Error::InvalidValue`] otherwise, and with [`Error::ReadOnly`] for
    /// states.
    ///
    /// Fails with [`Error::Blocked`] if the setting cannot be changed right
    /// now, see [`PropertyInfo::writable_when`]. If that depends on something,
    /// this reads it first. [`Store::set`](crate::Store::set) uses the values
    /// it holds instead.
    pub async fn set(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let property = accepting(&description, id, &value)?;

        if let Some(reason) = self.blocked(property).await? {
            return Err(Error::Blocked { id: id.clone(), reason });
        }

        self.inner.ops.set(property, value).await
    }

    /// Same as [`Self::set`], without checking whether the setting can be
    /// changed right now.
    pub(crate) async fn set_unblocked(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let property = accepting(&description, id, &value)?;
        self.inner.ops.set(property, value).await
    }

    /// Why a setting cannot be changed right now, given the current state of
    /// the device. `None` if it can be, or if that cannot be told.
    async fn blocked(&self, property: &PropertyInfo) -> Result<Option<String>, Error> {
        let Some(required) = &property.writable_when else {
            return Ok(None);
        };

        // Leave it to the device if something cannot be read.
        fn known<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
            match result {
                Ok(value) => Ok(Some(value)),
                Err(err) if err.is_connection_lost() => Err(err),
                Err(_) => Ok(None),
            }
        }

        let ids: Vec<_> = required.condition.properties().into_iter().cloned().collect();
        let values = self.get_many(&ids).await?.into_iter()
            .map(known)
            .collect::<Result<Vec<_>, _>>()?;

        let battery = if required.condition.depends_on_battery() {
            known(self.battery().await)?
        } else {
            None
        };

        let current = |id: &PropertyId| values[ids.iter().position(|i| i == id)?].clone();
        Ok(property.blocked_by(&current, battery.as_ref()).map(Into::into))
    }

    /// Current battery levels. Fails with [`Error::Unsupported`] if the
    /// device does not report them.
    pub async fn battery(&self) -> Result<Battery, Error> {
        self.inner.ops.battery().await
    }

    /// Details about the device, e.g. firmware versions and serial numbers,
    /// with the fields of [`Description::details`] the device provides.
    /// Fails with [`Error::Unsupported`] if it has none.
    pub async fn details(&self) -> Result<Record, Error> {
        if self.describe().await?.details.is_empty() {
            return Err(Error::Unsupported);
        }

        self.inner.ops.details().await
    }

    /// Apply a value without storing it, e.g. gains of the custom EQ while the
    /// user moves a slider. Fails with [`Error::Unsupported`] if the property
    /// does not support this, see [`Access::preview`](crate::Access::preview).
    /// Otherwise, works as [`Device::set`], but does not check whether the
    /// setting can be changed right now.
    ///
    /// The value may be lost when changing other settings, so store it with
    /// [`Device::set`] in the end.
    pub async fn preview(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let property = accepting(&description, id, &value)?;

        if !property.access.preview {
            return Err(Error::Unsupported);
        }

        self.inner.ops.preview(property, value).await
    }

    /// Changes reported by the device, e.g. of properties with
    /// [`Access::notify`](crate::Access::notify) and battery levels. Ends
    /// with an error when the device stops reporting, usually
    /// [`Error::ConnectionLost`]. Each call creates a separate stream. Fails
    /// with [`Error::Unsupported`] if the device does not report any changes.
    pub async fn changes(&self) -> Result<ChangeStream, Error> {
        let description = self.describe().await?;
        self.inner.ops.changes(description).await
    }

    /// Change a setting to a value that is not necessarily offered by the
    /// vendor, e.g. a level the app does not offer. The value must still
    /// have the right type, and the vendor crate may still reject it. Also
    /// does not check whether the setting can be changed right now. States
    /// cannot be changed this way either.
    pub async fn set_unchecked(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let property = writable(&description, id)?;
        self.inner.ops.set(property, value).await
    }

    /// Run an action, e.g. skip to the next track or test the fit of the
    /// eartips, and return its result, which is empty if the action has none.
    ///
    /// Parameters not given take their default. Fails with
    /// [`Error::InvalidParam`] if a parameter is unknown, missing, or its
    /// value is not offered.
    ///
    /// Cancelling `stop` stops the action: it then restores the normal
    /// operation of the device and fails with [`Error::Cancelled`].
    pub async fn run(&self, id: &ActionId, params: Record, stop: CancellationToken) -> Result<Record, Error> {
        let description = self.describe().await?;
        let action = description.action(id).ok_or_else(|| Error::UnknownAction(id.clone()))?;
        let params = check_params(&action.params, params)?;

        self.inner.ops.run(action, params, stop).await
    }

    /// Start monitoring, e.g. head gestures, and return the reported records.
    ///
    /// Parameters work as for [`Device::run`]. Cancelling `stop` stops
    /// monitoring: the stream then ends once the normal operation of the
    /// device has been restored, or with an error if that failed. It also
    /// ends with an error if the device stops reporting, e.g. because the
    /// connection has been lost.
    pub async fn monitor(&self, id: &MonitorId, params: Record, stop: CancellationToken) -> Result<RecordStream, Error> {
        let description = self.describe().await?;
        let monitor = description.monitor(id).ok_or_else(|| Error::UnknownMonitor(id.clone()))?;
        let params = check_params(&monitor.params, params)?;

        self.inner.ops.monitor(monitor, params, stop).await
    }
}


/// The property with the given ID.
fn property<'a>(description: &'a Description, id: &PropertyId) -> Result<&'a PropertyInfo, Error> {
    description.property(id).ok_or_else(|| Error::UnknownProperty(id.clone()))
}

/// The property with the given ID, if it can be changed.
fn writable<'a>(description: &'a Description, id: &PropertyId) -> Result<&'a PropertyInfo, Error> {
    let property = property(description, id)?;

    if property.access.write {
        Ok(property)
    } else {
        Err(Error::ReadOnly(property.id.clone()))
    }
}

/// The property with the given ID, if it can be changed to the given value.
fn accepting<'a>(description: &'a Description, id: &PropertyId, value: &Value) -> Result<&'a PropertyInfo, Error> {
    let property = writable(description, id)?;

    if property.kind.accepts(value) {
        Ok(property)
    } else {
        Err(Error::InvalidValue)
    }
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("backend", &self.inner.backend)
            .finish_non_exhaustive()
    }
}


#[cfg(test)]
mod test {
    use futures::future::BoxFuture;

    use crate::condition::{Condition, Requirement};
    use crate::info::Info;
    use crate::property::Access;
    use crate::value::ValueKind;
    use crate::{Description, Model};

    use super::*;

    #[test]
    fn test_send() {
        fn check<T: Send + Sync>() {}
        check::<Device>();
    }

    /// Device with switches that are on, failing for `broken`.
    struct Fake;

    impl DeviceOps for Fake {
        fn vendor(&self) -> &dyn Any {
            &()
        }

        fn describe(&self) -> BoxFuture<'_, Result<Description, Error>> {
            let property = |id, access| {
                PropertyInfo::new(PropertyId::from_static(id), Info::new(id), ValueKind::Switch, access)
            };

            // Can only be changed while the other property has the given value.
            let requires = |id, other, value| PropertyInfo {
                writable_when: Some(Requirement {
                    condition: Condition::is(PropertyId::from_static(other), Value::Bool(value)),
                    reason: "Not right now.".into(),
                }),
                ..property(id, Access::SETTING.preview(true))
            };

            let description = Description {
                vendor: "test".into(),
                model: Model::Known("test".into()),
                form_factor: None,
                properties: vec![
                    property("on", Access::SETTING),
                    property("broken", Access::SETTING),
                    property("reported", Access { read: false, ..Access::STATE.notify(true) }),
                    requires("while-on", "on", true),
                    requires("while-off", "on", false),
                    requires("unclear", "broken", false),
                ],
                actions: Vec::new(),
                monitors: Vec::new(),
                details: Vec::new(),
                groups: Vec::new(),
            };

            Box::pin(async { Ok(description) })
        }

        fn get<'a>(&'a self, property: &'a PropertyInfo) -> BoxFuture<'a, Result<Value, Error>> {
            Box::pin(async move {
                match property.id.as_str() {
                    "broken" => Err(Error::NoResponse),
                    _ => Ok(Value::Bool(true)),
                }
            })
        }

        fn set<'a>(&'a self, _property: &'a PropertyInfo, _value: Value) -> BoxFuture<'a, Result<(), Error>> {
            Box::pin(async { Ok(()) })
        }

        fn preview<'a>(&'a self, _property: &'a PropertyInfo, _value: Value) -> BoxFuture<'a, Result<(), Error>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn test_get_many() {
        let device = Device::new("test", Fake);

        let ids = ["reported", "on", "unknown", "broken", "on"].map(PropertyId::from_static);
        let values = device.get_many(&ids).await.unwrap();

        // Values are in the given order, and fail on their own.
        assert!(matches!(values[0], Err(Error::NotReadable(_))));
        assert!(matches!(values[1], Ok(Value::Bool(true))));
        assert!(matches!(values[2], Err(Error::UnknownProperty(_))));
        assert!(matches!(values[3], Err(Error::NoResponse)));
        assert!(matches!(values[4], Ok(Value::Bool(true))));
        assert_eq!(values.len(), 5);

        assert!(matches!(device.get(&ids[0]).await, Err(Error::NotReadable(_))));
        assert!(matches!(device.set(&ids[0], Value::Bool(true)).await, Err(Error::ReadOnly(_))));
        assert!(matches!(device.preview(&ids[1], Value::Bool(true)).await, Err(Error::Unsupported)));
    }

    /// Settings that cannot be changed right now are refused.
    #[tokio::test]
    async fn test_blocked() {
        let device = Device::new("test", Fake);
        let on = || Value::Bool(true);

        device.set(&PropertyId::from_static("while-on"), on()).await.unwrap();

        let id = PropertyId::from_static("while-off");
        let err = device.set(&id, on()).await.unwrap_err();
        assert!(matches!(err, Error::Blocked { id: i, reason } if i == id && reason == "Not right now."));
        device.set_unchecked(&id, on()).await.unwrap();
        device.preview(&id, on()).await.unwrap();

        // Left to the device if this cannot be told.
        device.set(&PropertyId::from_static("unclear"), on()).await.unwrap();
    }
}
