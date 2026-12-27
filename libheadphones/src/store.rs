//! Last known values of a device, kept up to date while connected.
//!
//! A [`Store`] holds the value of each property that can be read or is
//! reported by the device, its battery levels, and whether it is connected.
//! [`Store::sync`] reads the current values and applies the changes the
//! device reports until the connection is lost. The values are kept after
//! that, so that after connecting again, [`Store::sync`] only reports what
//! has changed in the meantime.
//!
//! Devices do not report all changes, e.g. of settings changed via another
//! connected app. [`Store::refresh`] reads all values again, e.g. when a user
//! interface is opened.
//!
//! Each value can be watched on its own, e.g. by a part of a user
//! interface, via [`Store::watch`]. A watch starts with the current value,
//! so that nothing is missed between reading and watching.
//! [`Store::changes`] reports all changes in one stream.
//!
//! Some settings can only be changed under some condition, see
//! [`PropertyInfo::writable_when`]. [`Store::blocked`] tells whether that
//! holds for the current values, e.g. to disable a control, and
//! [`Store::watch_blocked`] watches it. Others are only of use under some
//! condition, e.g. to hide a control otherwise, see [`Store::is_relevant`].

use std::sync::{Arc, Mutex};

use futures::{Stream, StreamExt};
use tokio::sync::{broadcast, watch};

use crate::change::Change;
use crate::condition::Condition;
use crate::description::Description;
use crate::device::Device;
use crate::info::{Battery, Info, Part};
use crate::property::PropertyInfo;
use crate::value::Value;
use crate::{Error, PropertyId};


/// Changes not yet received by the slowest receiver of
/// [`Store::changes`] before older ones are dropped.
const CHANGES_CAPACITY: usize = 256;


/// Last known values of a device. Cheap to clone, all clones share the same
/// values.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    description: Arc<Description>,
    values: Vec<Slot>,
    battery: watch::Sender<Option<Battery>>,

    /// Same as [`Slot::version`], for the battery levels.
    battery_version: Mutex<u64>,

    connected: watch::Sender<bool>,
    available: watch::Sender<Vec<Part>>,
    changes: broadcast::Sender<Change>,
}

struct Slot {
    info: PropertyInfo,
    value: watch::Sender<Option<Value>>,

    /// Why the property cannot be changed right now, if it is a setting.
    blocked: watch::Sender<Option<String>>,

    /// Counts how often the value has been set or reported, to notice when a
    /// value that is being read is outdated. Locked while updating the value.
    version: Mutex<u64>,

    /// Held while changing the setting, so that this is done one at a time.
    setting: Arc<tokio::sync::Mutex<()>>,
}

impl Store {
    /// An empty store for a device with the given description. All values
    /// are unknown until [`Self::sync`] reads them.
    pub fn new(description: Arc<Description>) -> Self {
        let values = description.properties.iter()
            .filter(|p| p.access.read || p.access.notify)
            .map(|p| Slot {
                info: p.clone(),
                value: watch::Sender::new(None),
                blocked: watch::Sender::new(None),
                version: Mutex::new(0),
                setting: Default::default(),
            })
            .collect();

        let inner = Inner {
            description,
            values,
            battery: watch::Sender::new(None),
            battery_version: Mutex::new(0),
            connected: watch::Sender::new(false),
            available: watch::Sender::new(Vec::new()),
            changes: broadcast::Sender::new(CHANGES_CAPACITY),
        };

        Self { inner: Arc::new(inner) }
    }

    /// An empty store for the given device, see [`Self::new`].
    pub async fn for_device(device: &Device) -> Result<Self, Error> {
        Ok(Self::new(device.describe().await?))
    }

    /// The description of the device.
    pub fn description(&self) -> &Arc<Description> {
        &self.inner.description
    }

    /// The properties held by the store: those that can be read or are
    /// reported by the device.
    pub fn properties(&self) -> impl Iterator<Item = &PropertyInfo> {
        self.inner.values.iter().map(|s| &s.info)
    }

    /// Last known value of a property. `None` if it is not known or not
    /// available, e.g. while a bud is in the case, or if the store does not
    /// hold the property.
    pub fn get(&self, id: &PropertyId) -> Option<Value> {
        self.slot(id)?.value.borrow().clone()
    }

