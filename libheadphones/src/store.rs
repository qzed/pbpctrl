//! Last known state of a device, kept up to date while connected.
//!
//! A [`Store`] holds a [`Snapshot`] of the device: the state of each property,
//! the battery levels, and whether these are up to date. [`Store::sync`] reads the
//! current values and applies the changes the device reports until the
//! connection is lost. The values are kept after that.
//!
//! [`Store::watch`] notifies about any change of the snapshot, e.g. to update
//! a user interface. This includes whether settings can be changed or are
//! relevant right now, as this may depend on other values.
//!
//! Settings are changed via [`Store::set`], which can be called as often as the
//! user moves a control: only the latest value is sent if the device is still
//! busy, and the snapshot contains it until it has been applied.
//!
//! Devices do not report all changes, e.g. of settings changed via another
//! connected app. [`Store::refresh`] reads all values again, e.g. when a user
//! interface is opened.
//!
//! [`ManagedDevice`](crate::manager::ManagedDevice) does all of this for the
//! devices of a [`Manager`](crate::Manager).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::{FutureExt, StreamExt};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::action::{ActionInfo, ActionStatus, MonitorInfo};
use crate::change::Change;
use crate::description::Description;
use crate::device::{accepting, previewable, Device};
use crate::info::{Battery, Info};
use crate::property::{PropertyInfo, PropertyStatus};
use crate::task::{complete, start};
use crate::value::Value;
use crate::{ActionId, Error, MonitorId, PropertyId};


/// State of a device at one point in time, see [`Store::watch`].
///
/// Serialized without the description, which has to be serialized separately.
/// Its [`Self::description`] stays the same allocation for as long as it does
/// not change, so compare it with [`Arc::ptr_eq`].
#[derive(Debug, Clone)]
pub struct Snapshot {
    description: Arc<Description>,

    /// States of the properties, in the order of the description.
    properties: Vec<PropertyStatus>,

    /// Same for the actions and monitors.
    actions: Vec<ActionStatus>,
    monitors: Vec<ActionStatus>,

    battery: Option<Battery>,
    current: bool,
}

impl Snapshot {
    /// Nothing is known yet.
    fn new(description: Arc<Description>) -> Self {
        let properties = description.properties.iter()
            .map(|property| PropertyStatus {
                value: None,
                pending: None,
                blocked: None,
                previewable: property.access.preview,
                relevant: true,
            })
            .collect();

        Self {
            properties,
            actions: vec![ActionStatus::new(true); description.actions.len()],
            monitors: vec![ActionStatus::new(true); description.monitors.len()],
            battery: None,
            current: false,
            description,
        }
    }

    /// The description of the device.
    pub fn description(&self) -> &Arc<Description> {
        &self.description
    }

    /// All properties with their current states, in the order of the
    /// description.
    pub fn properties(&self) -> impl Iterator<Item = (&PropertyInfo, &PropertyStatus)> {
        self.description.properties.iter().zip(&self.properties)
    }

    /// Current state of a property, if the device has it.
    pub fn property(&self, id: &PropertyId) -> Option<&PropertyStatus> {
        Some(&self.properties[index(&self.description, id)?])
    }

    /// Last known value of a property, see [`PropertyStatus::value`].
    pub fn value(&self, id: &PropertyId) -> Option<&Value> {
        self.property(id)?.value.as_ref()
    }

    /// All actions with their current status, in the order of the description.
    pub fn actions(&self) -> impl Iterator<Item = (&ActionInfo, &ActionStatus)> {
        self.description.actions.iter().zip(&self.actions)
    }

    /// Current status of an action, if the device has it.
    pub fn action(&self, id: &ActionId) -> Option<&ActionStatus> {
        self.actions().find(|(action, _)| action.id == *id).map(|(_, status)| status)
    }

    /// All monitors with their current status, in the order of the
    /// description.
    pub fn monitors(&self) -> impl Iterator<Item = (&MonitorInfo, &ActionStatus)> {
        self.description.monitors.iter().zip(&self.monitors)
    }

    /// Current status of a monitor, if the device has it.
    pub fn monitor(&self, id: &MonitorId) -> Option<&ActionStatus> {
        self.monitors().find(|(monitor, _)| monitor.id == *id).map(|(_, status)| status)
    }

    /// Last known battery levels. `None` if the device does not have any.
    pub fn battery(&self) -> Option<&Battery> {
        self.battery.as_ref()
    }

    /// Whether this is up to date: the current values have been read, and
    /// changes reported by the device are applied. Otherwise, these are the
    /// last known values. For a device of the [`Manager`](crate::Manager), this
    /// is the same as [`ConnectionState::is_ready`](crate::ConnectionState::is_ready).
    pub fn is_current(&self) -> bool {
        self.current
    }

    /// Why a value cannot be previewed right now. `None` if it can be.
    fn preview_blocked(&self, property: &PropertyInfo) -> Option<String> {
        property.preview_blocked_by(&|id| self.value(id).cloned(), self.battery()).map(Into::into)
    }

    /// Update what depends on the values and battery levels.
    fn update_conditions(&mut self) {
        let description = self.description.clone();
        let current = |id: &PropertyId| self.value(id).cloned();
        let is_relevant = |info: &Info| info.is_relevant(&current, self.battery());

        let conditions: Vec<_> = description.properties.iter()
            .map(|property| (
                property.blocked_by(&current, self.battery()).map(Into::into),
                property.access.preview && self.preview_blocked(property).is_none(),
                is_relevant(&property.info),
            ))
            .collect();

        let actions = description.actions.iter().map(|a| ActionStatus::new(is_relevant(&a.info))).collect();
        let monitors = description.monitors.iter().map(|m| ActionStatus::new(is_relevant(&m.info))).collect();

        for (status, (blocked, previewable, relevant)) in self.properties.iter_mut().zip(conditions) {
            status.blocked = blocked;
            status.previewable = previewable;
            status.relevant = relevant;
        }

        self.actions = actions;
        self.monitors = monitors;
    }

