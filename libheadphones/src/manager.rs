//! Staying connected to all supported devices.
//!
//! The [`Manager`] connects to supported devices once they are connected to
//! this system, keeps their values up to date, and connects again if the
//! connection is lost. It never connects a device that is not connected to
//! this system, as it may be in use by another one.
//!
//! A user interface shows the [`Status`] of each [`ManagedDevice`], and updates
//! that when [`ManagedDevice::watch`] notifies about a change. Settings are
//! changed via [`ManagedDevice::set`].
//!
//! Devices stay in the list with their last known values while they are not
//! connected, for as long as they are paired with this system. The system does
//! not always know whether a device is supported before that is connected. So
//! applications should save the devices as [`KnownDevice`], and pass them to
//! [`Manager::new`] when started again.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::future::pending;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{BoxStream, FuturesUnordered};
use futures::{FutureExt, StreamExt};

use rfcomm::Address;

use tokio::sync::{mpsc, watch, Notify};
use tokio::time::{sleep, timeout};

use tokio_util::sync::CancellationToken;

use crate::action::Record;
use crate::backend::RecordStream;
use crate::description::Description;
use crate::registry::Found;
use crate::store::Snapshot;
use crate::value::Value;
use crate::{ActionId, Connection, Device, Error, MonitorId, PropertyId, Registry, Store};


/// Time limit for a single attempt to connect. The system usually gives up on
/// its own before that, but tries several times, which takes more than 10
/// seconds on macOS.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Time to wait before the first attempt, after a device has been connected to
/// the system. Both sides open their connections for audio at that time. The
/// device may never respond to ours if it gets in between, and macOS does not
/// allow another attempt until the device is disconnected in that case.
const SETTLE_DELAY: Duration = Duration::from_secs(2);

/// Time to wait before trying again. Devices tend to refuse new connections
/// for a couple of seconds after a connection has been reset.
const RETRY_DELAY: Duration = Duration::from_secs(3);

/// Upper limit for the time to wait, which is increased with each attempt.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

/// How often to try to find out whether a device is supported, if it is not in
/// the list yet. There may be other devices that never tell.
const MAX_IDENTIFY_TRIES: u32 = 5;


/// Stays connected to all supported devices while [`Self::run`] is running.
/// Cheap to clone, all clones share the same devices.
#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

struct Inner {
    system: Box<dyn System>,
    powered: watch::Sender<Option<bool>>,
    devices: watch::Sender<Vec<ManagedDevice>>,
}

/// A supported device, to be saved by applications, see [`Manager::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownDevice {
    pub address: Address,

    /// Name of the device, as known to the system.
    pub name: Option<String>,

    /// ID of the backend supporting the device, see
    /// [`Backend::id`](crate::Backend::id).
    pub backend: String,
}

impl Manager {
    /// Create a manager for the devices supported by the registry, starting
    /// with the given devices. Those without a backend are ignored, and those
    /// that are not paired any more are removed once running.
    pub fn new(registry: Registry, known: impl IntoIterator<Item = KnownDevice>) -> Self {
        let mut addresses = HashSet::new();

        let devices = known.into_iter()
            .filter(|known| addresses.insert(known.address))
            .filter_map(|known| {
                let backend = registry.backends().find(|b| b.id() == known.backend)?.id();
                Some(ManagedDevice::new(known.address, backend, known.name))
            })
            .collect();

        Self::with_system(Bluetooth { registry }, devices)
    }

    fn with_system(system: impl System + 'static, devices: Vec<ManagedDevice>) -> Self {
        let inner = Inner {
            system: Box::new(system),
            powered: watch::Sender::new(None),
            devices: watch::Sender::new(devices),
        };

        Self { inner: Arc::new(inner) }
    }

    /// The supported devices found so far, including those that are paired but
    /// not connected.
    pub fn devices(&self) -> Vec<ManagedDevice> {
        self.inner.devices.borrow().clone()
    }

    /// Watch the list of devices, starting with the current one. Does not
    /// notify about changes of the devices, see [`ManagedDevice::watch`].
    pub fn watch_devices(&self) -> watch::Receiver<Vec<ManagedDevice>> {
        self.inner.devices.subscribe()
    }

    /// The device with the given address, if it is in the list.
    pub fn device(&self, address: Address) -> Option<ManagedDevice> {
        self.inner.devices.borrow().iter().find(|d| d.address() == address).cloned()
    }

    /// Watch whether Bluetooth is turned on. `None` if this is not known, e.g.
    /// while waiting for the user to allow using Bluetooth.
    pub fn watch_powered(&self) -> watch::Receiver<Option<bool>> {
        self.inner.powered.subscribe()
    }

    /// Find devices and stay connected to them. Must be polled for the
    /// manager to work, e.g. by spawning it. Only run this once at a time.
    ///
    /// Continues while Bluetooth is turned off, and tries again after other
    /// errors if it has worked before. Only completes if Bluetooth cannot be
    /// used at all, e.g. with [`rfcomm::Error::PermissionDenied`]. Can be run
    /// again after that. Drop the future to disconnect from all devices.
    pub async fn run(&self) -> Result<Infallible, rfcomm::Error> {
        let _guard = StopGuard(self);
        let (tasks, new_tasks) = mpsc::unbounded_channel();

        tokio::select! {
            err = self.watch_system(tasks) => Err(err),
            () = run_all(new_tasks) => unreachable!("the other branch holds the sender"),
        }
    }

    /// Keep track of the devices connected to the system, and start a task for
    /// each of them.
    async fn watch_system<'a>(&'a self, tasks: mpsc::UnboundedSender<BoxFuture<'a, ()>>) -> rfcomm::Error {
        let mut connected: HashMap<Address, watch::Sender<Option<Arc<dyn Adapter>>>> = HashMap::new();

