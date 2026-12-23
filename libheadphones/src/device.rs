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
    /// Does not check [`PropertyInfo::writable_when`], which would take
    /// reading the current values. The device rejects the change instead, or
    /// does not apply it. [`Store::set`](crate::Store::set) checks it against
    /// the values it holds.
    pub async fn set(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let description = self.describe().await?;
        let property = writable(&description, id)?;

        if !property.kind.accepts(&value) {
            return Err(Error::InvalidValue);
        }

        self.inner.ops.set(property, value).await
    }

    /// Current battery levels. Fails with [`Error::Unsupported`] if the
    /// device does not report them, see [`Features::battery`].
    ///
    /// [`Features::battery`]: crate::Features::battery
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

    /// Gains of the stored custom EQ in dB, one for each band of
    /// [`EqualizerInfo::bands`]. Fails with [`Error::Unsupported`] if the
    /// device has no custom EQ, see [`Features::equalizer`]. The gains only
    /// apply while the custom EQ is selected, see
    /// [`EqualizerInfo::selected_by`].
    ///
    /// [`EqualizerInfo::bands`]: crate::EqualizerInfo::bands
    /// [`EqualizerInfo::selected_by`]: crate::EqualizerInfo::selected_by
    /// [`Features::equalizer`]: crate::Features::equalizer
    pub async fn equalizer(&self) -> Result<Vec<f32>, Error> {
        self.describe().await?.features.equalizer.as_ref().ok_or(Error::Unsupported)?;
        self.inner.ops.equalizer().await
    }

    /// Store the gains of the custom EQ, one for each band of
    /// [`EqualizerInfo::bands`], and select it where needed. Only accepts
    /// gains offered by the vendor, see [`EqualizerInfo::accepts`]. Fails
    /// with [`Error::InvalidValue`] otherwise.
    ///
    /// [`EqualizerInfo::bands`]: crate::EqualizerInfo::bands
    /// [`EqualizerInfo::accepts`]: crate::EqualizerInfo::accepts
    pub async fn set_equalizer(&self, gains: &[f32]) -> Result<(), Error> {
        self.check_gains(gains).await?;
        self.inner.ops.set_equalizer(gains).await
    }

    /// Apply gains of the custom EQ without storing them, e.g. while the
    /// user moves a slider. Only available if
    /// [`EqualizerInfo::preview`] is set. The vendor crate may have further
    /// requirements, e.g. that the custom EQ is selected.
    ///
    /// [`EqualizerInfo::preview`]: crate::EqualizerInfo::preview
    pub async fn preview_equalizer(&self, gains: &[f32]) -> Result<(), Error> {
        self.check_gains(gains).await?;
        self.inner.ops.preview_equalizer(gains).await
    }

    async fn check_gains(&self, gains: &[f32]) -> Result<(), Error> {
        let description = self.describe().await?;
        let info = description.features.equalizer.as_ref().ok_or(Error::Unsupported)?;

        if info.accepts(gains) {
            Ok(())
        } else {
            Err(Error::InvalidValue)
        }
    }

    /// Changes reported by the device, e.g. of properties with
    /// [`Access::notify`](crate::Access::notify) and battery levels. Ends
    /// with an error when the device stops reporting, usually
    /// [`Error::ConnectionLost`]. Each call creates a separate stream.
    pub async fn changes(&self) -> Result<ChangeStream, Error> {
        let description = self.describe().await?;
        self.inner.ops.changes(description).await
    }

    /// Change a setting to a value that is not necessarily offered by the
    /// vendor, e.g. a level the app does not offer. The value must still
    /// have the right type, and the vendor crate may still reject it. States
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
            let property = |id, access| PropertyInfo {
                id: PropertyId::from_static(id),
                label: id.into(),
                description: None,
                group: None,
                kind: ValueKind::Switch,
                access,
                disconnects: false,
                advanced: false,
                writable_when: None,
            };

            let description = Description {
                vendor: "test".into(),
                model: Model::Known("test".into()),
                form_factor: None,
                features: Default::default(),
                properties: vec![
                    property("on", Access::SETTING),
                    property("broken", Access::SETTING),
                    property("reported", Access { read: false, write: false, notify: true }),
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
    }
}
