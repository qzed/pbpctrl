//! Last known state of a device, kept up to date while connected.
//!
//! A [`Store`] holds a [`Snapshot`] of the device: the state of each property,
//! the battery levels, and whether it is connected. [`Store::sync`] reads the
//! current values and applies the changes the device reports until the
//! connection is lost. The values are kept after that.
//!
//! [`Store::watch`] notifies about any change of the snapshot, e.g. to update
//! a user interface. This includes whether settings can be changed or are
//! relevant right now, as this may depend on other values.
//!
//! Devices do not report all changes, e.g. of settings changed via another
//! connected app. [`Store::refresh`] reads all values again, e.g. when a user
//! interface is opened.
//!
//! [`ManagedDevice`](crate::manager::ManagedDevice) does all of this for the
//! devices of a [`Manager`](crate::Manager).

use std::sync::{Arc, Mutex, MutexGuard};

use futures::{FutureExt, StreamExt};
use tokio::sync::watch;

use crate::change::Change;
use crate::description::Description;
use crate::device::Device;
use crate::info::{Battery, Info};
use crate::property::{PropertyInfo, PropertyState};
use crate::value::Value;
use crate::{Error, PropertyId};


/// State of a device at one point in time, see [`Store::watch`].
#[derive(Debug, Clone)]
pub struct Snapshot {
    description: Arc<Description>,

    /// States of the properties, in the order of the description.
    properties: Vec<PropertyState>,

    battery: Option<Battery>,
    connected: bool,
}

impl Snapshot {
    /// Nothing is known yet.
    fn new(description: Arc<Description>) -> Self {
        let properties = description.properties.iter()
            .map(|_| PropertyState { value: None, blocked: None, relevant: true })
            .collect();

        Self { description, properties, battery: None, connected: false }
    }

    /// The description of the device.
    pub fn description(&self) -> &Arc<Description> {
        &self.description
    }

    /// All properties with their current states, in the order of the
    /// description.
    pub fn properties(&self) -> impl Iterator<Item = (&PropertyInfo, &PropertyState)> {
        self.description.properties.iter().zip(&self.properties)
    }

    /// Current state of a property, if the device has it.
    pub fn property(&self, id: &PropertyId) -> Option<&PropertyState> {
        Some(&self.properties[index(&self.description, id)?])
    }

    /// Last known value of a property, see [`PropertyState::value`].
    pub fn value(&self, id: &PropertyId) -> Option<&Value> {
        self.property(id)?.value.as_ref()
    }

    /// Last known battery levels. `None` if the device does not have any.
    pub fn battery(&self) -> Option<&Battery> {
        self.battery.as_ref()
    }

    /// Whether this is up to date: the current values have been read, and
    /// changes reported by the device are applied. Otherwise, these are the
    /// last known values.
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// Whether something else in the description, e.g. an action, is of any
    /// use right now, see [`Info::relevant_when`]. For properties, see
    /// [`PropertyState::relevant`].
    pub fn is_relevant(&self, info: &Info) -> bool {
        info.is_relevant(&|id| self.value(id).cloned(), self.battery())
    }

    /// Update what depends on the values and battery levels.
    fn update_conditions(&mut self) {
        let conditions: Vec<_> = self.description.properties.iter()
            .map(|property| {
                let blocked = property.blocked_by(&|id| self.value(id).cloned(), self.battery());
                (blocked.map(Into::into), self.is_relevant(&property.info))
            })
            .collect();

        for (state, (blocked, relevant)) in self.properties.iter_mut().zip(conditions) {
            state.blocked = blocked;
            state.relevant = relevant;
        }
    }

    /// Whether anything differs from another snapshot of the same store.
    fn differs(&self, other: &Self) -> bool {
        self.properties != other.properties || self.battery != other.battery || self.connected != other.connected
    }
}

fn index(description: &Description, id: &PropertyId) -> Option<usize> {
    description.properties.iter().position(|p| p.id == *id)
}