    /// Last known values of all properties held by the store, in the order of
    /// the description.
    pub fn values(&self) -> impl Iterator<Item = (&PropertyInfo, Option<Value>)> {
        self.inner.values.iter().map(|s| (&s.info, s.value.borrow().clone()))
    }

    /// Watch the value of a property, starting with the last known one.
    /// `None` if the store does not hold the property.
    ///
    /// Properties that the device does not report changes of, see
    /// [`Access::notify`](crate::Access::notify), are only updated when
    /// syncing starts, when they are set via [`Self::set`], and by
    /// [`Self::refresh`]. Those that are only reported are not known until the
    /// device does so, also after connecting again.
    pub fn watch(&self, id: &PropertyId) -> Option<watch::Receiver<Option<Value>>> {
        Some(self.slot(id)?.value.subscribe())
    }

    /// Why a setting cannot be changed right now, given the last known
    /// values and battery levels, see [`PropertyInfo::writable_when`]. `None`
    /// if it can be changed, or if what it depends on is not known.
    pub fn blocked(&self, id: &PropertyId) -> Option<String> {
        let property = self.inner.description.property(id)?;
        self.blocked_by(property)
    }

    fn blocked_by(&self, property: &PropertyInfo) -> Option<String> {
        property.blocked_by(&|id| self.get(id), self.battery().as_ref()).map(Into::into)
    }

    /// Whether something in the description, e.g. a property or action, is of
    /// use given the last known values and battery levels, see
    /// [`Info::relevant_when`]. Check again when these have changed.
    pub fn is_relevant(&self, info: &Info) -> bool {
        info.is_relevant(&|id| self.get(id), self.battery().as_ref())
    }

    /// Watch why a setting cannot be changed right now, starting with the
    /// current reason, see [`Self::blocked`]. `None` if the store does not
    /// hold the property.
    pub fn watch_blocked(&self, id: &PropertyId) -> Option<watch::Receiver<Option<String>>> {
        Some(self.slot(id)?.blocked.subscribe())
    }

    /// Last known battery levels, if the device has a battery.
    pub fn battery(&self) -> Option<Battery> {
        self.inner.battery.borrow().clone()
    }

    /// Watch the battery levels, starting with the last known ones.
    pub fn watch_battery(&self) -> watch::Receiver<Option<Battery>> {
        self.inner.battery.subscribe()
    }

    /// The parts of the device that can be reached right now, e.g. both buds
    /// and the case, or one bud and the case while the other is in the closed
    /// case. Empty while not connected. See [`Battery::is_available`].
    pub fn available(&self) -> Vec<Part> {
        self.inner.available.borrow().clone()
    }

    /// Watch the parts that can be reached right now, starting with the
    /// current ones, see [`Self::available`].
    pub fn watch_available(&self) -> watch::Receiver<Vec<Part>> {
        self.inner.available.subscribe()
    }

    /// Whether the store is in sync with the device: the current values have
    /// been read and changes are applied.
    pub fn is_connected(&self) -> bool {
        *self.inner.connected.borrow()
    }

    /// Watch whether the store is in sync with the device, see
    /// [`Self::is_connected`].
    pub fn watch_connected(&self) -> watch::Receiver<bool> {
        self.inner.connected.subscribe()
    }

    /// Changes of the values from now on, including those found when
    /// [`Self::sync`] reads the current values. Values that did not change
    /// are not reported.
    ///
    /// Changes are dropped if the stream is not read for a long time, which
    /// is reported as [`Change::Missed`]. The values held by the store are
    /// not affected by this.
    pub fn changes(&self) -> impl Stream<Item = Change> + Send + Unpin + use<> {
        let receiver = self.inner.changes.subscribe();

        let changes = futures::stream::unfold(receiver, |mut receiver| async move {
            match receiver.recv().await {
                Ok(change) => Some((change, receiver)),
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::debug!("dropped {n} changes that were not read in time");
                    Some((Change::Missed, receiver))
                },
                Err(broadcast::error::RecvError::Closed) => None,
            }
        });