        watch_events(&*self.inner.system, |event| match event {
            SystemEvent::Powered(powered) => {
                self.inner.powered.send_replace(powered);
            },
            SystemEvent::Paired(paired) => {
                self.remove(|address| {
                    let connected = connected.get(&address).is_some_and(|c| c.borrow().is_some());
                    !connected && !paired.addresses.contains(&address)
                });

                for device in paired.supported {
                    self.add(&*device);
                }
            },
            SystemEvent::Connected(address, adapter) => {
                let sender = connected.entry(address).or_insert_with(|| {
                    let (sender, receiver) = watch::channel(None);
                    let _ = tasks.send(self.manage(address, receiver).boxed());
                    sender
                });

                sender.send_replace(Some(adapter));
            },
            SystemEvent::Disconnected(address) => {
                if let Some(sender) = connected.get(&address) {
                    sender.send_replace(None);
                }
            },
        }).await
    }

    /// Stay connected to a device whenever it is connected to the system.
    async fn manage(&self, address: Address, mut adapter: watch::Receiver<Option<Arc<dyn Adapter>>>) {
        loop {
            let current = adapter.borrow_and_update().clone();

            let stay_connected = async {
                if let Some(current) = current {
                    self.stay_connected(address, current).await;
                }

                // Not connected, or not supported.
                pending::<()>().await
            };

            // Any change means that the device has been disconnected in the
            // meantime, even if it is connected again already.
            tokio::select! {
                () = stay_connected => {},
                changed = adapter.changed() => if changed.is_err() { return },
            }
        }
    }

    /// Stay connected to a device while it is connected to the system. Only
    /// returns if the device is not supported.
    async fn stay_connected(&self, address: Address, adapter: Arc<dyn Adapter>) {
        let settled = sleep(SETTLE_DELAY);

        // Not in the list yet if it has not been connected before.
        let guard = self.device(address).map(ConnectGuard::new);

        let mut backoff = Backoff::new(guard.as_ref().map(|guard| &guard.0));
        let mut tries = 0;

        let target = loop {
            let err = match adapter.identify(address).await {
                Ok(Some(target)) => break target,
                Ok(None) => {
                    tracing::debug!(%address, "device not supported");
                    return;
                },
                Err(err) => err,
            };

            tracing::debug!(%address, "failed to get device info: {err}");
            tries += 1;

            if guard.is_none() && tries >= MAX_IDENTIFY_TRIES {
                return;
            }

            backoff.failed(Error::bluetooth(err)).await;
        };

        let managed = self.add(&*target);
        let _guard = guard.unwrap_or_else(|| ConnectGuard::new(managed.clone()));

        settled.await;

        let mut backoff = Backoff::new(Some(&managed));
        loop {
            // Closes the connection before waiting below, so that others can
            // use the device in the meantime.
            let err = {
                let (device, driver) = connect(&*target, &mut backoff).await;
                managed.connected();

                tokio::select! {
                    res = driver => res.err().unwrap_or(Error::ConnectionLost(None)),
                    err = managed.sync(&device) => err,
                    () = managed.retry_requested() => Error::ConnectionLost(None),
                }
            };

            if managed.status().state.is_ready() {
                tracing::debug!(%address, "connection lost: {err}");
                managed.disconnected(State::Connecting { error: None });

                backoff = Backoff::new(Some(&managed));
                sleep(RETRY_DELAY).await;
            } else {
                // Wait longer each time, as this may never succeed.
                tracing::debug!(%address, "failed to read values: {err}");
                backoff.failed(err).await;
            }
        }
    }

    /// Add a device, or update the one in the list.
    fn add(&self, target: &dyn Target) -> ManagedDevice {
        if let Some(device) = self.device(target.address()) {
            device.rename(target.name());
            return device;
        }

        let device = ManagedDevice::new(target.address(), target.backend(), target.name());
        self.inner.devices.send_modify(|devices| devices.push(device.clone()));
        device
    }

    /// Remove the matching devices from the list.
    fn remove(&self, filter: impl Fn(Address) -> bool) {
        self.inner.devices.send_if_modified(|devices| {
            let count = devices.len();
            devices.retain(|device| !filter(device.address()));
            devices.len() != count
        });
    }
}

impl std::fmt::Debug for Manager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Manager")
            .field("powered", &*self.inner.powered.borrow())
            .field("devices", &self.devices())
            .finish()
    }
}

/// Updates the state when the manager stops running.
struct StopGuard<'a>(&'a Manager);

impl Drop for StopGuard<'_> {
    fn drop(&mut self) {
        self.0.inner.powered.send_replace(None);
    }
}

/// Updates the state of a device while the manager tries to stay connected to
/// it, and when it stops doing so.
struct ConnectGuard(ManagedDevice);

impl ConnectGuard {
    fn new(device: ManagedDevice) -> Self {
        device.disconnected(State::Connecting { error: None });
        Self(device)
    }
}

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        self.0.disconnected(State::Disconnected);
    }
}


/// Whether the [`Manager`] is connected to a device.
#[derive(Debug, Clone)]
pub enum State {
    /// The device is not connected to this system.
    Disconnected,

    /// The device is connected to this system, and the manager is connecting
    /// to it or reading its values. Also after the connection has been lost, as
    /// long as the device stays connected to this system.
    Connecting {
        /// Why the last attempt has failed, if there was one.
        error: Option<Arc<Error>>,
    },

    /// The last attempt to connect or to read the values has failed. The
    /// manager tries again after a while, or right away when calling
    /// [`ManagedDevice::retry`].
    Failed {
        /// Why it has failed, e.g. [`Error::NotAccepted`] if the device may be
        /// in use by another app.
        error: Arc<Error>,
    },

    /// The values are up to date, and the device can be used.
    Ready,
}

impl State {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }

    /// Why the last attempt to connect has failed, also while trying again.
    pub fn error(&self) -> Option<&Arc<Error>> {
        match self {
            Self::Connecting { error } => error.as_ref(),
            Self::Failed { error } => Some(error),
            Self::Disconnected | Self::Ready => None,
        }
    }
}

/// Current status of a [`ManagedDevice`], with everything a user interface
/// shows about it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Status {
    /// Name of the device, as known to the system.
    pub name: Option<String>,

    pub state: State,

    /// What the device is and has, with the last known values. `None` until
    /// the manager has connected to the device for the first time.
    ///
    /// The description may change when connecting again, e.g. after a firmware
    /// update.
    pub snapshot: Option<Snapshot>,
}

/// A device of a [`Manager`]. Cheap to clone, all clones share the same status.
///
/// Everything that needs the device fails with [`Error::NotConnected`] unless
/// it is [`State::Ready`].
#[derive(Clone)]
pub struct ManagedDevice {
    inner: Arc<ManagedInner>,
}

struct ManagedInner {
    address: Address,
    backend: &'static str,
    status: watch::Sender<Status>,

    /// Kept when the connection is lost, to continue with the same values.
    store: Mutex<Option<Store>>,

    /// The current connection. Only to be used while [`State::Ready`].
    device: Mutex<Option<Device>>,

    /// Notified to try again right away.
    retry: Notify,
}

impl ManagedDevice {
    fn new(address: Address, backend: &'static str, name: Option<String>) -> Self {
        let status = Status { name, state: State::Disconnected, snapshot: None };

        let inner = ManagedInner {
            address,
            backend,
            status: watch::Sender::new(status),
            store: Mutex::new(None),
            device: Mutex::new(None),
            retry: Notify::new(),
        };

        Self { inner: Arc::new(inner) }
    }

    pub fn address(&self) -> Address {
        self.inner.address
    }