/// Last known state of a device. Cheap to clone, all clones share the same
/// state.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    description: Arc<Description>,
    snapshot: watch::Sender<Snapshot>,

    /// Locked while updating the snapshot.
    versions: Mutex<Versions>,

    /// For each property, held while changing it, so that this is done one at
    /// a time.
    setting: Vec<Arc<tokio::sync::Mutex<()>>>,

    /// Called with each new snapshot, before anything else can change it.
    listener: Option<Listener>,
}

pub(crate) type Listener = Box<dyn Fn(&Snapshot) + Send + Sync>;

/// Counts how often each value has been set or reported, to notice when a
/// value that is being read is outdated.
#[derive(Clone)]
struct Versions {
    properties: Vec<u64>,
    battery: u64,

    /// The device this is currently synced with.
    device: Option<Device>,
}

impl Versions {
    /// Whether this is synced with another connection than the one of the
    /// device by now, so that anything from the latter is outdated.
    fn is_replaced(&self, device: &Device) -> bool {
        self.device.as_ref().is_some_and(|current| !current.is_same(device))
    }
}

impl Store {
    /// A store for a device with the given description, see
    /// [`Device::describe`]. All values are unknown until [`Self::sync`] reads
    /// them.
    pub fn new(description: Arc<Description>) -> Self {
        Self::create(description, None)
    }

    /// A store that calls a function with each new snapshot. The function must
    /// not access the store.
    pub(crate) fn with_listener(description: Arc<Description>, listener: Listener) -> Self {
        Self::create(description, Some(listener))
    }

    fn create(description: Arc<Description>, listener: Option<Listener>) -> Self {
        let count = description.properties.len();

        let inner = Inner {
            snapshot: watch::Sender::new(Snapshot::new(description.clone())),
            description,
            versions: Mutex::new(Versions { properties: vec![0; count], battery: 0, device: None }),
            setting: (0..count).map(|_| Default::default()).collect(),
            listener,
        };

        Self { inner: Arc::new(inner) }
    }

    /// The description of the device.
    pub fn description(&self) -> &Arc<Description> {
        &self.inner.description
    }

    /// The current state of the device.
    pub fn snapshot(&self) -> Snapshot {
        self.inner.snapshot.borrow().clone()
    }

    /// Watch the state of the device, starting with the current one. Only
    /// notifies if something has changed.
    ///
    /// Values that the device does not report changes of, see
    /// [`Access::notify`](crate::Access::notify), are only updated when
    /// syncing starts, when they are set via [`Self::set`], and by
    /// [`Self::refresh`]. Those that are only reported are not known until the
    /// device does so, also after connecting again.
    ///
    /// Do not hold a borrowed snapshot while calling other functions of the
    /// store, including the one returned by [`watch::Receiver::wait_for`].
    pub fn watch(&self) -> watch::Receiver<Snapshot> {
        self.inner.snapshot.subscribe()
    }

    /// Keep the values in sync with the device until the connection is lost
    /// or the device stops reporting changes. Returns the error that ended
    /// syncing, usually [`Error::ConnectionLost`], or [`Error::NoResponse`] if
    /// the device does not respond when reading the values. The values are
    /// kept afterwards, to be updated when syncing with the device again after
    /// connecting. Failing to read some of them does not end syncing.
    ///
    /// The device must be the one the description is from. Only sync with one
    /// connection at a time. Can be aborted by dropping the future.
    pub async fn sync(&self, device: &Device) -> Error {
        // Also when aborted, e.g. because the driver has completed first.
        let _guard = DisconnectGuard(self);

        match self.sync_inner(device).await {
            Ok(()) => Error::ConnectionLost(None),
            Err(err) => err,
        }
    }