    /// Whether anything differs from another snapshot of the same store.
    fn differs(&self, other: &Self) -> bool {
        self.properties != other.properties
            || self.actions != other.actions
            || self.monitors != other.monitors
            || self.battery != other.battery
            || self.current != other.current
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Snapshot {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Item<'a, I, S> {
            id: &'a I,
            #[serde(flatten)]
            status: &'a S,
        }

        #[derive(serde::Serialize)]
        struct Form<'a> {
            current: bool,
            properties: Vec<Item<'a, PropertyId, PropertyStatus>>,
            actions: Vec<Item<'a, ActionId, ActionStatus>>,
            monitors: Vec<Item<'a, MonitorId, ActionStatus>>,
            battery: Option<&'a Battery>,
        }

        Form {
            current: self.current,
            properties: self.properties().map(|(property, status)| Item { id: &property.id, status }).collect(),
            actions: self.actions().map(|(action, status)| Item { id: &action.id, status }).collect(),
            monitors: self.monitors().map(|(monitor, status)| Item { id: &monitor.id, status }).collect(),
            battery: self.battery(),
        }.serialize(serializer)
    }
}

fn index(description: &Description, id: &PropertyId) -> Option<usize> {
    description.properties.iter().position(|p| p.id == *id)
}

/// Indices of the properties that change along with the given one, or the other
/// way around.
fn related(description: &Description, index: usize) -> impl Iterator<Item = usize> {
    let property = &description.properties[index];

    description.properties.iter()
        .enumerate()
        .filter(move |(_, other)| property.affects.contains(&other.id) || other.affects.contains(&property.id))
        .map(|(index, _)| index)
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
    tracking: Mutex<Tracking>,

    /// Held while refreshing, with the number of the last refresh that has
    /// completed.
    refreshed: tokio::sync::Mutex<u64>,

    /// Number of the last refresh that has been started.
    refreshes: AtomicU64,

    /// Called with each new snapshot, before anything else can change it.
    listener: Option<Listener>,
}

pub(crate) type Listener = Box<dyn Fn(&Snapshot) + Send + Sync>;

/// What to do with values that the device does not send in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Silent {
    /// Keep them, as there is no sign that they have changed.
    Keep,

    /// They are not known any more, as they may have changed. Kept if the device
    /// does not send any, as it is connected again then.
    Outdated,

    /// Same, but none of them are kept.
    Changed,
}

/// What is needed to update the snapshot correctly while several things are
/// going on at the same time.
struct Tracking {
    /// Increased with everything that updates values, to tell the order.
    clock: u64,

    /// For each value, when it was up to date: when it has been set or
    /// reported, or when reading it has been started. Anything read before
    /// that is outdated.
    times: Vec<u64>,
    battery_time: u64,

    /// For each property, the changes and previews that have not completed yet,
    /// in the order of the calls. The last change is shown as pending.
    changes: Vec<Vec<PendingChange>>,

    /// The device this is currently synced with.
    device: Option<Device>,
}

/// A change or preview that has not completed yet, see [`Pending`].
#[derive(Clone)]
struct PendingChange {
    number: u64,

    /// New value, if this is a change.
    value: Option<Value>,

    /// Cancelled if there is a newer one, which only matters while waiting.
    replaced: CancellationToken,

    /// Cancelled once the device has completed this, or if it is discarded.
    done: CancellationToken,
}

impl Tracking {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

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

        let tracking = Tracking {
            clock: 0,
            times: vec![0; count],
            battery_time: 0,
            changes: vec![Vec::new(); count],
            device: None,
        };

        let inner = Inner {
            snapshot: watch::Sender::new(Snapshot::new(description.clone())),
            description,
            tracking: Mutex::new(tracking),
            refreshed: Default::default(),
            refreshes: Default::default(),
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
    /// connecting. Failing to read some of them does not end syncing, these are
    /// not known then.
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
            let mut tracking = self.lock();
            tracking.device = Some(device.clone());

            // These are only reported when they change, which may have happened
            // since the last connection.
            self.modify(&mut tracking, |snapshot| {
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
        let mut refresh = Some(self.read_all(device, Silent::Outdated).boxed());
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
                        self.modify(&mut self.lock(), |snapshot| snapshot.current = true);
                    }
                },
            }