    /// ID of the backend supporting the device, see
    /// [`Backend::id`](crate::Backend::id).
    pub fn backend(&self) -> &'static str {
        self.inner.backend
    }

    /// The current status.
    pub fn status(&self) -> Status {
        self.inner.status.borrow().clone()
    }

    /// Watch the status, starting with the current one. Notifies about any
    /// change, including of values and of whether settings can be changed.
    ///
    /// Do not hold a borrowed status while calling other functions of the
    /// device, including the one returned by [`watch::Receiver::wait_for`].
    pub fn watch(&self) -> watch::Receiver<Status> {
        self.inner.status.subscribe()
    }

    /// What to save to have this device in the list from the start next time,
    /// see [`Manager::new`].
    pub fn known(&self) -> KnownDevice {
        KnownDevice {
            address: self.address(),
            name: self.status().name,
            backend: self.backend().to_string(),
        }
    }

    /// Try to connect right away if the last attempt has failed, instead of
    /// waiting for a while, e.g. when the user asks for it. During an attempt,
    /// this applies in case that it fails.
    ///
    /// Connects again if the device is [`State::Ready`], e.g. if it does not
    /// respond any more.
    pub fn retry(&self) {
        self.inner.retry.notify_one();
    }

    /// Wait for a call of [`Self::retry`] once the device is ready. Before
    /// that, calls are for the next attempt.
    async fn retry_requested(&self) {
        // The sender is not dropped before this is.
        let _ = self.watch().wait_for(|status| status.state.is_ready()).await;

        self.forget_retry();
        self.inner.retry.notified().await;
    }

    /// Ignore calls of [`Self::retry`] until now.
    fn forget_retry(&self) {
        let _ = self.inner.retry.notified().now_or_never();
    }

    /// Change a setting, see [`Store::set`], which also completes the change if
    /// the future is dropped.
    pub async fn set(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        let (store, device) = self.connection()?;
        store.set(&device, id, value).await
    }

    /// Apply a value without storing it, e.g. while the user moves a slider,
    /// see [`Device::preview`]. Does not change the value in the status.
    pub async fn preview(&self, id: &PropertyId, value: Value) -> Result<(), Error> {
        self.device()?.preview(id, value).await
    }

    /// Read all values again, e.g. when a user interface is opened, see
    /// [`Store::refresh`]. Not needed after connecting. Connects again if the
    /// device does not respond.
    pub async fn refresh(&self) -> Result<(), Error> {
        let (store, device) = self.connection()?;
        let result = store.refresh(&device).await;

        // Unless this has happened already.
        if matches!(result, Err(Error::NoResponse))
            && self.device().is_ok_and(|current| current.is_same(&device))
        {
            tracing::debug!(address=%self.address(), "device does not respond, connecting again");
            self.retry();
        }

        result
    }

    /// Details about the device, e.g. firmware versions, see
    /// [`Device::details`].
    pub async fn details(&self) -> Result<Record, Error> {
        self.device()?.details().await
    }

    /// Run an action, see [`Device::run`].
    pub async fn run(&self, id: &ActionId, params: Record, stop: CancellationToken) -> Result<Record, Error> {
        self.device()?.run(id, params, stop).await
    }

    /// Start monitoring, see [`Device::monitor`].
    pub async fn monitor(&self, id: &MonitorId, params: Record, stop: CancellationToken) -> Result<RecordStream, Error> {
        self.device()?.monitor(id, params, stop).await
    }

    /// The connected device, for anything not covered here. Do not use it for
    /// changing settings, as the status would not be updated.
    pub fn device(&self) -> Result<Device, Error> {
        Ok(self.connection()?.1)
    }

    fn connection(&self) -> Result<(Store, Device), Error> {
        let ready = self.inner.status.borrow().state.is_ready();
        let store = self.inner.store.lock().unwrap().clone();
        let device = self.inner.device.lock().unwrap().clone();

        match (ready, store, device) {
            (true, Some(store), Some(device)) => Ok((store, device)),
            _ => Err(Error::NotConnected),
        }
    }

    /// Keep the values up to date until the connection is lost.
    async fn sync(&self, device: &Device) -> Error {
        let store = match device.describe().await {
            Ok(description) => self.store(description),
            Err(err) => return err,
        };

        *self.inner.device.lock().unwrap() = Some(device.clone());
        store.sync(device).await
    }

    /// The store for a device with the given description, with the last known
    /// values if that has not changed.
    fn store(&self, description: Arc<Description>) -> Store {
        let mut current = self.inner.store.lock().unwrap();

        if let Some(store) = &*current && *store.description() == description {
            return store.clone();
        }

        // The device owns the store.
        let inner = Arc::downgrade(&self.inner);
        let store = Store::with_listener(description, Box::new(move |snapshot| {
            if let Some(inner) = inner.upgrade() {
                inner.status.send_modify(|status| status.update(snapshot));
            }
        }));

        self.inner.status.send_modify(|status| status.snapshot = Some(store.snapshot()));
        *current = Some(store.clone());
        store
    }

    /// Update the state to one without a connection.
    fn disconnected(&self, state: State) {
        *self.inner.device.lock().unwrap() = None;
        self.inner.status.send_modify(|status| status.state = state);
    }

    /// An attempt to connect has succeeded. The values are read next.
    fn connected(&self) {
        self.inner.status.send_if_modified(|status| match &mut status.state {
            State::Connecting { error } => error.take().is_some(),
            State::Disconnected | State::Failed { .. } | State::Ready => false,
        });
    }

    fn rename(&self, name: Option<String>) {
        self.inner.status.send_if_modified(|status| {
            let changed = name.is_some() && status.name != name;
            if changed {
                status.name = name;
            }
            changed
        });
    }
}

impl Status {
    /// Update the values. The device is ready once these are up to date.
    fn update(&mut self, snapshot: &Snapshot) {
        // A change may still be completed after the store has been replaced.
        let is_current = self.snapshot.as_ref()
            .is_some_and(|current| Arc::ptr_eq(current.description(), snapshot.description()));

        if !is_current {
            return;
        }

        if snapshot.is_connected() {
            self.state = State::Ready;
        }
        self.snapshot = Some(snapshot.clone());
    }
}

impl std::fmt::Debug for ManagedDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let status = self.status();

        f.debug_struct("ManagedDevice")
            .field("address", &self.address())
            .field("backend", &self.backend())
            .field("name", &status.name)
            .field("state", &status.state)
            .finish()
    }
}


/// Connect to a device again, see [`Found::reconnect`].
pub(crate) async fn reconnect(found: &Found) -> Result<Connection, rfcomm::Error> {
    reconnect_with(&Bluetooth { registry: Registry::new() }, found).await
}