    async fn sync_inner(&self, device: &Device) -> Result<(), Error> {
        {
            let mut versions = self.lock();
            versions.device = Some(device.clone());

            // These are only reported when they change, which may have happened
            // since the last connection.
            self.modify(&mut versions, |snapshot| {
                for (property, state) in self.inner.description.properties.iter().zip(&mut snapshot.properties) {
                    if !property.access.read {
                        state.value = None;
                    }
                }
            });
        }

        // Subscribe first, so that no change is missed.
        let mut changes = match device.changes().await {
            Ok(changes) => changes,
            // Nothing to keep in sync, wait until the connection is lost.
            Err(Error::Unsupported) => futures::stream::pending().boxed(),
            Err(err) => return Err(err),
        };

        // Apply changes while reading the values, as this may take a while.
        let mut refresh = Some(self.refresh(device).boxed());
        let mut missed = false;

        loop {
            let refreshed = async {
                match &mut refresh {
                    Some(refresh) => refresh.await,
                    None => std::future::pending().await,
                }
            };

            tokio::select! {
                // In the order in which the device has sent them.
                biased;

                change = changes.next() => match change {
                    Some(Ok(Change::Property { id, value })) => self.update(&id, value),
                    Some(Ok(Change::Battery(battery))) => self.update_battery(battery),
                    Some(Ok(Change::Missed)) => missed = true,
                    Some(Err(err)) => return Err(err),
                    None => return Ok(()),
                },
                result = refreshed => {
                    result?;
                    refresh = None;

                    if !missed {
                        self.modify(&mut self.lock(), |snapshot| snapshot.connected = true);
                    }
                },
            }

            // Not while still reading, as this may have been before the change.
            if missed && refresh.is_none() {
                missed = false;
                refresh = Some(self.refresh(device).boxed());
            }
        }
    }

    /// Read all values and the battery levels again, e.g. as settings may have
    /// been changed via another connected app, which devices do not always
    /// report, see [`Access::notify`](crate::Access::notify). Values that the
    /// device does not send in time stay as they are. Only fails if the
    /// connection is lost, or with [`Error::NoResponse`] if the device does not
    /// send any of them. It should be connected again in both cases.
    ///
    /// Reads many values, so only do this when they are of interest, e.g.
    /// when a user interface is opened. Settings can be changed meanwhile.
    pub async fn refresh(&self, device: &Device) -> Result<(), Error> {
        let all: Vec<_> = self.inner.description.properties.iter()
            .filter(|p| p.access.read)
            .map(|p| p.id.clone())
            .collect();

        self.read(device, &all).await?;
        self.read_battery(device).await
    }