            // Not while still reading, as this may have been before the change.
            if missed && refresh.is_none() {
                missed = false;
                refresh = Some(self.read_all(device, Silent::Outdated).boxed());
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
    /// when a user interface is opened. Settings can be changed meanwhile. If
    /// this is called repeatedly while values are being read, they are only
    /// read once more after that. Completes in the background if the future is
    /// dropped. Has to be called from a Tokio runtime.
    pub async fn refresh(&self, device: &Device) -> Result<(), Error> {
        let (store, device) = (self.clone(), device.clone());
        complete(async move { store.refresh_once(&device).await }).await
    }

    async fn refresh_once(&self, device: &Device) -> Result<(), Error> {
        let called = self.inner.refreshes.load(Ordering::Relaxed);
        let mut refreshed = self.inner.refreshed.lock().await;

        // Another one has been started and completed while waiting.
        if *refreshed > called {
            return Ok(());
        }

        let number = self.inner.refreshes.fetch_add(1, Ordering::Relaxed) + 1;
        self.read_all(device, Silent::Keep).await?;
        *refreshed = number;

        Ok(())
    }

    /// Read all values and the battery levels.
    async fn read_all(&self, device: &Device, silent: Silent) -> Result<(), Error> {
        let all: Vec<_> = self.inner.description.properties.iter()
            .filter(|p| p.access.read)
            .map(|p| p.id.clone())
            .collect();

        self.read(device, &all, silent).await?;
        self.read_battery(device).await
    }

    /// Change a setting, see [`Device::set`], and update its value in the
    /// store, and the ones of properties that may change along with it, see
    /// [`PropertyInfo::affects`]. Whether it can be changed right now is
    /// checked against the values in the store, see [`PropertyStatus::blocked`].
    ///
    /// The value is shown as [`PropertyStatus::pending`] until this completes.
    ///
    /// Changes of the same setting are made one after the other. If there is a
    /// newer one while waiting for an earlier one, only the newer one is made,
    /// and this fails with [`Error::Cancelled`]. So this can be called for each
    /// step of a control. Also discards previews that are still waiting, of this
    /// setting and of those that change along with it.
    ///
    /// Starts right away, the future only waits for the result. So the value is
    /// pending once this returns, and changes are made in the order of the
    /// calls, also those of settings that change along with each other.
    /// Dropping the future discards the change if it is still waiting.
    /// Otherwise, it is completed in the background, so that the store matches
    /// the device. Has to be called from a Tokio runtime.
    pub fn set(
        &self,
        device: &Device,
        id: &PropertyId,
        value: Value,
    ) -> impl Future<Output = Result<(), Error>> + Send + use<> {
        let change = self.writable(id, &value).map(|index| Pending::new(self, index, Some(value.clone())));
        let (store, device, id) = (self.clone(), device.clone(), id.clone());

        start(|dropped| async move {
            let mut change = change?;
            change.wait(&dropped).await?;

            // This may have changed while waiting.
            store.writable(&id, &value)?;

            store.make_change(&device, &id, change, value).await
        })
    }

    async fn make_change(
        &self,
        device: &Device,
        id: &PropertyId,
        change: Pending,
        value: Value,
    ) -> Result<(), Error> {
        let (result, outdated) = self.apply_setting(device, id, &change, value).await;
        change.done.cancel();

        // The result is known already, so only log errors.
        if !outdated.is_empty() && let Err(err) = self.read(device, &outdated, Silent::Changed).await {
            tracing::debug!("failed to read properties after changing {id}: {err}");
        }

        // Shown until its actual value is known.
        drop(change);
        result
    }

    /// Apply a value without storing it, e.g. while the user moves a slider,
    /// see [`Device::preview`]. Does not change the snapshot. Fails with
    /// [`Error::Blocked`] if this is not possible right now, see
    /// [`PropertyStatus::previewable`].
    ///
    /// Can be called for each step of a slider: only the latest value is
    /// applied after the current one, and the others fail with
    /// [`Error::Cancelled`]. Same for previews that are still waiting when
    /// calling [`Self::set`], so that they do not replace that value. Applied
    /// after earlier changes, also those of settings that change along with this
    /// one.
    ///
    /// Starts right away like [`Self::set`]. Has to be called from a Tokio
    /// runtime.
    pub fn preview(
        &self,
        device: &Device,
        id: &PropertyId,
        value: Value,
    ) -> impl Future<Output = Result<(), Error>> + Send + use<> {
        let preview = self.previewable(id, &value).map(|index| Pending::new(self, index, None));
        let (store, device, id) = (self.clone(), device.clone(), id.clone());

        start(|dropped| async move {
            let mut preview = preview?;
            preview.wait(&dropped).await?;

            // This may have changed while waiting.
            store.previewable(&id, &value)?;

            device.preview_unblocked(&id, value).await
        })
    }

    /// Wait until all changes and previews that have been started before have
    /// completed.
    pub(crate) async fn wait_for_changes(&self) {
        let changes: Vec<_> = self.lock().changes.iter().flatten()
            .map(|change| change.done.clone())
            .collect();

        all_cancelled(changes).await;
    }

    /// The index of a setting, if it can be changed to the given value right
    /// now.
    fn writable(&self, id: &PropertyId, value: &Value) -> Result<usize, Error> {
        accepting(&self.inner.description, id, value)?;

        let index = self.index(id)?;

        match self.inner.snapshot.borrow().properties[index].blocked.clone() {
            Some(reason) => Err(Error::Blocked { id: id.clone(), reason }),
            None => Ok(index),
        }
    }

    /// The index of a setting, if the given value can be previewed right now.
    fn previewable(&self, id: &PropertyId, value: &Value) -> Result<usize, Error> {
        let property = previewable(&self.inner.description, id, value)?;

        match self.inner.snapshot.borrow().preview_blocked(property) {
            Some(reason) => Err(Error::Blocked { id: id.clone(), reason }),
            None => self.index(id),
        }
    }

    fn index(&self, id: &PropertyId) -> Result<usize, Error> {
        index(&self.inner.description, id).ok_or_else(|| Error::UnknownProperty(id.clone()))
    }

    /// Change a setting on the device, and update its value if this succeeds.
    /// Also returns the IDs of the properties that have to be read again.
    async fn apply_setting(
        &self,
        device: &Device,
        id: &PropertyId,
        change: &Pending,
        value: Value,
    ) -> (Result<(), Error>, Vec<PropertyId>) {
        let index = change.index;
        let start = self.lock().tick();
        let result = device.set_unblocked(id, value.clone()).await;

        let mut tracking = self.lock();
        let mut is_unknown = false;

        // Everything has been read again since.
        if tracking.is_replaced(device) {
            return (result, Vec::new());
        }

        match &result {
            Ok(()) if tracking.times[index] < start => {
                // At once, so that the previous value is not shown in between.
                change.remove(&mut tracking);
                self.update_value(&mut tracking, index, Some(value));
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

        let outdated = properties.iter()
            .filter(|p| p.access.read)
            .filter(|p| affects.contains(&p.id) || (is_unknown && p.id == *id))
            .map(|p| p.id.clone())
            .collect();

        (result, outdated)
    }

    /// Read the given properties and update their values, except for those
    /// that are set, reported, or read again in the meantime. Those that cannot
    /// be read are not known. Only fails if the connection is lost, or if the
    /// device does not send any of them in time.
    async fn read(&self, device: &Device, ids: &[PropertyId], silent: Silent) -> Result<(), Error> {
        let start = self.lock().tick();
        let mut values = Vec::with_capacity(ids.len());
        let mut responded = ids.is_empty();

        for (id, value) in ids.iter().zip(device.get_many(ids).await?) {
            if let Err(err) = &value {
                tracing::debug!("failed to read {id}: {err}");
            }

            if matches!(value, Err(Error::NoResponse)) {
                if silent == Silent::Keep {
                    continue;
                }
            } else {
                responded = true;
            }

            let value = Error::if_known(value)?;

            if let Some(index) = index(&self.inner.description, id) {
                values.push((index, value));
            }
        }

        let result = if responded { Ok(()) } else { Err(Error::NoResponse) };
        if !responded && silent != Silent::Changed {
            return result;
        }

        let mut tracking = self.lock();
        if tracking.is_replaced(device) {
            return result;
        }

        values.retain(|(index, _)| tracking.times[*index] < start);

        for (index, _) in &values {
            tracking.times[*index] = start;
        }

        self.modify(&mut tracking, |snapshot| {
            for (index, value) in values {
                snapshot.properties[index].value = value;
            }
        });

        result
    }

    /// Read the battery levels, unless they are reported in the meantime. Only
    /// fails if the connection is lost.
    async fn read_battery(&self, device: &Device) -> Result<(), Error> {
        let start = self.lock().tick();

        match device.battery().await {
            Ok(battery) => {
                let mut tracking = self.lock();
                if tracking.battery_time < start && !tracking.is_replaced(device) {
                    tracking.battery_time = start;
                    self.modify(&mut tracking, |snapshot| snapshot.battery = Some(battery));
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

    fn update_value(&self, tracking: &mut MutexGuard<'_, Tracking>, index: usize, value: Option<Value>) {
        // Otherwise, we would never notice that it has been changed.
        let access = self.inner.description.properties[index].access;
        if !access.read && !access.notify {
            return;
        }

        tracking.times[index] = tracking.tick();
        self.modify(tracking, |snapshot| snapshot.properties[index].value = value);
    }

    /// Update battery levels that have been reported.
    fn update_battery(&self, battery: Battery) {
        let mut tracking = self.lock();
        tracking.battery_time = tracking.tick();
        self.modify(&mut tracking, |snapshot| snapshot.battery = Some(battery));
    }

    fn lock(&self) -> MutexGuard<'_, Tracking> {
        self.inner.tracking.lock().unwrap()
    }

    /// Change the snapshot, and notify about it if this makes a difference.
    /// Stays locked, so that the listener is called in order.
    fn modify(&self, tracking: &mut MutexGuard<'_, Tracking>, change: impl FnOnce(&mut Snapshot)) {
        let mut snapshot = self.snapshot();
        change(&mut snapshot);

        for (state, changes) in snapshot.properties.iter_mut().zip(&tracking.changes) {
            state.pending = changes.iter().rev().find_map(|change| change.value.clone());
        }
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

/// A change or preview of a setting that has not completed yet. A change is shown
/// in the snapshot until this is dropped.
struct Pending {
    store: Store,
    index: usize,
    number: u64,

    /// [`PendingChange::done`] of the ones that have to complete before this.
    earlier: Vec<CancellationToken>,

    /// See [`PendingChange`].
    replaced: CancellationToken,
    done: CancellationToken,
}

impl Pending {
    /// Start a change to the given value, or a preview if there is none.
    fn new(store: &Store, index: usize, value: Option<Value>) -> Self {
        let mut tracking = store.lock();
        let is_change = value.is_some();

        // Settings that change along with each other also depend on the order.
        let mut earlier = Vec::new();
        for other in related(&store.inner.description, index).chain([index]) {
            for change in &tracking.changes[other] {
                earlier.push(change.done.clone());

                // A preview does not replace a change, and a change does not
                // replace the ones of other settings.
                let is_replaced = match change.value {
                    Some(_) => is_change && other == index,
                    None => is_change || other == index,
                };
                if is_replaced {
                    change.replaced.cancel();
                }
            }
        }

        let number = tracking.tick();
        let (replaced, done) = (CancellationToken::new(), CancellationToken::new());
        tracking.changes[index].push(PendingChange { number, value, replaced: replaced.clone(), done: done.clone() });
        store.modify(&mut tracking, |_| {});

        Self { store: store.clone(), index, number, earlier, replaced, done }
    }

    /// Wait until the earlier ones have completed. Fails if this is replaced or
    /// dropped by the caller until then.
    async fn wait(&mut self, dropped: &CancellationToken) -> Result<(), Error> {
        tokio::select! {
            biased;
            () = self.replaced.cancelled() => Err(Error::Cancelled),
            () = dropped.cancelled() => Err(Error::Cancelled),
            () = all_cancelled(std::mem::take(&mut self.earlier)) => Ok(()),
        }
    }

    /// Remove this from the changes shown in the next snapshot.
    fn remove(&self, tracking: &mut Tracking) {
        tracking.changes[self.index].retain(|change| change.number != self.number);
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.done.cancel();

        let mut tracking = self.store.lock();
        self.remove(&mut tracking);
        self.store.modify(&mut tracking, |_| {});
    }
}

async fn all_cancelled(tokens: Vec<CancellationToken>) {
    for token in tokens {
        token.cancelled().await;
    }
}


/// Marks the values as not up to date on drop.
struct DisconnectGuard<'a>(&'a Store);

impl Drop for DisconnectGuard<'_> {
    fn drop(&mut self) {
        let mut tracking = self.0.lock();
        tracking.device = None;
        self.0.modify(&mut tracking, |snapshot| snapshot.current = false);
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

    const ACTION: ActionId = ActionId::from_static("action");
    const MONITOR: MonitorId = MonitorId::from_static("monitor");

    fn while_on(info: Info) -> Info {
        info.relevant_when(Condition::is(PropertyId::from_static("on"), Value::Bool(true)))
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

        /// All values that have been set or previewed, and number of times that
        /// `copy` has been read.
        sent: Mutex<Vec<(&'static str, Value)>>,
        reads: Mutex<u32>,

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
                    property("write-only", Access { read: false, ..Access::SETTING.preview(true) }),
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
                        while_on(Info::new("detail")),
                        ValueKind::Switch,
                        Access::STATE,
                    ),
                    PropertyInfo {
                        previewable_when: Some(Requirement {
                            condition: Condition::is(PropertyId::from_static("on"), Value::Bool(true)),
                            reason: "Not selected.".into(),
                        }),
                        affects: vec![PropertyId::from_static("on")],
                        ..property("curve", Access { read: false, ..Access::SETTING.preview(true) })
                    },
                ],
                actions: vec![ActionInfo {
                    id: ACTION,
                    info: while_on(Info::new("Action")),
                    params: Vec::new(),
                    result: Vec::new(),
                    duration: None,
                    recovery: None,
                }],
                monitors: vec![MonitorInfo {
                    id: MONITOR,
                    info: Info::new("Monitor"),
                    params: Vec::new(),
                    fields: Vec::new(),
                    recovery: None,
                }],
                details: Vec::new(),
                groups: Vec::new(),
            };

            Box::pin(async { Ok(description) })
        }

        fn get<'a>(&'a self, property: &'a PropertyInfo) -> BoxFuture<'a, Result<Value, Error>> {
            Box::pin(async move {
                let value = Value::Bool(*self.on.lock().unwrap());
                if property.id.as_str() == "copy" {
                    *self.reads.lock().unwrap() += 1;
                }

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
                self.sent.lock().unwrap().push(("set", value));

                let delay = *self.set_delay.lock().unwrap();
                tokio::time::sleep(delay).await;

                if *self.set_fails.lock().unwrap() { Err(Error::NoResponse) } else { Ok(()) }
            })
        }

        fn preview<'a>(&'a self, _property: &'a PropertyInfo, value: Value) -> BoxFuture<'a, Result<(), Error>> {
            Box::pin(async move {
                self.sent.lock().unwrap().push(("preview", value));

                let delay = *self.set_delay.lock().unwrap();
                tokio::time::sleep(delay).await;
                Ok(())
            })
        }

        fn battery(&self) -> BoxFuture<'_, Result<Battery, Error>> {
            let battery = match *self.silent.lock().unwrap() {
                true => Err(Error::NoResponse),
                false => self.battery.clone().ok_or(Error::Unsupported),
            };
            let delay = *self.delay.lock().unwrap();
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                battery
            })
        }

        fn changes(&self) -> BoxFuture<'_, Result<ChangeStream, Error>> {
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

        let _ = store.watch().wait_for(|s| s.is_current()).await.unwrap();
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
        assert_eq!(ids, ["on", "copy", "broken", "reported", "write-only", "level", "both", "detail", "curve"]);
        assert_eq!(get(&store, "on"), None);
        assert!(!store.snapshot().is_current());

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
        assert!(!store.snapshot().is_current());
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
        assert!(!store.snapshot().is_current());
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
        assert!(store.snapshot().is_current());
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
        assert!(!store.snapshot().is_current());
    }

    /// Values that may have changed are not known if the device does not send
    /// them, instead of being shown as if they were up to date.
    #[tokio::test(start_paused = true)]
    async fn test_silent_value() {
        let fake = Arc::new(Fake { on: Mutex::new(true), ..Default::default() });
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;

        let _sender = connect(&fake);
        let task = sync(&store, &device).await;
        assert_eq!(get(&store, "copy"), Some(true));

        // Kept if there is no sign that they have changed.
        *fake.silent.lock().unwrap() = true;
        store.refresh(&device).await.unwrap();
        assert_eq!(get(&store, "copy"), Some(true));

        // They may have while not connected.
        task.abort();
        let _ = task.await;
        assert_eq!(get(&store, "copy"), Some(true));
        let sender = connect(&fake);
        let _task = sync(&store, &device).await;
        assert_eq!(get(&store, "copy"), None);
        assert_eq!(get(&store, "on"), Some(true));

        // Known again once it responds.
        *fake.silent.lock().unwrap() = false;
        store.refresh(&device).await.unwrap();
        assert_eq!(get(&store, "copy"), Some(true));

        // Same if changes have been missed.
        *fake.silent.lock().unwrap() = true;
        sender.unbounded_send(Ok(Change::Missed)).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(get(&store, "copy"), None);
        *fake.silent.lock().unwrap() = false;
        store.refresh(&device).await.unwrap();
        assert_eq!(get(&store, "copy"), Some(true));

        // Not known if it changes along with a setting, also if there is no
        // other value to read.
        *fake.silent.lock().unwrap() = true;
        store.set(&device, &id("on"), Value::Bool(false)).await.unwrap();
        assert_eq!(get(&store, "on"), Some(false));
        assert_eq!(get(&store, "copy"), None);

        *fake.silent.lock().unwrap() = false;
        store.refresh(&device).await.unwrap();
        assert_eq!(get(&store, "copy"), Some(false));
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

    /// Not reported as up to date if something has been missed while reading
    /// the values for the first time.
    #[tokio::test(start_paused = true)]
    async fn test_missed_while_connecting() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        *fake.delay.lock().unwrap() = Duration::from_secs(1);

        let sender = connect(&fake);
        let change = async {
            tokio::time::sleep(Duration::from_millis(2500)).await;
            *fake.on.lock().unwrap() = true;
            sender.unbounded_send(Ok(Change::Missed)).unwrap();
        };

        let (_task, ()) = tokio::join!(sync(&store, &device), change);
        assert_eq!(get(&store, "on"), Some(true));
        assert_eq!(get(&store, "copy"), Some(true));
    }

    /// Values and battery levels read earlier do not replace newer ones, no
    /// matter what arrives first.
    #[tokio::test(start_paused = true)]
    async fn test_read_order() {
        let battery = Battery { levels: Vec::new() };
        let fake = Arc::new(Fake { battery: Some(battery), ..Default::default() });
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        let copy = [id("copy")];

        *fake.delay.lock().unwrap() = Duration::from_secs(2);
        let newer = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            *fake.on.lock().unwrap() = true;
            *fake.delay.lock().unwrap() = Duration::ZERO;
            store.read(&device, &copy, Silent::Keep).await.unwrap();
            assert_eq!(get(&store, "copy"), Some(true));

            let level = BatteryLevel { part: Part::Left, percent: Some(50), charging: None, remaining: None };
            let battery = Battery { levels: vec![level] };
            store.update_battery(battery.clone());
            battery
        };

        let (first, second, newer) = tokio::join!(store.read(&device, &copy, Silent::Keep), store.read_battery(&device), newer);
        first.unwrap();
        second.unwrap();
        assert_eq!(get(&store, "copy"), Some(true));
        assert_eq!(store.snapshot().battery(), Some(&newer));
    }