async fn reconnect_with(system: &dyn System, target: &dyn Target) -> Result<Connection, rfcomm::Error> {
    let (sender, mut connected) = watch::channel(false);

    let watch = watch_events(system, |event| match event {
        SystemEvent::Connected(address, _) if address == target.address() => {
            sender.send_replace(true);
        },
        SystemEvent::Disconnected(address) if address == target.address() => {
            sender.send_replace(false);
        },
        _ => {},
    });

    let connect = async {
        loop {
            // The sender is not dropped before this is.
            let _ = connected.wait_for(|connected| *connected).await;

            let connect = async {
                sleep(RETRY_DELAY).await;
                connect(target, &mut Backoff::new(None)).await
            };

            tokio::select! {
                connection = connect => return connection,
                _ = connected.wait_for(|connected| !*connected) => {},
            }
        }
    };

    tokio::select! {
        err = watch => Err(err),
        connection = connect => Ok(connection),
    }
}

/// Connect to a device that is connected to the system, trying until it
/// succeeds.
async fn connect(target: &dyn Target, backoff: &mut Backoff<'_>) -> Connection {
    let address = target.address();

    loop {
        let err = match timeout(CONNECT_TIMEOUT, target.connect()).await {
            Ok(Ok(connection)) => return connection,
            Ok(Err(err)) => err,
            Err(_) => Error::not_accepted(rfcomm::Error::Timeout),
        };

        tracing::debug!(%address, "failed to connect: {err}");
        backoff.failed(err).await;
    }
}

/// Increasing time to wait between attempts.
struct Backoff<'a> {
    delay: Duration,

    /// The device to connect to, if it is managed.
    device: Option<&'a ManagedDevice>,
}

impl<'a> Backoff<'a> {
    fn new(device: Option<&'a ManagedDevice>) -> Self {
        if let Some(device) = device {
            device.forget_retry();
        }

        Self { delay: RETRY_DELAY, device }
    }

    /// Report the error of a failed attempt, and wait before the next one. Ends
    /// early when calling [`ManagedDevice::retry`], and starts over with a
    /// short delay after that.
    async fn failed(&mut self, err: Error) {
        let Some(device) = self.device else { return self.wait().await };

        let error = Arc::new(err);
        device.disconnected(State::Failed { error: error.clone() });

        tokio::select! {
            () = device.inner.retry.notified() => self.delay = RETRY_DELAY,
            () = self.wait() => {},
        }

        device.disconnected(State::Connecting { error: Some(error) });
    }

    async fn wait(&mut self) {
        sleep(self.delay).await;
        self.delay = (self.delay * 2).min(MAX_RETRY_DELAY);
    }
}

/// Run all tasks received, until the sender is dropped.
async fn run_all(mut receiver: mpsc::UnboundedReceiver<BoxFuture<'_, ()>>) {
    let mut tasks = FuturesUnordered::new();

    loop {
        tokio::select! {
            task = receiver.recv() => match task {
                Some(task) => tasks.push(task),
                None => return,
            },
            Some(()) = tasks.next() => {},
        }
    }
}


/// Bluetooth of the system, replaced for tests.
trait System: Send + Sync {
    /// Access the adapter and the events of its devices, see
    /// [`rfcomm::Session::events`].
    fn open(&self) -> BoxFuture<'_, Result<Opened, rfcomm::Error>>;

    /// See [`rfcomm::wait_powered_on`].
    fn wait_powered_on(&self) -> BoxFuture<'_, Result<(), rfcomm::Error>>;
}

type Opened = (Arc<dyn Adapter>, BoxStream<'static, rfcomm::Event>);

/// The Bluetooth adapter, while turned on.
trait Adapter: Send + Sync {
    /// The devices paired with the system.
    fn paired(&self) -> BoxFuture<'_, Result<Paired, rfcomm::Error>>;

    /// Check whether a connected device is supported.
    fn identify(&self, address: Address) -> BoxFuture<'_, Result<Option<Box<dyn Target>>, rfcomm::Error>>;
}

/// A supported device to connect to.
trait Target: Send + Sync {
    fn address(&self) -> Address;
    fn name(&self) -> Option<String>;
    fn backend(&self) -> &'static str;
    fn connect(&self) -> BoxFuture<'_, Result<Connection, Error>>;
}

#[derive(Default)]
struct Paired {
    /// All paired devices.
    addresses: HashSet<Address>,

    /// The ones that are known to be supported.
    supported: Vec<Box<dyn Target>>,
}

enum SystemEvent {
    /// Whether Bluetooth is turned on, if known.
    Powered(Option<bool>),

    /// The paired devices, which may have changed.
    Paired(Paired),

    Connected(Address, Arc<dyn Adapter>),
    Disconnected(Address),
}

/// Report the events of the system, including when Bluetooth is turned off and
/// on. Returns the error if it cannot be used at all. Tries again after errors
/// that may be temporary, e.g. while the Bluetooth service restarts.
async fn watch_events(system: &dyn System, mut report: impl FnMut(SystemEvent)) -> rfcomm::Error {
    let mut worked = false;
    let mut backoff = Backoff::new(None);

    loop {
        let err = match system.open().await {
            Ok((adapter, events)) => {
                worked = true;
                backoff = Backoff::new(None);

                report(SystemEvent::Powered(Some(true)));
                watch_devices(adapter, events, &mut report).await;
                continue;
            },
            Err(rfcomm::Error::PoweredOff) => {
                worked = true;

                report(SystemEvent::Powered(Some(false)));
                match system.wait_powered_on().await {
                    Ok(()) => continue,
                    Err(err) => err,
                }
            },
            Err(err) => err,
        };

        if !worked || matches!(err, rfcomm::Error::PermissionDenied) {
            return err;
        }

        tracing::warn!("failed to access Bluetooth, trying again: {err}");
        report(SystemEvent::Powered(None));
        backoff.wait().await;
    }
}

/// Report the events of the devices until Bluetooth is turned off.
async fn watch_devices(
    adapter: Arc<dyn Adapter>,
    mut events: BoxStream<'static, rfcomm::Event>,
    report: &mut impl FnMut(SystemEvent),
) {
    loop {
        // Check this after any event, as devices stay in the list while they are
        // connected, even if they have been unpaired.
        match adapter.paired().await {
            Ok(paired) => report(SystemEvent::Paired(paired)),
            Err(err) => tracing::debug!("failed to get paired devices: {err}"),
        }

        match events.next().await {
            Some(rfcomm::Event::Connected(address)) => report(SystemEvent::Connected(address, adapter.clone())),
            Some(rfcomm::Event::Disconnected(address)) => report(SystemEvent::Disconnected(address)),
            // Including `PairedChanged`, see above.
            Some(_) => {},
            None => return,
        }
    }
}


/// The actual system.
struct Bluetooth {
    registry: Registry,
}

struct BluetoothAdapter {
    session: rfcomm::Session,
    registry: Registry,
}

impl System for Bluetooth {
    fn open(&self) -> BoxFuture<'_, Result<Opened, rfcomm::Error>> {
        async move {
            let session = rfcomm::Session::new().await?;
            let events = session.events().await?.boxed();
            let adapter = BluetoothAdapter { session, registry: self.registry.clone() };

            Ok((Arc::new(adapter) as Arc<dyn Adapter>, events))
        }.boxed()
    }

    fn wait_powered_on(&self) -> BoxFuture<'_, Result<(), rfcomm::Error>> {
        rfcomm::wait_powered_on().boxed()
    }
}