    /// Change a setting, see [`Device::set`], and update its value in the
    /// store, and the ones of properties that may change along with it, see
    /// [`PropertyInfo::affects`]. Whether it can be changed right now is
    /// checked against the values in the store, see [`PropertyState::blocked`].
    ///
    /// Changes of the same setting are made one after the other. Dropping the
    /// future while waiting for an earlier one discards the change. After
    /// that, the change is completed in the background, so that the store
    /// matches the device. Has to be called from a Tokio runtime.
    pub async fn set(&self, device: &Device, id: &PropertyId, value: Value) -> Result<(), Error> {
        let index = index(&self.inner.description, id).ok_or_else(|| Error::UnknownProperty(id.clone()))?;
        let guard = self.inner.setting[index].clone().lock_owned().await;

        let blocked = self.inner.snapshot.borrow().properties[index].blocked.clone();
        if let Some(reason) = blocked {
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
        let Some(index) = index(&self.inner.description, id) else {
            return (Err(Error::UnknownProperty(id.clone())), Vec::new());
        };

        let before = self.lock().properties[index];
        let result = device.set_unblocked(id, value.clone()).await;

        let mut versions = self.lock();
        let mut is_unknown = false;

        // Everything has been read again since.
        if versions.is_replaced(device) {
            return (result, Vec::new());
        }

        match &result {
            Ok(()) if versions.properties[index] == before => {
                self.update_value(&mut versions, index, Some(value));
            },

            // Changed in the meantime, e.g. via the controls of the device. We
            // cannot tell which one was last, unless it is the same value.
            Ok(()) => is_unknown = self.inner.snapshot.borrow().properties[index].value != Some(value),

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
            Err(_) => is_unknown = true,
        }

        let properties = &self.inner.description.properties;
        let affects = &properties[index].affects;
        let mut outdated = Vec::new();

        for (property, version) in properties.iter().zip(&mut versions.properties) {
            let is_outdated = affects.contains(&property.id) || (is_unknown && property.id == *id);

            if property.access.read && is_outdated {
                // What is being read right now may be from before the change.
                *version += 1;
                outdated.push(property.id.clone());
            }
        }

        (result, outdated)
    }

    /// Read the given properties and update their values, except for those
    /// that are set or reported in the meantime. Those that the device does
    /// not send in time are kept, others that cannot be read are not known.
    /// Only fails if the connection is lost, or if the device does not send
    /// any of them in time.
    async fn read(&self, device: &Device, ids: &[PropertyId]) -> Result<(), Error> {
        let before = self.lock().clone();
        let mut values = Vec::with_capacity(ids.len());
        let mut responded = ids.is_empty();

        for (id, value) in ids.iter().zip(device.get_many(ids).await?) {
            let value = match value {
                Ok(value) => Some(value),
                Err(err) if err.is_connection_lost() => return Err(err),
                Err(err) => {
                    tracing::debug!("failed to read {id}: {err}");

                    if matches!(err, Error::NoResponse) {
                        continue;
                    }
                    None
                },
            };

            responded = true;

            if let Some(index) = index(&self.inner.description, id) {
                values.push((index, value));
            }
        }

        if !responded {
            return Err(Error::NoResponse);
        }

        let mut versions = self.lock();
        if versions.is_replaced(device) {
            return Ok(());
        }

        values.retain(|(index, _)| versions.properties[*index] == before.properties[*index]);

        self.modify(&mut versions, |snapshot| {
            for (index, value) in values {
                snapshot.properties[index].value = value;
            }
        });

        Ok(())
    }

    /// Read the battery levels, unless they are reported in the meantime. Only
    /// fails if the connection is lost.
    async fn read_battery(&self, device: &Device) -> Result<(), Error> {
        let before = self.lock().battery;

        match device.battery().await {
            Ok(battery) => {
                let mut versions = self.lock();
                if versions.battery == before && !versions.is_replaced(device) {
                    self.modify(&mut versions, |snapshot| snapshot.battery = Some(battery));
                }
            },
            Err(err) if err.is_connection_lost() => return Err(err),
            Err(Error::Unsupported) => {},
            Err(err) => tracing::warn!("failed to read battery levels: {err}"),
        }

        Ok(())
    }

    /// Update a value that has been set or reported.
    fn update(&self, id: &PropertyId, value: Option<Value>) {
        if let Some(index) = index(&self.inner.description, id) {
            self.update_value(&mut self.lock(), index, value);
        }
    }

    fn update_value(&self, versions: &mut MutexGuard<'_, Versions>, index: usize, value: Option<Value>) {
        // Otherwise, we would never notice that it has been changed.
        let access = self.inner.description.properties[index].access;
        if !access.read && !access.notify {
            return;
        }

        versions.properties[index] += 1;
        self.modify(versions, |snapshot| snapshot.properties[index].value = value);
    }

    /// Update battery levels that have been reported.
    fn update_battery(&self, battery: Battery) {
        let mut versions = self.lock();
        versions.battery += 1;
        self.modify(&mut versions, |snapshot| snapshot.battery = Some(battery));
    }

    fn lock(&self) -> MutexGuard<'_, Versions> {
        self.inner.versions.lock().unwrap()
    }

    /// Change the snapshot, and notify about it if this makes a difference.
    /// Keeps the versions locked, so that the listener is called in order.
    fn modify(&self, _versions: &mut MutexGuard<'_, Versions>, change: impl FnOnce(&mut Snapshot)) {
        let mut snapshot = self.snapshot();
        change(&mut snapshot);
        snapshot.update_conditions();

        if !snapshot.differs(&self.inner.snapshot.borrow()) {
            return;
        }

        if let Some(listener) = &self.inner.listener {
            listener(&snapshot);
        }
        self.inner.snapshot.send_replace(snapshot);
    }
}

/// Marks the store as not connected on drop.
struct DisconnectGuard<'a>(&'a Store);