    /// Nothing read via a connection that has been replaced is used.
    #[tokio::test(start_paused = true)]
    async fn test_read_via_old_connection() {
        let old = Arc::new(Fake { battery: Some(Battery { levels: Vec::new() }), ..Default::default() });
        *old.on.lock().unwrap() = true;
        let old_device = Device::new("test", old);

        let new = Arc::new(Fake::default());
        let device = Device::new("test", new.clone());
        let store = store(&device).await;
        let _sender = connect(&new);
        let _task = sync(&store, &device).await;

        store.refresh(&old_device).await.unwrap();
        assert_eq!(get(&store, "copy"), Some(false));
        assert_eq!(store.snapshot().battery(), None);
    }

    /// Refreshing is completed in the background, for others waiting for it.
    #[tokio::test(start_paused = true)]
    async fn test_refresh_dropped() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;

        *fake.delay.lock().unwrap() = Duration::from_secs(1);
        assert!(tokio::time::timeout(Duration::from_millis(500), store.refresh(&device)).await.is_err());
        tokio::time::sleep(Duration::from_secs(60)).await;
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

        // Read again, as the order is not known otherwise.
        let set = store.set(&device, &on, Value::Bool(true));
        let change = async {
            sleep(Duration::from_secs(1)).await;
            sender.unbounded_send(Ok(property("on", Some(true)))).unwrap();
            sender.unbounded_send(Ok(property("on", Some(false)))).unwrap();
        };