        Box::pin(changes)
    }

    /// Keep the values in sync with the device until the connection is lost
    /// or the device stops reporting changes. Returns the error that ended
    /// syncing, usually [`Error::ConnectionLost`]. The values are kept
    /// afterwards, to be updated when syncing with the device again after
    /// connecting. Failing to read some of them does not end syncing.
    ///
    /// The device must be the one the description is from. Only sync with one
    /// connection at a time.
    ///
    /// Can be aborted by dropping the future. As this updates
    /// [`Self::watch_connected`], do not hold a borrowed value of that while
    /// doing so, including the one returned by [`watch::Receiver::wait_for`].
    pub async fn sync(&self, device: &Device) -> Error {
        // Also when aborted, e.g. because the driver has completed first.
        let _guard = DisconnectGuard(self);

        match self.sync_inner(device).await {
            Ok(()) => Error::ConnectionLost(None),
            Err(err) => err,
        }
    }

    async fn sync_inner(&self, device: &Device) -> Result<(), Error> {
        let description = &self.inner.description;

        // These are only reported when they change, which may have happened
        // since the last connection.
        for slot in self.inner.values.iter().filter(|s| !s.info.access.read) {
            self.update(&slot.info.id, None);
        }

        // Subscribe first, so that no change is missed.
        let mut changes = if description.features.changes {
            Some(device.changes().await?)
        } else {
            None
        };

        self.read_all(device).await?;

        self.inner.connected.send_replace(true);
        self.update_available();

        let Some(changes) = &mut changes else {
            // Nothing to keep in sync, wait until the connection is lost.
            return std::future::pending().await;
        };

        while let Some(change) = changes.next().await {
            match change? {
                Change::Property { id, value } => self.update(&id, value),
                Change::Battery(battery) => self.update_battery(battery),
                Change::Missed => self.read_all(device).await?,
            }
        }

        Ok(())
    }

    /// Read all values and the battery levels again, e.g. as settings may have
    /// been changed via another connected app, which devices do not always
    /// report, see [`Access::notify`](crate::Access::notify). Values that the
    /// device does not send in time stay as they are.
    ///
    /// Reads many values, so only do this when they are of interest, e.g.
    /// when a user interface is opened. Settings can be changed meanwhile.
    pub async fn refresh(&self, device: &Device) -> Result<(), Error> {
        self.read_all(device).await
    }

    /// Change a setting, see [`Device::set`], and update its value in the
    /// store, and the ones of properties that may change along with it, see
    /// [`PropertyInfo::affects`]. Fails with [`Error::Blocked`] without
    /// changing it if it cannot be changed right now, see [`Self::blocked`].
    ///
    /// Changes of the same setting are made one after the other. Dropping the
    /// future while waiting for an earlier one discards the change. After
    /// that, the change is completed in the background, so that the store
    /// matches the device. Has to be called from a Tokio runtime.
    pub async fn set(&self, device: &Device, id: &PropertyId, value: Value) -> Result<(), Error> {
        let guard = match self.slot(id) {
            Some(slot) => Some(slot.setting.clone().lock_owned().await),
            None => None,
        };

        if let Some(reason) = self.blocked(id) {
            return Err(Error::Blocked { id: id.clone(), reason });
        }

        let task = tokio::spawn({
            let (store, device, id) = (self.clone(), device.clone(), id.clone());

            async move {
                let (result, outdated) = store.apply_setting(&device, &id, value).await;
                drop(guard);

                // The result is known already, so only log errors.
                if !outdated.is_empty() && let Err(err) = store.read(&device, &outdated).await {
                    tracing::debug!("failed to read properties after changing {id}: {err}");
                }

                result
            }
        });

        task.await.unwrap_or_else(|err| match err.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // The runtime is shutting down.
            Err(_) => Err(Error::Cancelled),
        })
    }

    /// Change a setting on the device, and update its value if this succeeds.
    /// Also returns the IDs of the properties that have to be read again.
    async fn apply_setting(
        &self,
        device: &Device,
        id: &PropertyId,
        value: Value,
    ) -> (Result<(), Error>, Vec<PropertyId>) {
        let result = device.set(id, value.clone()).await;

        match &result {
            Ok(()) => self.update(id, Some(value)),

            // Nothing has been changed, or everything is read again once
            // connected.
            Err(
                Error::ConnectionLost(_)
                | Error::InvalidValue
                | Error::ReadOnly(_)
                | Error::UnknownProperty(_)
                | Error::Unsupported
            ) => return (result, Vec::new()),

            // The device may have changed it nevertheless.
            Err(_) => {},
        }

        let affects = self.inner.description.property(id).map(|p| p.affects.as_slice()).unwrap_or_default();
        let outdated = self.readable(|p| affects.contains(&p.id) || (result.is_err() && p.id == *id));

        // What is being read right now may be from before the change.
        for slot in outdated.iter().filter_map(|id| self.slot(id)) {
            *slot.version.lock().unwrap() += 1;
        }

        (result, outdated)
    }

    /// Read all values and the battery levels. Only fails if the connection is
    /// lost.
    async fn read_all(&self, device: &Device) -> Result<(), Error> {
        self.read(device, &self.readable(|_| true)).await?;

        if self.inner.description.features.battery {
            self.read_battery(device).await?;
        }

        Ok(())
    }

    /// Read the battery levels, unless they are reported in the meantime. Only
    /// fails if the connection is lost.
    async fn read_battery(&self, device: &Device) -> Result<(), Error> {
        let before = *self.inner.battery_version.lock().unwrap();

        match device.battery().await {
            Ok(battery) => {
                let version = self.inner.battery_version.lock().unwrap();
                if *version == before {
                    self.apply_battery(battery);
                }
            },
            Err(err) if err.is_connection_lost() => return Err(err),
            Err(err) => tracing::warn!("failed to read battery levels: {err}"),
        }

        Ok(())
    }

    /// IDs of the matching properties that can be read.
    fn readable(&self, filter: impl Fn(&PropertyInfo) -> bool) -> Vec<PropertyId> {
        self.properties().filter(|p| p.access.read && filter(p)).map(|p| p.id.clone()).collect()
    }

    /// Read the given properties and update their values, except for those
    /// that are set or reported in the meantime. Those that the device does
    /// not send in time are kept, others that cannot be read are not known.
    /// Fails if the connection is lost.
    async fn read(&self, device: &Device, ids: &[PropertyId]) -> Result<(), Error> {
        let slots: Vec<_> = ids.iter()
            .filter_map(|id| self.slot(id))
            .map(|slot| (slot, *slot.version.lock().unwrap()))
            .collect();

        let values = device.get_many(ids).await?;

        for ((slot, before), value) in slots.into_iter().zip(values) {
            let value = match value {
                Ok(value) => Some(value),
                Err(err) if err.is_connection_lost() => return Err(err),
                Err(err) => {
                    tracing::debug!("failed to read {}: {err}", slot.info.id);

                    if matches!(err, Error::NoResponse) {
                        continue;
                    }
                    None
                },
            };

            let version = slot.version.lock().unwrap();
            if *version == before {
                self.apply(slot, value);
            }
        }

        Ok(())
    }

    fn slot(&self, id: &PropertyId) -> Option<&Slot> {
        self.inner.values.iter().find(|s| s.info.id == *id)
    }

    /// Update a value that has been set or reported.
    fn update(&self, id: &PropertyId, value: Option<Value>) {
        if let Some(slot) = self.slot(id) {
            let mut version = slot.version.lock().unwrap();
            *version += 1;
            self.apply(slot, value);
        }
    }

    /// Update a value, and report it if it has changed. The version must be
    /// locked.
    fn apply(&self, slot: &Slot, value: Option<Value>) {
        let id = &slot.info.id;

        let changed = slot.value.send_if_modified(|old| {
            let changed = *old != value;
            if changed {
                old.clone_from(&value);
            }
            changed
        });

        if !changed {
            return;
        }

        self.update_blocked(|condition| condition.depends_on(id));
        let _ = self.inner.changes.send(Change::Property { id: id.clone(), value });
    }

    /// Update whether settings can be changed, for those with a matching
    /// condition.
    fn update_blocked(&self, filter: impl Fn(&Condition) -> bool) {
        let dependent = self.inner.values.iter()
            .filter(|s| s.info.writable_when.as_ref().is_some_and(|r| filter(&r.condition)));

        for slot in dependent {
            let blocked = self.blocked_by(&slot.info);
            slot.blocked.send_if_modified(|old| {
                let changed = *old != blocked;
                if changed {
                    old.clone_from(&blocked);
                }
                changed
            });
        }
    }

    /// Update battery levels that have been reported.
    fn update_battery(&self, battery: Battery) {
        let mut version = self.inner.battery_version.lock().unwrap();
        *version += 1;
        self.apply_battery(battery);
    }

    /// Update the battery levels, and report them if they have changed. The
    /// version must be locked.
    fn apply_battery(&self, battery: Battery) {
        let changed = self.inner.battery.send_if_modified(|old| {
            let changed = old.as_ref() != Some(&battery);
            if changed {
                *old = Some(battery.clone());
            }
            changed
        });

        if changed {
            self.update_available();
            self.update_blocked(Condition::depends_on_battery);
            let _ = self.inner.changes.send(Change::Battery(battery));
        }
    }

    /// Update the available parts from the connection and battery levels.
    fn update_available(&self) {
        let available = match (self.is_connected(), &*self.inner.battery.borrow()) {
            (true, Some(battery)) => battery.available().collect(),
            _ => Vec::new(),
        };

        self.inner.available.send_if_modified(|old| {
            let changed = *old != available;
            if changed {
                *old = available;
            }
            changed
        });
    }
}