impl Drop for DisconnectGuard<'_> {
    fn drop(&mut self) {
        let mut versions = self.0.lock();
        versions.device = None;
        self.0.modify(&mut versions, |snapshot| snapshot.connected = false);
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("snapshot", &self.snapshot()).finish()
    }
}


#[cfg(test)]
mod test {
    use std::any::Any;
    use std::time::Duration;

    use futures::channel::mpsc;
    use futures::future::BoxFuture;

    use crate::backend::{ChangeStream, DeviceOps};
    use crate::condition::{Condition, Requirement};
    use crate::info::{BatteryLevel, Part};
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

        /// Whether the device does not respond at all.
        dead: Mutex<bool>,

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
                    PropertyInfo::new(
                        PropertyId::from_static("detail"),
                        Info::new("detail")
                            .relevant_when(Condition::is(PropertyId::from_static("on"), Value::Bool(true))),
                        ValueKind::Switch,
                        Access::STATE,
                    ),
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
                    _ if *self.dead.lock().unwrap() => Err(Error::NoResponse),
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

    async fn store(device: &Device) -> Store {
        Store::new(device.describe().await.unwrap())
    }

    /// Start syncing, and wait until the current values have been read.
    async fn sync(store: &Store, device: &Device) -> tokio::task::JoinHandle<Error> {
        let task = tokio::spawn({
            let (store, device) = (store.clone(), device.clone());
            async move { store.sync(&device).await }
        });

        let _ = store.watch().wait_for(|s| s.is_connected()).await.unwrap();
        task
    }

    fn get(store: &Store, property: &'static str) -> Option<bool> {
        match store.snapshot().value(&id(property)) {
            Some(Value::Bool(on)) => Some(*on),
            None => None,
            Some(value) => panic!("unexpected value: {value:?}"),
        }
    }

    fn blocked(store: &Store, property: &'static str) -> Option<String> {
        store.snapshot().property(&id(property)).unwrap().blocked.clone()
    }