        let (result, ()) = tokio::join!(set, change);
        result.unwrap();
        assert_eq!(get(&store, "on"), Some(true));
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

    /// Same if the change succeeds, but the device has another value by now.
    #[tokio::test(start_paused = true)]
    async fn test_set_succeeds_via_old_connection() {
        use tokio::time::sleep;

        let old = Arc::new(Fake::default());
        let old_device = Device::new("test", old.clone());
        let store = store(&old_device).await;
        let sender = connect(&old);
        let task = sync(&store, &old_device).await;
        *old.set_delay.lock().unwrap() = Duration::from_secs(5);

        let set = store.set(&old_device, &id("on"), Value::Bool(true));
        let reconnect = async {
            sleep(Duration::from_secs(1)).await;
            drop(sender);
            assert!(task.await.unwrap().is_connection_lost());

            // Still reading the values when setting succeeds.
            let new = Arc::new(Fake::default());
            *new.delay.lock().unwrap() = Duration::from_secs(3);
            let device = Device::new("test", new.clone());
            let _sender = connect(&new);
            let _task = sync(&store, &device).await;
            assert_eq!(get(&store, "on"), Some(false));
        };

        let (result, ()) = tokio::join!(set, reconnect);
        result.unwrap();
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

    /// The order is the one of the calls, also if the futures are not polled, and
    /// the value is pending right away.
    #[tokio::test(start_paused = true)]
    async fn test_order_of_calls() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        store.refresh(&device).await.unwrap();

        *fake.set_delay.lock().unwrap() = Duration::from_secs(1);
        let pending = |id| store.snapshot().property(&id).unwrap().pending.clone();

        let first = store.set(&device, &id("on"), Value::Bool(true));
        assert_eq!(pending(id("on")), Some(Value::Bool(true)));
        let second = store.set(&device, &id("on"), Value::Bool(false));
        assert_eq!(pending(id("on")), Some(Value::Bool(false)));

        let (second, first) = tokio::join!(second, first);
        assert!(matches!((first, second), (Err(Error::Cancelled), Ok(()))));
        assert_eq!(*fake.sent.lock().unwrap(), [("set", Value::Bool(false))]);
        assert_eq!(pending(id("on")), None);

        // Same for previews, which are also discarded by a later change.
        fake.sent.lock().unwrap().clear();
        let preview = |on| store.preview(&device, &id("write-only"), Value::Bool(on));
        let (first, second) = (preview(true), preview(false));
        let (second, first) = tokio::join!(second, first);
        assert!(matches!((first, second), (Err(Error::Cancelled), Ok(()))));

        // Discarded if dropped right away.
        let first = preview(true);
        drop(store.set(&device, &id("write-only"), Value::Bool(true)));
        assert!(matches!(first.await, Err(Error::Cancelled)));
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(pending(id("write-only")), None);
        assert_eq!(*fake.sent.lock().unwrap(), [("preview", Value::Bool(false))]);

        // A preview is applied after an earlier change, which does not have to
        // be polled for that.
        fake.sent.lock().unwrap().clear();
        let set = store.set(&device, &id("write-only"), Value::Bool(true));
        preview(false).await.unwrap();
        set.await.unwrap();
        assert_eq!(*fake.sent.lock().unwrap(), [("set", Value::Bool(true)), ("preview", Value::Bool(false))]);

        // Same if it is one of a setting that changes along with it, but without
        // waiting until everything has been read again.
        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        *fake.delay.lock().unwrap() = Duration::from_secs(10);
        let start = tokio::time::Instant::now();
        let set = store.set(&device, &id("on"), Value::Bool(true));
        store.preview(&device, &id("curve"), Value::Bool(true)).await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        set.await.unwrap();
        *fake.delay.lock().unwrap() = Duration::ZERO;

        // Changes of settings that change along with each other are also made
        // in the order of the calls, so that the last one stays.
        fake.sent.lock().unwrap().clear();
        let first = store.set(&device, &id("curve"), Value::Bool(true));
        tokio::time::sleep(Duration::from_millis(100)).await;
        let second = store.set(&device, &id("curve"), Value::Bool(false));
        let last = store.set(&device, &id("on"), Value::Bool(true));
        assert!(matches!(tokio::join!(first, second, last), (Ok(()), Ok(()), Ok(()))));
        let set = |on| ("set", Value::Bool(on));
        assert_eq!(*fake.sent.lock().unwrap(), [set(true), set(false), set(true)]);
        assert_eq!(get(&store, "on"), Some(true));

        // Also if one of them is being previewed.
        let start = tokio::time::Instant::now();
        let preview = store.preview(&device, &id("curve"), Value::Bool(true));
        tokio::time::sleep(Duration::from_millis(100)).await;
        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        preview.await.unwrap();

        // A preview is discarded if it is dropped while waiting.
        fake.sent.lock().unwrap().clear();
        let set = store.set(&device, &id("write-only"), Value::Bool(true));
        let preview = store.preview(&device, &id("write-only"), Value::Bool(false));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(pending(id("write-only")), Some(Value::Bool(true)));
        drop(preview);
        set.await.unwrap();
        store.wait_for_changes().await;
        assert_eq!(*fake.sent.lock().unwrap(), [("set", Value::Bool(true))]);
    }