/// Marks the store as not connected on drop.
struct DisconnectGuard<'a>(&'a Store);

impl Drop for DisconnectGuard<'_> {
    fn drop(&mut self) {
        self.0.inner.connected.send_replace(false);
        self.0.update_available();
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("description", &self.inner.description)
            .field("values", &self.values().collect::<Vec<_>>())
            .field("battery", &self.battery())
            .field("connected", &self.is_connected())
            .finish()
    }
}


#[cfg(test)]
mod test {
    use std::any::Any;
    use std::time::Duration;

    use futures::channel::mpsc;
    use futures::future::BoxFuture;

    use crate::backend::{ChangeStream, DeviceOps};
    use crate::description::Features;
    use crate::condition::Requirement;
    use crate::property::Access;
    use crate::value::ValueKind;
    use crate::Model;

    use super::*;

    #[test]
    fn test_send() {
        fn check<T: Send + Sync>() {}
        check::<Store>();
    }

    /// Device reporting the changes sent via `changes`.
    #[derive(Default)]
    struct Fake {
        on: Mutex<bool>,

        /// Time until values that have been read arrive.
        delay: Mutex<Duration>,

        /// Time it takes to change a setting, and whether the device does not
        /// respond after that.
        set_delay: Mutex<Duration>,
        set_fails: Mutex<bool>,