    #[tokio::test]
    async fn test_sync() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());

        let store = store(&device).await;
        let ids: Vec<_> = store.snapshot().properties().map(|(p, _)| p.id.to_string()).collect();
        assert_eq!(ids, ["on", "copy", "broken", "reported", "write-only", "level", "both", "detail"]);
        assert_eq!(get(&store, "on"), None);
        assert!(!store.snapshot().is_connected());

        // Reads the current values.
        let sender = connect(&fake);
        let task = sync(&store, &device).await;
        assert_eq!(get(&store, "on"), Some(false));
        assert_eq!(get(&store, "copy"), Some(false));
        assert_eq!(get(&store, "broken"), None);
        assert_eq!(get(&store, "reported"), None);

        // Only notifies if something has changed, and only holds what would be
        // updated.
        let mut watch = store.watch();
        sender.unbounded_send(Ok(property("on", Some(false)))).unwrap();
        sender.unbounded_send(Ok(property("write-only", Some(true)))).unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!watch.has_changed().unwrap());

        sender.unbounded_send(Ok(property("reported", Some(true)))).unwrap();
        watch.changed().await.unwrap();
        assert_eq!(get(&store, "reported"), Some(true));
        assert_eq!(get(&store, "write-only"), None);

        // Setting updates the value right away, and then the ones it affects.
        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        assert_eq!(get(&store, "on"), Some(true));
        let _ = watch.wait_for(|s| s.value(&id("copy")) == Some(&Value::Bool(true))).await.unwrap();

        // The values are kept when the connection is lost.
        drop(sender);
        assert!(task.await.unwrap().is_connection_lost());
        assert!(!store.snapshot().is_connected());
        assert_eq!(get(&store, "on"), Some(true));
        assert_eq!(get(&store, "reported"), Some(true));

        // After connecting again, they are read again. The one that cannot be
        // read may have changed as well.
        *fake.on.lock().unwrap() = false;
        let sender = connect(&fake);
        let task = sync(&store, &device).await;
        assert_eq!(get(&store, "on"), Some(false));
        assert_eq!(get(&store, "reported"), None);

        sender.unbounded_send(Err(Error::NoResponse)).unwrap();
        assert!(matches!(task.await.unwrap(), Error::NoResponse));
        assert!(!store.snapshot().is_connected());
    }

    /// The listener is called with the same snapshots as are watched.
    #[tokio::test]
    async fn test_listener() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let store = Store::with_listener(device.describe().await.unwrap(), Box::new({
            let seen = seen.clone();
            move |snapshot| seen.lock().unwrap().push(snapshot.clone())
        }));

        // Values that are read at once are updated at once.
        store.refresh(&device).await.unwrap();
        store.refresh(&device).await.unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(!seen[0].differs(&store.snapshot()));
    }

    #[tokio::test]
    async fn test_refresh() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;

        let sender = connect(&fake);
        let _task = sync(&store, &device).await;
        assert_eq!(get(&store, "copy"), Some(false));

        // Also reads what the device usually reports. What it does not send in
        // time is kept.
        *fake.on.lock().unwrap() = true;
        *fake.silent.lock().unwrap() = true;
        store.refresh(&device).await.unwrap();
        assert_eq!(get(&store, "on"), Some(true));
        assert_eq!(get(&store, "copy"), Some(false));

        // Everything is read again if changes have been missed.
        *fake.silent.lock().unwrap() = false;
        let mut watch = store.watch();
        sender.unbounded_send(Ok(Change::Missed)).unwrap();
        let _ = watch.wait_for(|s| s.value(&id("copy")) == Some(&Value::Bool(true))).await.unwrap();
        assert!(store.snapshot().is_connected());
    }

    /// The other values can be used if the battery levels cannot be read.
    #[tokio::test]
    async fn test_battery_fails() {
        let battery = Battery { levels: Vec::new() };
        let fake = Arc::new(Fake { battery: Some(battery.clone()), ..Default::default() });
        *fake.silent.lock().unwrap() = true;

        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        let _sender = connect(&fake);
        let task = sync(&store, &device).await;
        assert_eq!(get(&store, "on"), Some(false));
        assert_eq!(store.snapshot().battery(), None);

        *fake.silent.lock().unwrap() = false;
        store.refresh(&device).await.unwrap();
        assert_eq!(store.snapshot().battery(), Some(&battery));

        // Kept if this fails later.
        *fake.silent.lock().unwrap() = true;
        store.refresh(&device).await.unwrap();
        assert_eq!(store.snapshot().battery(), Some(&battery));
        assert!(!task.is_finished());
    }

    /// Syncing ends if the device does not respond any more.
    #[tokio::test]
    async fn test_no_response() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;

        *fake.dead.lock().unwrap() = true;
        let _sender = connect(&fake);
        assert!(matches!(store.sync(&device).await, Error::NoResponse));

        *fake.dead.lock().unwrap() = false;
        let sender = connect(&fake);
        let task = sync(&store, &device).await;

        // The values are kept.
        *fake.dead.lock().unwrap() = true;
        assert!(matches!(store.refresh(&device).await, Err(Error::NoResponse)));
        assert_eq!(get(&store, "on"), Some(false));
        assert!(!task.is_finished());

        sender.unbounded_send(Ok(Change::Missed)).unwrap();
        assert!(matches!(task.await.unwrap(), Error::NoResponse));
        assert!(!store.snapshot().is_connected());
    }

    /// Changes are applied while the values are read.
    #[tokio::test(start_paused = true)]
    async fn test_change_while_refreshing() {
        use tokio::time::sleep;

        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        let sender = connect(&fake);
        let _task = sync(&store, &device).await;

        // Reading takes a second for each value.
        *fake.delay.lock().unwrap() = Duration::from_secs(1);
        sender.unbounded_send(Ok(Change::Missed)).unwrap();
        sender.unbounded_send(Ok(property("reported", Some(true)))).unwrap();
        sender.unbounded_send(Ok(property("on", Some(false)))).unwrap();
        sleep(Duration::from_millis(100)).await;
        assert_eq!(get(&store, "reported"), Some(true));

        // Not replaced by the change from before, which is not reported again.
        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        sleep(Duration::from_secs(60)).await;
        assert_eq!(get(&store, "on"), Some(true));

        // Everything is read again if something is missed while reading.
        sender.unbounded_send(Ok(Change::Missed)).unwrap();
        sleep(Duration::from_millis(3500)).await;
        *fake.on.lock().unwrap() = false;
        sender.unbounded_send(Ok(Change::Missed)).unwrap();
        sleep(Duration::from_secs(60)).await;
        assert_eq!(get(&store, "on"), Some(false));
        assert_eq!(get(&store, "copy"), Some(false));
    }

    /// The value may be changed on the device while it is being set.
    #[tokio::test(start_paused = true)]
    async fn test_change_while_setting() {
        use tokio::time::sleep;

        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        let sender = connect(&fake);
        let _task = sync(&store, &device).await;

        *fake.set_delay.lock().unwrap() = Duration::from_secs(2);
        let on = id("on");
        let set = store.set(&device, &on, Value::Bool(true));
        let change = async {
            sleep(Duration::from_secs(1)).await;
            *fake.on.lock().unwrap() = false;
            sender.unbounded_send(Ok(property("on", Some(true)))).unwrap();
            sender.unbounded_send(Ok(property("on", Some(false)))).unwrap();
        };

        let (result, ()) = tokio::join!(set, change);
        result.unwrap();
        assert_eq!(get(&store, "on"), Some(false));
    }

    /// Setting a value via a connection that has been replaced meanwhile does
    /// not affect the values read via the new one.
    #[tokio::test(start_paused = true)]
    async fn test_set_via_old_connection() {
        use tokio::time::sleep;

        let old = Arc::new(Fake::default());
        let old_device = Device::new("test", old.clone());
        let store = store(&old_device).await;
        let sender = connect(&old);
        let task = sync(&store, &old_device).await;

        *old.set_delay.lock().unwrap() = Duration::from_secs(10);
        *old.set_fails.lock().unwrap() = true;

        let on = id("on");
        let set = store.set(&old_device, &on, Value::Bool(true));

        let reconnect = async {
            sleep(Duration::from_secs(1)).await;
            drop(sender);
            assert!(task.await.unwrap().is_connection_lost());

            // Still reading the values when setting fails.
            let new = Arc::new(Fake::default());
            *new.on.lock().unwrap() = true;
            *new.delay.lock().unwrap() = Duration::from_secs(3);

            let device = Device::new("test", new.clone());
            let _sender = connect(&new);
            let _task = sync(&store, &device).await;
            assert_eq!(get(&store, "on"), Some(true));
            assert_eq!(get(&store, "copy"), Some(true));
        };

        let (result, ()) = tokio::join!(set, reconnect);
        assert!(matches!(result, Err(Error::NoResponse)));
    }

    /// The store matches the device even if changing a setting is aborted.
    #[tokio::test(start_paused = true)]
    async fn test_set_aborted() {
        use tokio::time::{sleep, timeout};

        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        store.refresh(&device).await.unwrap();

        *fake.set_delay.lock().unwrap() = Duration::from_secs(2);
        let on = id("on");
        let set = |value| timeout(Duration::from_secs(1), store.set(&device, &on, Value::Bool(value)));
        assert!(set(true).await.is_err());
        assert_eq!(get(&store, "on"), Some(false));

        // Changes still waiting for the first one are discarded.
        assert!(timeout(Duration::from_millis(500), set(false)).await.is_err());

        sleep(Duration::from_secs(10)).await;
        assert!(*fake.on.lock().unwrap());
        assert_eq!(get(&store, "on"), Some(true));
        assert_eq!(get(&store, "copy"), Some(true));
    }

    /// The device may have changed a setting although this has failed.
    #[tokio::test]
    async fn test_set_fails() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        store.refresh(&device).await.unwrap();

        *fake.set_fails.lock().unwrap() = true;
        let err = store.set(&device, &id("on"), Value::Bool(true)).await.unwrap_err();
        assert!(matches!(err, Error::NoResponse));
        assert_eq!(get(&store, "on"), Some(true));
        assert_eq!(get(&store, "copy"), Some(true));
    }

    /// Values read before a setting has been changed do not replace newer
    /// ones.
    #[tokio::test(start_paused = true)]
    async fn test_refresh_outdated() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;

        *fake.delay.lock().unwrap() = Duration::from_secs(2);

        let set = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            *fake.delay.lock().unwrap() = Duration::ZERO;
            store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
            assert_eq!(get(&store, "copy"), Some(true));
        };

        let (res, ()) = tokio::join!(store.refresh(&device), set);
        res.unwrap();
        assert_eq!(get(&store, "copy"), Some(true));
    }

    /// Not connected any more if syncing is aborted.
    #[tokio::test]
    async fn test_sync_aborted() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        let _sender = connect(&fake);

        let mut watch = store.watch();
        tokio::select! {
            _ = store.sync(&device) => panic!("completed"),
            // Do not hold on to the snapshot, see `Store::watch`.
            _ = async { watch.wait_for(|s| s.is_connected()).await.map(drop) } => {},
        }

        assert!(!store.snapshot().is_connected());
    }

    #[tokio::test]
    async fn test_blocked() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;

        // Not blocked while the value it depends on is not known.
        assert_eq!(blocked(&store, "level"), None);
        assert_eq!(blocked(&store, "on"), None);

        // Blocked while off, without being sent to the device.
        let _sender = connect(&fake);
        let _task = sync(&store, &device).await;
        assert_eq!(blocked(&store, "level").as_deref(), Some("Only while on."));

        let err = store.set(&device, &id("level"), Value::Bool(true)).await.unwrap_err();
        assert!(matches!(err, Error::Blocked { id, .. } if id.as_str() == "level"));
        assert!(!*fake.on.lock().unwrap());

        // Changing what it depends on unblocks it, at the same time.
        let mut watch = store.watch();
        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        assert!(watch.has_changed().unwrap());
        assert_eq!(watch.borrow_and_update().property(&id("level")).unwrap().blocked, None);
        store.set(&device, &id("level"), Value::Bool(true)).await.unwrap();
    }

    #[tokio::test]
    async fn test_relevant() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        let relevant = || store.snapshot().property(&id("detail")).unwrap().relevant;

        // Shown while nothing is known.
        assert!(relevant());

        store.refresh(&device).await.unwrap();
        assert!(!relevant());

        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        assert!(relevant());
    }

    /// Settings that need both buds are blocked while one is in the case.
    #[tokio::test]
    async fn test_blocked_by_battery() {
        let level = |part, percent| BatteryLevel { part, percent, charging: None, remaining: None };
        let battery = |left| Battery { levels: vec![level(Part::Left, left), level(Part::Right, Some(80))] };

        let fake = Arc::new(Fake { battery: Some(battery(Some(90))), ..Default::default() });
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;

        let sender = connect(&fake);
        let task = sync(&store, &device).await;
        assert_eq!(blocked(&store, "both"), None);

        let mut watch = store.watch();
        sender.unbounded_send(Ok(Change::Battery(battery(None)))).unwrap();
        watch.changed().await.unwrap();
        assert_eq!(blocked(&store, "both").as_deref(), Some("Needs both earbuds."));
        let err = store.set(&device, &id("both"), Value::Bool(true)).await.unwrap_err();
        assert!(matches!(err, Error::Blocked { .. }));

        // Can be changed again once the bud is back, without reconnecting.
        sender.unbounded_send(Ok(Change::Battery(battery(Some(90))))).unwrap();
        watch.changed().await.unwrap();
        assert_eq!(blocked(&store, "both"), None);
        store.set(&device, &id("both"), Value::Bool(true)).await.unwrap();

        // The battery levels are kept once the connection is lost.
        drop(sender);
        task.await.unwrap();
        assert_eq!(store.snapshot().battery(), Some(&battery(Some(90))));
    }
}