    /// Only the latest value is set if the device is still busy. It is shown
    /// as pending until then.
    #[tokio::test(start_paused = true)]
    async fn test_set_latest() {
        use tokio::time::sleep;

        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        store.refresh(&device).await.unwrap();

        *fake.set_delay.lock().unwrap() = Duration::from_secs(2);

        let state = || store.snapshot().property(&id("on")).unwrap().clone();
        let set = |value| tokio::spawn({
            let (store, device) = (store.clone(), device.clone());
            async move { store.set(&device, &id("on"), Value::Bool(value)).await }
        });

        assert_eq!(state().pending, None);
        assert_eq!(state().shown(), Some(&Value::Bool(false)));

        let mut tasks = Vec::new();
        for value in [true, false, true, false] {
            tasks.push(set(value));
            sleep(Duration::from_millis(100)).await;
            assert_eq!(state().pending, Some(Value::Bool(value)));
            assert_eq!(state().value, Some(Value::Bool(false)));
        }

        // The first one has been applied, but is replaced already.
        sleep(Duration::from_secs(2)).await;
        assert_eq!(state().value, Some(Value::Bool(true)));
        assert_eq!(state().shown(), Some(&Value::Bool(false)));

        let mut results = Vec::new();
        for task in tasks {
            results.push(task.await.unwrap());
        }

        assert!(matches!(results[..], [Ok(()), Err(Error::Cancelled), Err(Error::Cancelled), Ok(())]));
        assert_eq!(*fake.sent.lock().unwrap(), [("set", Value::Bool(true)), ("set", Value::Bool(false))]);
        assert_eq!(state().value, Some(Value::Bool(false)));
        assert_eq!(state().pending, None);

        // Not pending any more if it fails, or is not sent at all.
        *fake.set_fails.lock().unwrap() = true;
        let task = set(true);
        sleep(Duration::from_secs(1)).await;
        *fake.on.lock().unwrap() = false;
        assert!(task.await.unwrap().is_err());
        assert_eq!(state().pending, None);
        assert_eq!(state().value, Some(Value::Bool(false)));

        let err = store.set(&device, &id("on"), Value::Text("on".into())).await.unwrap_err();
        assert!(matches!(err, Error::InvalidValue));
        assert_eq!(state().pending, None);
    }