impl Adapter for BluetoothAdapter {
    fn paired(&self) -> BoxFuture<'_, Result<Paired, rfcomm::Error>> {
        async move {
            let mut paired = Paired::default();

            for device in self.session.paired_devices().await? {
                paired.addresses.insert(device.address());

                // Skip devices that have been removed in the meantime.
                if let Ok(info) = device.info().await
                    && let Some(found) = self.registry.found(device, info)
                {
                    paired.supported.push(Box::new(found));
                }
            }

            Ok(paired)
        }.boxed()
    }

    fn identify(&self, address: Address) -> BoxFuture<'_, Result<Option<Box<dyn Target>>, rfcomm::Error>> {
        async move {
            let device = self.session.device(address)?;
            let info = device.info().await?;
            let found = self.registry.identify_connected(device, info).await?;

            Ok(found.map(|found| Box::new(found) as Box<dyn Target>))
        }.boxed()
    }
}

impl Target for Found {
    fn address(&self) -> Address {
        self.address()
    }

    fn name(&self) -> Option<String> {
        self.name().map(Into::into)
    }

    fn backend(&self) -> &'static str {
        self.backend.id()
    }

    fn connect(&self) -> BoxFuture<'_, Result<Connection, Error>> {
        self.connect().boxed()
    }
}


#[cfg(test)]
mod test {
    use std::any::Any;
    use std::sync::atomic::{AtomicU32, Ordering};

    use futures::channel::{mpsc, oneshot};
    use tokio::time::Instant;

    use crate::backend::DeviceOps;
    use crate::description::Description;
    use crate::info::Info;
    use crate::property::{Access, PropertyInfo};
    use crate::value::ValueKind;
    use crate::Model;

    use super::*;

    const HEADPHONES: Address = Address::new([0, 0, 0, 0, 0, 1]);
    const MOUSE: Address = Address::new([0, 0, 0, 0, 0, 2]);
    const ON: PropertyId = PropertyId::from_static("on");

    #[test]
    fn test_send() {
        fn check<T: Send + Sync>(_: &T) {}
        fn check_send<T: Send>(_: T) {}

        let manager = Manager::new(Registry::new(), []);
        check(&manager);
        check_send(manager.run());
    }

    /// System with supported headphones, and a mouse that is not supported.
    #[derive(Clone, Default)]
    struct Fake(Arc<FakeState>);

    #[derive(Default)]
    struct FakeState {
        powered: watch::Sender<bool>,
        denied: Mutex<bool>,
        events: Mutex<Option<mpsc::UnboundedSender<rfcomm::Event>>>,

        /// Whether the headphones are known to be supported while not connected.
        known: Mutex<bool>,

        /// Whether the headphones are not paired any more.
        unpaired: Mutex<bool>,

        /// Number of times accessing Bluetooth, identifying, connecting, or
        /// describing the device fails.
        open_failures: Mutex<u32>,
        identify_failures: Mutex<u32>,
        connect_failures: Mutex<u32>,
        describe_failures: Mutex<u32>,

        /// Whether connecting never completes.
        stuck: Mutex<bool>,

        /// Label of the property, to change the description.
        label: Mutex<String>,

        attempts: AtomicU32,
        value: Mutex<bool>,

        /// Time it takes to read the value, and whether this fails.
        delay: Mutex<Duration>,
        silent: Mutex<bool>,

        /// Drop to close the connection.
        connection: Mutex<Option<oneshot::Sender<()>>>,
    }

    impl Fake {
        fn power(&self, on: bool) {
            if !on {
                self.0.events.lock().unwrap().take();
            }
            self.0.powered.send_replace(on);
        }

        fn event(&self, event: rfcomm::Event) {
            self.0.events.lock().unwrap().as_ref().unwrap().unbounded_send(event).unwrap();
        }

        fn close(&self) {
            self.0.connection.lock().unwrap().take().expect("not connected");
        }

        /// Whether the connection is still in use.
        fn is_open(&self) -> bool {
            self.0.connection.lock().unwrap().as_ref().is_some_and(|c| !c.is_canceled())
        }

        fn attempts(&self) -> u32 {
            self.0.attempts.load(Ordering::Relaxed)
        }

        fn manager(&self) -> Manager {
            Manager::with_system(self.clone(), Vec::new())
        }
    }

    /// Whether to fail this time.
    fn fail(failures: &Mutex<u32>) -> bool {
        let mut failures = failures.lock().unwrap();
        let fail = *failures > 0;
        *failures = failures.saturating_sub(1);
        fail
    }

    impl System for Fake {
        fn open(&self) -> BoxFuture<'_, Result<Opened, rfcomm::Error>> {
            async move {
                if *self.0.denied.lock().unwrap() {
                    return Err(rfcomm::Error::PermissionDenied);
                }
                if fail(&self.0.open_failures) {
                    return Err(rfcomm::Error::Timeout);
                }
                if !*self.0.powered.borrow() {
                    return Err(rfcomm::Error::PoweredOff);
                }

                let (sender, receiver) = mpsc::unbounded();
                *self.0.events.lock().unwrap() = Some(sender);
                Ok((Arc::new(self.clone()) as Arc<dyn Adapter>, receiver.boxed()))
            }.boxed()
        }