        /// Whether the device does not respond when reading `copy` and the
        /// battery levels.
        silent: Mutex<bool>,

        battery: Option<Battery>,
        changes: Mutex<Option<mpsc::UnboundedReceiver<Result<Change, Error>>>>,
    }

    impl DeviceOps for Arc<Fake> {
        fn vendor(&self) -> &dyn Any {
            &()
        }

        fn describe(&self) -> BoxFuture<'_, Result<Description, Error>> {
            let property = |id, access| {
                PropertyInfo::new(PropertyId::from_static(id), Info::new(id), ValueKind::Switch, access)
            };

            let description = Description {
                vendor: "test".into(),
                model: Model::Known("test".into()),
                form_factor: None,
                features: Features { changes: true, battery: self.battery.is_some() },
                properties: vec![
                    PropertyInfo {
                        affects: vec![PropertyId::from_static("copy")],
                        ..property("on", Access::SETTING.notify(true))
                    },
                    property("copy", Access::STATE),
                    property("broken", Access::SETTING),
                    property("reported", Access { read: false, ..Access::STATE.notify(true) }),
                    property("write-only", Access { read: false, ..Access::SETTING }),
                    PropertyInfo {
                        writable_when: Some(Requirement {
                            condition: Condition::is(PropertyId::from_static("on"), Value::Bool(true)),
                            reason: "Only while on.".into(),
                        }),
                        ..property("level", Access { read: false, ..Access::SETTING.notify(true) })
                    },
                    PropertyInfo {
                        writable_when: Some(Requirement {
                            condition: Condition::both_buds(),
                            reason: "Needs both earbuds.".into(),
                        }),
                        ..property("both", Access { read: false, ..Access::SETTING.notify(true) })
                    },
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
                let value = Value::Bool(*self.on.lock().unwrap());

                let delay = *self.delay.lock().unwrap();
                tokio::time::sleep(delay).await;

                match property.id.as_str() {
                    "broken" => Err(Error::Unavailable),
                    "copy" if *self.silent.lock().unwrap() => Err(Error::NoResponse),
                    _ => Ok(value),
                }
            })
        }