    /// What a control shows never goes back to the previous value in between.
    #[tokio::test(start_paused = true)]
    async fn test_shown() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let store = Store::with_listener(device.describe().await.unwrap(), Box::new({
            let seen = seen.clone();
            move |snapshot| {
                let status = snapshot.property(&id("on")).unwrap();
                seen.lock().unwrap().push((status.value.clone(), status.pending.clone()));
            }
        }));
        store.refresh(&device).await.unwrap();

        let (on, off) = (Some(Value::Bool(true)), Some(Value::Bool(false)));

        // Both change at once.
        seen.lock().unwrap().clear();
        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        let shown = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(shown[..2], [(off.clone(), on.clone()), (on.clone(), None)]);

        // Read before it is not shown as pending any more.
        *fake.set_fails.lock().unwrap() = true;
        store.set(&device, &id("on"), Value::Bool(false)).await.unwrap_err();
        let shown = std::mem::take(&mut *seen.lock().unwrap());
        assert!(shown.iter().all(|(value, pending)| pending.as_ref().or(value.as_ref()) == off.as_ref()));
        assert_eq!(shown.last(), Some(&(off, None)));
    }

    /// Settings are checked again when it is their turn.
    #[tokio::test(start_paused = true)]
    async fn test_blocked_while_waiting() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        *fake.on.lock().unwrap() = true;
        store.refresh(&device).await.unwrap();
        *fake.set_delay.lock().unwrap() = Duration::from_secs(2);

        let (level, curve) = (id("level"), id("curve"));
        let later = async |delay| tokio::time::sleep(Duration::from_millis(delay)).await;

        let set = |delay| {
            let (store, device, level) = (&store, &device, &level);
            async move {
                later(delay).await;
                store.set(device, level, Value::Bool(true)).await
            }
        };
        let preview = |delay| {
            let (store, device, curve) = (&store, &device, &curve);
            async move {
                later(delay).await;
                store.preview(device, curve, Value::Bool(true)).await
            }
        };
        let change = async {
            later(1000).await;
            store.update(&id("on"), Some(Value::Bool(false)));
        };

        let (first, second, third, fourth, ()) = tokio::join!(set(0), set(100), preview(0), preview(100), change);
        assert!(first.is_ok() && third.is_ok());
        assert!(matches!(second, Err(Error::Blocked { .. })));
        assert!(matches!(fourth, Err(Error::Blocked { .. })));
        assert_eq!(fake.sent.lock().unwrap().len(), 2);
    }

    /// Values can only be previewed while this has an effect.
    #[tokio::test]
    async fn test_previewable() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        store.refresh(&device).await.unwrap();

        let previewable = |property| store.snapshot().property(&id(property)).unwrap().previewable;
        assert!(previewable("write-only"));
        assert!(!previewable("on"));
        assert!(!previewable("curve"));
        let err = store.preview(&device, &id("curve"), Value::Bool(true)).await.unwrap_err();
        assert!(matches!(err, Error::Blocked { reason, .. } if reason == "Not selected."));

        store.set(&device, &id("on"), Value::Bool(true)).await.unwrap();
        assert!(previewable("curve"));
        store.preview(&device, &id("curve"), Value::Bool(true)).await.unwrap();
    }

    /// Changing something related discards previews that are still waiting, but
    /// not the other way around.
    #[tokio::test(start_paused = true)]
    async fn test_preview_related() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        *fake.on.lock().unwrap() = true;
        store.refresh(&device).await.unwrap();
        *fake.set_delay.lock().unwrap() = Duration::from_secs(1);

        let (on, curve, value) = (id("on"), id("curve"), || Value::Bool(true));
        let after = async |delay| tokio::time::sleep(Duration::from_millis(delay)).await;

        let results = tokio::join!(
            store.preview(&device, &curve, value()),
            async { after(100).await; store.preview(&device, &curve, value()).await },
            async { after(200).await; store.set(&device, &on, value()).await },
        );
        assert!(matches!(results, (Ok(()), Err(Error::Cancelled), Ok(()))));

        let results = tokio::join!(
            store.set(&device, &curve, value()),
            async { after(100).await; store.set(&device, &curve, value()).await },
            async { after(200).await; store.preview(&device, &curve, value()).await },
        );
        assert!(matches!(results, (Ok(()), Ok(()), Ok(()))));
    }

    /// The device is not left in the middle of a preview.
    #[tokio::test(start_paused = true)]
    async fn test_preview_dropped() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        *fake.set_delay.lock().unwrap() = Duration::from_secs(1);

        let write_only = id("write-only");
        let preview = || store.preview(&device, &write_only, Value::Bool(true));
        assert!(tokio::time::timeout(Duration::from_millis(500), preview()).await.is_err());

        // Still waits for the first one.
        let start = tokio::time::Instant::now();
        preview().await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_millis(1500));
    }

    #[cfg(feature = "serde")]
    #[tokio::test]
    async fn test_serde() {
        use serde_json::json;

        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        store.refresh(&device).await.unwrap();

        let json = serde_json::to_value(store.snapshot()).unwrap();
        assert_eq!(json["current"], json!(false));
        assert_eq!(json["battery"], json!(null));
        assert_eq!(json["actions"], json!([{ "id": "action", "relevant": false }]));
        assert_eq!(json["monitors"], json!([{ "id": "monitor", "relevant": true }]));
        assert_eq!(json["properties"][5], json!({
            "id": "level",
            "value": null,
            "pending": null,
            "blocked": "Only while on.",
            "previewable": false,
            "relevant": true,
        }));
        assert_eq!(json["properties"][0]["value"], json!({ "bool": false }));
    }

    /// Previews follow the same rules, and never replace a value that is set
    /// after them.
    #[tokio::test(start_paused = true)]
    async fn test_preview() {
        use tokio::time::sleep;

        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        *fake.set_delay.lock().unwrap() = Duration::from_secs(1);

        let write_only = id("write-only");
        let preview = |delay, value| {
            let (store, device, id) = (&store, &device, &write_only);
            async move {
                sleep(Duration::from_millis(delay)).await;
                store.preview(device, id, Value::Bool(value)).await
            }
        };
        let set = async {
            sleep(Duration::from_millis(1300)).await;
            store.set(&device, &write_only, Value::Bool(true)).await
        };

        let results = tokio::join!(preview(0, true), preview(100, true), preview(200, false), preview(1200, false), set);
        assert!(matches!(results, (Ok(()), Err(Error::Cancelled), Ok(()), Err(Error::Cancelled), Ok(()))));

        let sent = [("preview", Value::Bool(true)), ("preview", Value::Bool(false)), ("set", Value::Bool(true))];
        assert_eq!(*fake.sent.lock().unwrap(), sent);

        let err = store.preview(&device, &id("on"), Value::Bool(true)).await.unwrap_err();
        assert!(matches!(err, Error::Unsupported));
    }

    /// Values are only read once more if refreshing repeatedly.
    #[tokio::test(start_paused = true)]
    async fn test_refresh_overlapping() {
        let fake = Arc::new(Fake::default());
        let device = Device::new("test", fake.clone());
        let store = store(&device).await;
        *fake.delay.lock().unwrap() = Duration::from_secs(1);

        let refresh = |delay| {
            let (store, device) = (&store, &device);
            async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                store.refresh(device).await.unwrap();
            }
        };

        let change = async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            *fake.on.lock().unwrap() = true;
        };

        tokio::join!(refresh(0), change, refresh(1600), refresh(1700), refresh(1800));
        assert_eq!(*fake.reads.lock().unwrap(), 2);
        assert_eq!(get(&store, "copy"), Some(true));

        store.refresh(&device).await.unwrap();
        assert_eq!(*fake.reads.lock().unwrap(), 3);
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
            _ = async { watch.wait_for(|s| s.is_current()).await.map(drop) } => {},
        }

        assert!(!store.snapshot().is_current());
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
        let relevant = || {
            let snapshot = store.snapshot();
            assert!(snapshot.monitor(&MONITOR).unwrap().relevant);

            let relevant = snapshot.property(&id("detail")).unwrap().relevant;
            assert_eq!(snapshot.action(&ACTION).unwrap().relevant, relevant);
            relevant
        };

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