        fn wait_powered_on(&self) -> BoxFuture<'_, Result<(), rfcomm::Error>> {
            async move {
                self.0.powered.subscribe().wait_for(|on| *on).await.unwrap();
                Ok(())
            }.boxed()
        }
    }

    impl Adapter for Fake {
        fn paired(&self) -> BoxFuture<'_, Result<Paired, rfcomm::Error>> {
            async move {
                if !*self.0.powered.borrow() {
                    return Err(rfcomm::Error::PoweredOff);
                }

                let mut paired = Paired::default();
                if !*self.0.unpaired.lock().unwrap() {
                    paired.addresses.insert(HEADPHONES);
                    if *self.0.known.lock().unwrap() {
                        paired.supported.push(Box::new(self.clone()));
                    }
                }
                Ok(paired)
            }.boxed()
        }

        fn identify(&self, address: Address) -> BoxFuture<'_, Result<Option<Box<dyn Target>>, rfcomm::Error>> {
            async move {
                if fail(&self.0.identify_failures) {
                    return Err(rfcomm::Error::Timeout);
                }
                Ok((address == HEADPHONES).then(|| Box::new(self.clone()) as Box<dyn Target>))
            }.boxed()
        }
    }

    impl Target for Fake {
        fn address(&self) -> Address {
            HEADPHONES
        }

        fn name(&self) -> Option<String> {
            Some("Headphones".into())
        }

        fn backend(&self) -> &'static str {
            "test"
        }

        fn connect(&self) -> BoxFuture<'_, Result<Connection, Error>> {
            async move {
                self.0.attempts.fetch_add(1, Ordering::Relaxed);

                if *self.0.stuck.lock().unwrap() {
                    pending::<()>().await;
                }
                if fail(&self.0.connect_failures) {
                    return Err(Error::NoResponse);
                }

                let (sender, receiver) = oneshot::channel();
                *self.0.connection.lock().unwrap() = Some(sender);

                let driver = async move {
                    let _ = receiver.await;
                    Ok(())
                };

                Ok((Device::new("test", self.clone()), Box::pin(driver) as crate::Driver))
            }.boxed()
        }
    }

    impl DeviceOps for Fake {
        fn vendor(&self) -> &dyn Any {
            &()
        }

        fn describe(&self) -> BoxFuture<'_, Result<Description, Error>> {
            if fail(&self.0.describe_failures) {
                return async { Err(Error::NoResponse) }.boxed();
            }

            let description = Description {
                vendor: "test".into(),
                model: Model::Known("test".into()),
                form_factor: None,
                properties: vec![PropertyInfo::new(
                    ON,
                    Info::new(self.0.label.lock().unwrap().clone()),
                    ValueKind::Switch,
                    Access::SETTING,
                )],
                actions: Vec::new(),
                monitors: Vec::new(),
                details: Vec::new(),
                groups: Vec::new(),
            };

            async { Ok(description) }.boxed()
        }

        fn get<'a>(&'a self, _property: &'a PropertyInfo) -> BoxFuture<'a, Result<Value, Error>> {
            async move {
                let delay = *self.0.delay.lock().unwrap();
                sleep(delay).await;

                if *self.0.silent.lock().unwrap() {
                    return Err(Error::NoResponse);
                }
                Ok(Value::Bool(*self.0.value.lock().unwrap()))
            }.boxed()
        }

        fn set<'a>(&'a self, _property: &'a PropertyInfo, value: Value) -> BoxFuture<'a, Result<(), Error>> {
            *self.0.value.lock().unwrap() = value == Value::Bool(true);
            async { Ok(()) }.boxed()
        }
    }

    /// Start a manager with Bluetooth turned on.
    async fn start(fake: &Fake) -> (Manager, tokio::task::JoinHandle<rfcomm::Error>) {
        fake.power(true);

        let manager = fake.manager();
        let task = tokio::spawn({
            let manager = manager.clone();
            async move { match manager.run().await { Err(err) => err } }
        });

        manager.watch_powered().wait_for(|p| *p == Some(true)).await.unwrap();
        (manager, task)
    }

    async fn first_device(manager: &Manager) -> ManagedDevice {
        manager.watch_devices().wait_for(|d| !d.is_empty()).await.unwrap()[0].clone()
    }

    async fn wait(device: &ManagedDevice, state: fn(&State) -> bool) -> Status {
        device.watch().wait_for(|s| state(&s.state)).await.unwrap().clone()
    }

    fn value(status: &Status) -> Option<Value> {
        status.snapshot.as_ref().unwrap().value(&ON).cloned()
    }

    fn ready(state: &State) -> bool {
        state.is_ready()
    }

    fn connecting(state: &State) -> bool {
        matches!(state, State::Connecting { .. })
    }

    fn failed(state: &State) -> bool {
        matches!(state, State::Failed { .. })
    }

    fn disconnected(state: &State) -> bool {
        matches!(state, State::Disconnected)
    }

    #[tokio::test(start_paused = true)]
    async fn test_connect() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;

        // Devices that are not supported are not listed.
        fake.event(rfcomm::Event::Connected(MOUSE));
        fake.event(rfcomm::Event::Connected(HEADPHONES));

        let device = first_device(&manager).await;
        assert_eq!(device.address(), HEADPHONES);

        let status = wait(&device, ready).await;
        assert_eq!(status.name.as_deref(), Some("Headphones"));
        assert_eq!(value(&status), Some(Value::Bool(false)));

        device.set(&ON, Value::Bool(true)).await.unwrap();
        assert!(*fake.0.value.lock().unwrap());
        assert_eq!(value(&device.status()), Some(Value::Bool(true)));

        // Changed by something else, which is not reported.
        *fake.0.value.lock().unwrap() = false;
        device.refresh().await.unwrap();
        assert_eq!(value(&device.status()), Some(Value::Bool(false)));
        device.set(&ON, Value::Bool(true)).await.unwrap();

        // The connection is closed, but the values are kept.
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        let status = wait(&device, disconnected).await;
        assert!(!fake.is_open());
        assert!(!status.snapshot.as_ref().unwrap().is_connected());
        assert_eq!(value(&status), Some(Value::Bool(true)));

        // Cannot be used until it is connected again.
        assert!(matches!(device.device(), Err(Error::NotConnected)));
        assert!(matches!(device.set(&ON, Value::Bool(false)).await, Err(Error::NotConnected)));
        assert!(matches!(device.refresh().await, Err(Error::NotConnected)));
        assert!(matches!(device.details().await, Err(Error::NotConnected)));

        // Does not connect on its own, however long this takes.
        sleep(Duration::from_secs(3600)).await;
        assert_eq!(fake.attempts(), 1);

        // The last known values are kept until they have been read again.
        *fake.0.value.lock().unwrap() = false;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        assert_eq!(value(&wait(&device, connecting).await), Some(Value::Bool(true)));
        assert_eq!(value(&wait(&device, ready).await), Some(Value::Bool(false)));
        assert_eq!(manager.devices().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn test_reconnect() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        // Waits before the first attempt, and longer after each one.
        *fake.0.connect_failures.lock().unwrap() = 2;
        let start = Instant::now();
        fake.close();
        wait(&device, connecting).await;
        assert!(device.device().is_err());
        wait(&device, ready).await;
        assert_eq!(start.elapsed().as_secs(), 3 + 3 + 6);
        assert_eq!(fake.attempts(), 4);

        // An attempt in progress is aborted when the device is disconnected.
        *fake.0.stuck.lock().unwrap() = true;
        fake.close();
        wait(&device, connecting).await;
        sleep(Duration::from_secs(4)).await;
        assert_eq!(fake.attempts(), 5);
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        wait(&device, disconnected).await;
        sleep(Duration::from_secs(3600)).await;
        assert_eq!(fake.attempts(), 5);

        // Attempts that never complete are aborted as well.
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, connecting).await;
        sleep(SETTLE_DELAY + Duration::from_secs(1)).await;
        assert_eq!(fake.attempts(), 6);
        *fake.0.stuck.lock().unwrap() = false;
        wait(&device, ready).await;
        assert_eq!(fake.attempts(), 7);
    }

    /// Failed attempts are reported while trying again.
    #[tokio::test(start_paused = true)]
    async fn test_connect_error() {
        let fake = Fake::default();
        *fake.0.connect_failures.lock().unwrap() = 1;
        *fake.0.stuck.lock().unwrap() = true;

        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        assert!(wait(&device, connecting).await.state.error().is_none());

        // The attempt is aborted, e.g. as the device is in use.
        let status = wait(&device, failed).await;
        assert!(matches!(**status.state.error().unwrap(), Error::NotAccepted(_)));

        // Kept during the next attempt, and then replaced by the error of that.
        let status = wait(&device, connecting).await;
        assert!(matches!(**status.state.error().unwrap(), Error::NotAccepted(_)));
        *fake.0.delay.lock().unwrap() = Duration::from_secs(1);
        *fake.0.stuck.lock().unwrap() = false;
        device.watch().wait_for(|s| matches!(s.state.error().map(|e| &**e), Some(Error::NoResponse))).await.unwrap();

        // Cleared once connected, while still reading the values.
        let status = device.watch().wait_for(|s| s.state.error().is_none()).await.unwrap().clone();
        assert!(connecting(&status.state));
        assert!(wait(&device, ready).await.state.error().is_none());

        // Not kept when the device is disconnected.
        *fake.0.stuck.lock().unwrap() = true;
        fake.close();
        wait(&device, failed).await;
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        assert!(wait(&device, disconnected).await.state.error().is_none());
    }

    /// The time to wait between attempts can be cut short.
    #[tokio::test(start_paused = true)]
    async fn test_retry() {
        let fake = Fake::default();
        *fake.0.connect_failures.lock().unwrap() = 4;

        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;

        // Attempts after 0, 3, and 9 seconds. The next one would be after 21.
        sleep(SETTLE_DELAY + Duration::from_secs(10)).await;
        assert_eq!(fake.attempts(), 3);

        // Right away, and after a short delay again as this fails.
        device.retry();
        sleep(Duration::from_secs(1)).await;
        assert_eq!(fake.attempts(), 4);
        sleep(Duration::from_secs(3)).await;
        assert_eq!(fake.attempts(), 5);
        wait(&device, ready).await;

        // Calls from before do not matter once connected.
        sleep(Duration::from_secs(60)).await;
        assert_eq!(fake.attempts(), 5);

        // During an attempt, it applies if that fails.
        *fake.0.stuck.lock().unwrap() = true;
        fake.close();
        sleep(Duration::from_secs(4)).await;
        assert!(connecting(&device.status().state));
        assert_eq!(fake.attempts(), 6);
        *fake.0.stuck.lock().unwrap() = false;
        device.retry();
        let start = Instant::now();
        wait(&device, ready).await;
        assert_eq!(start.elapsed(), CONNECT_TIMEOUT - Duration::from_secs(1));
        assert_eq!(fake.attempts(), 7);

        // Connects again if it is ready.
        sleep(Duration::from_secs(60)).await;
        assert_eq!(fake.attempts(), 7);
        device.retry();
        assert!(wait(&device, connecting).await.state.error().is_none());
        assert!(!fake.is_open());
        wait(&device, ready).await;
        assert_eq!(fake.attempts(), 8);
    }

    /// Connects again if the device stops responding.
    #[tokio::test(start_paused = true)]
    async fn test_no_response() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        *fake.0.silent.lock().unwrap() = true;
        assert!(matches!(device.refresh().await, Err(Error::NoResponse)));
        wait(&device, connecting).await;

        // Not ready, even though connecting succeeds.
        let status = wait(&device, failed).await;
        assert!(matches!(**status.state.error().unwrap(), Error::NoResponse));
        assert!(!fake.is_open());

        *fake.0.silent.lock().unwrap() = false;
        wait(&device, ready).await;
        assert_eq!(fake.attempts(), 3);
    }

    /// Waits longer after each attempt, also if connecting succeeds but the
    /// device cannot be used.
    #[tokio::test(start_paused = true)]
    async fn test_describe_error() {
        let fake = Fake::default();
        *fake.0.describe_failures.lock().unwrap() = 1000;

        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;

        let status = wait(&device, failed).await;
        assert!(matches!(**status.state.error().unwrap(), Error::NoResponse));

        // Others can use the device until the next attempt.
        assert!(!fake.is_open());

        // After 0, 3, 9, 21, and 45 seconds, and then every 30 seconds.
        sleep(Duration::from_secs(600)).await;
        assert_eq!(fake.attempts(), 5 + 18);

        *fake.0.describe_failures.lock().unwrap() = 0;
        assert!(wait(&device, ready).await.state.error().is_none());

        // Starts over after the device could be used.
        *fake.0.describe_failures.lock().unwrap() = 1;
        let start = Instant::now();
        fake.close();
        assert!(wait(&device, connecting).await.state.error().is_none());
        wait(&device, ready).await;
        assert_eq!(start.elapsed().as_secs(), 3 + 3);
    }

    /// The device is disconnected and connected again before the manager has
    /// noticed that.
    #[tokio::test(start_paused = true)]
    async fn test_connect_again() {
        let fake = Fake::default();
        *fake.0.stuck.lock().unwrap() = true;
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        sleep(SETTLE_DELAY + Duration::from_secs(1)).await;
        assert_eq!(fake.attempts(), 1);

        // Does not wait for the previous attempt.
        *fake.0.stuck.lock().unwrap() = false;
        let start = Instant::now();
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;
        assert_eq!(start.elapsed(), SETTLE_DELAY);
    }

    /// Devices are listed right away, but need some time before they accept
    /// connections.
    #[tokio::test(start_paused = true)]
    async fn test_settle() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;

        let start = Instant::now();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, connecting).await;
        assert_eq!(start.elapsed(), Duration::ZERO);

        // Not even tried if disconnected before that.
        sleep(SETTLE_DELAY / 2).await;
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        wait(&device, disconnected).await;
        sleep(Duration::from_secs(60)).await;
        assert_eq!(fake.attempts(), 0);

        let start = Instant::now();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;
        assert_eq!(start.elapsed(), SETTLE_DELAY);
        assert_eq!(fake.attempts(), 1);
    }

    /// Devices are removed from the list when they are unpaired.
    #[tokio::test(start_paused = true)]
    async fn test_unpaired() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        // Still listed while connected.
        *fake.0.unpaired.lock().unwrap() = true;
        fake.event(rfcomm::Event::PairedChanged);
        sleep(Duration::from_secs(1)).await;
        assert_eq!(manager.devices().len(), 1);

        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        manager.watch_devices().wait_for(|d| d.is_empty()).await.unwrap();
        wait(&device, disconnected).await;
        assert!(device.device().is_err());

        // Added again once paired and connected.
        *fake.0.unpaired.lock().unwrap() = false;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        // Removed right away if not connected.
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        wait(&device, disconnected).await;
        sleep(Duration::from_secs(1)).await;
        assert_eq!(manager.devices().len(), 1);

        *fake.0.unpaired.lock().unwrap() = true;
        fake.event(rfcomm::Event::PairedChanged);
        manager.watch_devices().wait_for(|d| d.is_empty()).await.unwrap();
    }

    /// The services may not be known right after the device is connected.
    #[tokio::test(start_paused = true)]
    async fn test_identify_retry() {
        let fake = Fake::default();
        *fake.0.identify_failures.lock().unwrap() = 2;

        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        // Reported for devices that are in the list already.
        *fake.0.identify_failures.lock().unwrap() = 1;
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, failed).await;
        assert!(wait(&device, ready).await.state.error().is_none());
    }

    /// Devices that never tell what they support are only asked a few times,
    /// unless they are known to be supported.
    #[tokio::test(start_paused = true)]
    async fn test_identify_fails() {
        const FAILURES: u32 = 1000;

        let fake = Fake::default();
        *fake.0.identify_failures.lock().unwrap() = FAILURES;
        let tries = || FAILURES - *fake.0.identify_failures.lock().unwrap();

        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        sleep(Duration::from_secs(3600)).await;
        assert_eq!(tries(), MAX_IDENTIFY_TRIES);
        assert!(manager.devices().is_empty());

        // Again once it is connected the next time.
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        *fake.0.identify_failures.lock().unwrap() = 0;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        *fake.0.identify_failures.lock().unwrap() = FAILURES;
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        sleep(Duration::from_secs(3600)).await;
        assert!(tries() > MAX_IDENTIFY_TRIES);
        assert!(device.status().state.error().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn test_power() {
        let fake = Fake::default();
        let manager = fake.manager();
        let mut powered = manager.watch_powered();
        assert_eq!(*powered.borrow_and_update(), None);

        let task = tokio::spawn({
            let manager = manager.clone();
            async move { match manager.run().await { Err(err) => err } }
        });

        powered.wait_for(|p| *p == Some(false)).await.unwrap();
        fake.power(true);
        powered.wait_for(|p| *p == Some(true)).await.unwrap();

        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        // Continues after Bluetooth has been turned off and on.
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        fake.power(false);
        wait(&device, disconnected).await;
        powered.wait_for(|p| *p == Some(false)).await.unwrap();

        fake.power(true);
        powered.wait_for(|p| *p == Some(true)).await.unwrap();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;

        // Same after other errors, e.g. while the service restarts.
        *fake.0.open_failures.lock().unwrap() = 2;
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        fake.power(false);
        powered.wait_for(|p| p.is_none()).await.unwrap();
        fake.power(true);
        powered.wait_for(|p| *p == Some(true)).await.unwrap();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;

        // Ends once Bluetooth cannot be used any more.
        *fake.0.denied.lock().unwrap() = true;
        fake.power(false);
        assert!(matches!(task.await.unwrap(), rfcomm::Error::PermissionDenied));
        assert!(disconnected(&device.status().state));
        assert_eq!(*powered.borrow_and_update(), None);
        assert!(!fake.is_open());
    }

    /// The system may forget the devices along with the Bluetooth adapter, but
    /// they are still paired once that is back.
    #[tokio::test(start_paused = true)]
    async fn test_adapter_removed() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        *fake.0.unpaired.lock().unwrap() = true;
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        fake.event(rfcomm::Event::PairedChanged);
        fake.power(false);
        manager.watch_powered().wait_for(|p| *p == Some(false)).await.unwrap();
        assert_eq!(manager.devices().len(), 1);

        *fake.0.unpaired.lock().unwrap() = false;
        fake.power(true);
        manager.watch_powered().wait_for(|p| *p == Some(true)).await.unwrap();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;
        assert_eq!(manager.devices().len(), 1);
    }

    /// The store is replaced if the device has different properties.
    #[tokio::test(start_paused = true)]
    async fn test_description_changed() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        *fake.0.label.lock().unwrap() = "changed".into();
        fake.close();
        wait(&device, connecting).await;

        let snapshot = wait(&device, ready).await.snapshot.unwrap();
        assert_eq!(snapshot.description().properties[0].info.label, "changed");
        assert!(snapshot.is_connected());
    }

    #[tokio::test(start_paused = true)]
    async fn test_known() {
        // Listed without being connected if the system knows its services.
        let fake = Fake::default();
        *fake.0.known.lock().unwrap() = true;
        let (manager, _task) = start(&fake).await;
        let device = first_device(&manager).await;
        assert!(disconnected(&device.status().state));
        assert_eq!(fake.attempts(), 0);

        // Otherwise, the application has to provide it.
        let known = device.known();
        assert_eq!(known.backend, "test");
        assert!(Manager::new(Registry::new(), [known.clone()]).devices().is_empty());

        #[cfg(feature = "beyerdynamic")]
        {
            let known = KnownDevice { backend: "beyerdynamic".into(), ..known };
            // The device may have been saved twice.
            let manager = Manager::new(Registry::with_builtin(), [known.clone(), known.clone()]);
            assert_eq!(manager.devices().len(), 1);
            assert_eq!(manager.device(HEADPHONES).unwrap().known(), known);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn test_reconnect_with() {
        let fake = Fake::default();
        fake.power(true);

        let task = tokio::spawn({
            let fake = fake.clone();
            async move { reconnect_with(&fake, &fake).await }
        });

        // Only once the device is connected to the system.
        sleep(Duration::from_secs(60)).await;
        assert_eq!(fake.attempts(), 0);

        *fake.0.connect_failures.lock().unwrap() = 1;
        fake.event(rfcomm::Event::Connected(MOUSE));
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        assert!(task.await.unwrap().is_ok());
        assert_eq!(fake.attempts(), 2);
    }
}