        fn set<'a>(&'a self, _property: &'a PropertyInfo, value: Value) -> BoxFuture<'a, Result<(), Error>> {
            Box::pin(async move {
                *self.on.lock().unwrap() = value == Value::Bool(true);

                let delay = *self.set_delay.lock().unwrap();
                tokio::time::sleep(delay).await;

                if *self.set_fails.lock().unwrap() { Err(Error::NoResponse) } else { Ok(()) }
            })
        }

        fn battery(&self) -> BoxFuture<'_, Result<Battery, Error>> {
            let battery = match *self.silent.lock().unwrap() {
                true => Err(Error::NoResponse),
                false => self.battery.clone().ok_or(Error::Unsupported),
            };
            Box::pin(async { battery })
        }

        fn changes(&self, _description: Arc<Description>) -> BoxFuture<'_, Result<ChangeStream, Error>> {
            let changes = self.changes.lock().unwrap().take().expect("subscribed twice");
            Box::pin(async { Ok(changes.boxed()) })
        }
    }

    fn id(id: &'static str) -> PropertyId {
        PropertyId::from_static(id)
    }

    fn property(id: &'static str, value: Option<bool>) -> Change {
        Change::Property { id: self::id(id), value: value.map(Value::Bool) }
    }

    /// Connect the fake device again, returning the sender of its changes.
    fn connect(fake: &Fake) -> mpsc::UnboundedSender<Result<Change, Error>> {
        let (sender, receiver) = mpsc::unbounded();
        *fake.changes.lock().unwrap() = Some(receiver);
        sender
    }

    #[tokio::test]
    async fn test_sync() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());

        let store = Store::for_device(&device).await.unwrap();
        let ids: Vec<_> = store.properties().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["on", "copy", "broken", "reported", "level", "both"]);
        assert_eq!(store.get(&id("on")), None);
        assert!(!store.is_connected());

        let mut changes = store.changes();
        let mut on = store.watch(&id("on")).unwrap();
        let mut connected = store.watch_connected();

        // Reading the current values reports them.
        let sender = connect(&fake);
        let sync = tokio::spawn({
            let (store, device) = (store.clone(), device.clone());
            async move { store.sync(&device).await }
        });

        connected.wait_for(|c| *c).await.unwrap();
        assert_eq!(changes.next().await, Some(property("on", Some(false))));
        assert_eq!(changes.next().await, Some(property("copy", Some(false))));
        assert_eq!(*on.borrow_and_update(), Some(Value::Bool(false)));
        assert_eq!(store.get(&id("broken")), None);
        assert_eq!(store.get(&id("reported")), None);

        // Only changes are reported, and only for held properties.
        sender.unbounded_send(Ok(property("on", Some(false)))).unwrap();
        sender.unbounded_send(Ok(property("write-only", Some(true)))).unwrap();
        sender.unbounded_send(Ok(property("reported", Some(true)))).unwrap();
        assert_eq!(changes.next().await, Some(property("reported", Some(true))));
        assert!(!on.has_changed().unwrap());

        // Setting updates the value right away, and the ones it affects.
        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        assert_eq!(changes.next().await, Some(property("on", Some(true))));
        assert_eq!(changes.next().await, Some(property("copy", Some(true))));
        assert_eq!(*on.borrow_and_update(), Some(Value::Bool(true)));

        // The values are kept when the connection is lost.
        drop(sender);
        assert!(sync.await.unwrap().is_connection_lost());
        assert!(!store.is_connected());
        assert_eq!(store.get(&id("on")), Some(Value::Bool(true)));
        assert_eq!(store.get(&id("reported")), Some(Value::Bool(true)));

        // After connecting again, only what has changed is reported.
        *fake.on.lock().unwrap() = false;
        let sender = connect(&fake);
        let sync = tokio::spawn({
            let (store, device) = (store.clone(), device.clone());
            async move { store.sync(&device).await }
        });

        // The one that cannot be read may have changed as well.
        connected.wait_for(|c| *c).await.unwrap();
        assert_eq!(changes.next().await, Some(property("reported", None)));
        assert_eq!(changes.next().await, Some(property("on", Some(false))));

        sender.unbounded_send(Err(Error::NoResponse)).unwrap();
        assert!(matches!(sync.await.unwrap(), Error::NoResponse));
        assert!(!store.is_connected());
    }

    #[tokio::test]
    async fn test_refresh() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = Store::for_device(&device).await.unwrap();

        let mut connected = store.watch_connected();
        let sender = connect(&fake);
        tokio::spawn({
            let (store, device) = (store.clone(), device.clone());
            async move { store.sync(&device).await }
        });
        connected.wait_for(|c| *c).await.unwrap();
        assert_eq!(store.get(&id("copy")), Some(Value::Bool(false)));

        // Also reads what the device usually reports. What it does not send in
        // time is kept.
        let mut changes = store.changes();
        *fake.on.lock().unwrap() = true;
        *fake.silent.lock().unwrap() = true;
        store.refresh(&device).await.unwrap();
        assert_eq!(changes.next().await, Some(property("on", Some(true))));
        assert_eq!(store.get(&id("copy")), Some(Value::Bool(false)));

        // Everything is read again if changes have been missed.
        *fake.silent.lock().unwrap() = false;
        sender.unbounded_send(Ok(Change::Missed)).unwrap();
        assert_eq!(changes.next().await, Some(property("copy", Some(true))));
        assert!(store.is_connected());
    }

    /// The other values can be used if the battery levels cannot be read.
    #[tokio::test]
    async fn test_battery_fails() {
        let battery = Battery { levels: Vec::new() };
        let fake = Arc::new(Fake { battery: Some(battery.clone()), ..Default::default() });
        *fake.silent.lock().unwrap() = true;

        let device = Device::new("test", fake.clone());
        let store = Store::for_device(&device).await.unwrap();
        let _sender = connect(&fake);
        let sync = tokio::spawn({
            let (store, device) = (store.clone(), device.clone());
            async move { store.sync(&device).await }
        });

        store.watch_connected().wait_for(|c| *c).await.unwrap();
        assert_eq!(store.get(&id("on")), Some(Value::Bool(false)));
        assert_eq!(store.battery(), None);

        *fake.silent.lock().unwrap() = false;
        store.refresh(&device).await.unwrap();
        assert_eq!(store.battery(), Some(battery.clone()));

        // Kept if this fails later.
        *fake.silent.lock().unwrap() = true;
        store.refresh(&device).await.unwrap();
        assert_eq!(store.battery(), Some(battery));
        assert!(!sync.is_finished());
    }

    /// The store matches the device even if changing a setting is aborted.
    #[tokio::test(start_paused = true)]
    async fn test_set_aborted() {
        use tokio::time::{sleep, timeout};

        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = Store::for_device(&device).await.unwrap();
        store.refresh(&device).await.unwrap();

        *fake.set_delay.lock().unwrap() = Duration::from_secs(2);
        let on = id("on");
        let set = |value| timeout(Duration::from_secs(1), store.set(&device, &on, Value::Bool(value)));
        assert!(set(true).await.is_err());
        assert_eq!(store.get(&on), Some(Value::Bool(false)));

        // Changes still waiting for the first one are discarded.
        assert!(timeout(Duration::from_millis(500), set(false)).await.is_err());

        sleep(Duration::from_secs(10)).await;
        assert!(*fake.on.lock().unwrap());
        assert_eq!(store.get(&on), Some(Value::Bool(true)));
        assert_eq!(store.get(&id("copy")), Some(Value::Bool(true)));
    }

    /// The device may have changed a setting although this has failed.
    #[tokio::test]
    async fn test_set_fails() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = Store::for_device(&device).await.unwrap();
        store.refresh(&device).await.unwrap();

        *fake.set_fails.lock().unwrap() = true;
        let err = store.set(&device, &id("on"), Value::Bool(true)).await.unwrap_err();
        assert!(matches!(err, Error::NoResponse));
        assert_eq!(store.get(&id("on")), Some(Value::Bool(true)));
        assert_eq!(store.get(&id("copy")), Some(Value::Bool(true)));
    }

    /// Values read before a setting has been changed do not replace newer
    /// ones.
    #[tokio::test(start_paused = true)]
    async fn test_refresh_outdated() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = Store::for_device(&device).await.unwrap();

        *fake.delay.lock().unwrap() = Duration::from_secs(2);

        let set = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            *fake.delay.lock().unwrap() = Duration::ZERO;
            store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
            assert_eq!(store.get(&id("copy")), Some(Value::Bool(true)));
        };

        let (res, ()) = tokio::join!(store.refresh(&device), set);
        res.unwrap();
        assert_eq!(store.get(&id("copy")), Some(Value::Bool(true)));
    }

    #[tokio::test]
    async fn test_changes_missed() {
        let device = Device::new("test", Arc::new(Fake::default()));
        let store = Store::for_device(&device).await.unwrap();
        let mut changes = store.changes();

        for i in 0..=CHANGES_CAPACITY {
            store.update(&id("on"), Some(Value::Bool(i % 2 == 0)));
        }

        assert_eq!(changes.next().await, Some(Change::Missed));
        assert_eq!(changes.next().await, Some(property("on", Some(false))));
    }

    /// Not connected any more if syncing is aborted.
    #[tokio::test]
    async fn test_sync_aborted() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = Store::for_device(&device).await.unwrap();
        let _sender = connect(&fake);

        let mut connected = store.watch_connected();
        tokio::select! {
            _ = store.sync(&device) => panic!("completed"),
            // Do not hold on to the value, see `Store::sync`.
            _ = async { connected.wait_for(|c| *c).await.map(drop) } => {},
        }

        assert!(!store.is_connected());
    }

    #[tokio::test]
    async fn test_blocked() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = Store::for_device(&device).await.unwrap();

        // Not blocked while the value it depends on is not known.
        assert_eq!(store.blocked(&id("level")), None);
        assert_eq!(store.blocked(&id("on")), None);
        let mut blocked = store.watch_blocked(&id("level")).unwrap();
        assert_eq!(*blocked.borrow_and_update(), None);

        let mut connected = store.watch_connected();
        let _sender = connect(&fake);
        tokio::spawn({
            let (store, device) = (store.clone(), device.clone());
            async move { store.sync(&device).await }
        });

        // Blocked while off, without being sent to the device.
        connected.wait_for(|c| *c).await.unwrap();
        assert_eq!(store.blocked(&id("level")).as_deref(), Some("Only while on."));
        assert_eq!(blocked.borrow_and_update().as_deref(), Some("Only while on."));

        let err = store.set(&device, &id("level"), Value::Bool(true)).await.unwrap_err();
        assert!(matches!(err, Error::Blocked { id, .. } if id.as_str() == "level"));
        assert!(!*fake.on.lock().unwrap());

        // Changing what it depends on unblocks it.
        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        assert!(blocked.has_changed().unwrap());
        assert_eq!(*blocked.borrow_and_update(), None);
        store.set(&device, &id("level"), Value::Bool(true)).await.unwrap();
    }

    #[tokio::test]
    async fn test_available() {
        use crate::info::BatteryLevel;

        let level = |part, percent| BatteryLevel { part, percent, charging: None, remaining: None };
        let battery = |left| Battery { levels: vec![level(Part::Left, left), level(Part::Right, Some(80)), level(Part::Case, Some(50))] };

        let fake = Arc::new(Fake { battery: Some(battery(Some(90))), ..Default::default() });
        let device = Device::new("test", fake.clone());
        let store = Store::for_device(&device).await.unwrap();

        // Nothing is available until connected.
        let mut available = store.watch_available();
        assert!(store.available().is_empty());

        let sender = connect(&fake);
        let sync = tokio::spawn({
            let (store, device) = (store.clone(), device.clone());
            async move { store.sync(&device).await }
        });

        available.wait_for(|a| !a.is_empty()).await.unwrap();
        assert_eq!(store.available(), [Part::Left, Part::Right, Part::Case]);

        let mut blocked = store.watch_blocked(&id("both")).unwrap();
        assert_eq!(*blocked.borrow_and_update(), None);

        // The left bud has been put into the closed case.
        sender.unbounded_send(Ok(Change::Battery(battery(None)))).unwrap();
        available.wait_for(|a| a.len() == 2).await.unwrap();
        assert_eq!(store.available(), [Part::Right, Part::Case]);

        // Settings that need both are blocked.
        blocked.changed().await.unwrap();
        assert_eq!(blocked.borrow_and_update().as_deref(), Some("Needs both earbuds."));
        let err = store.set(&device, &id("both"), Value::Bool(true)).await.unwrap_err();
        assert!(matches!(err, Error::Blocked { .. }));

        // Nothing is available once the connection is lost, although the
        // battery levels are kept.
        drop(sender);
        sync.await.unwrap();
        assert!(store.available().is_empty());
        assert!(store.battery().is_some());
    }
}
