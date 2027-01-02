//! Staying connected to all supported devices.
//!
//! The [`Manager`] connects to supported devices once they are connected to
//! this system, keeps their values up to date, and connects again if the
//! connection is lost. It never connects a device that is not connected to
//! this system, as it may be in use by another one.
//!
//! A user interface shows the [`Status`] of each [`ManagedDevice`], and updates
//! that when [`ManagedDevice::watch`] notifies about a change. Settings are
//! changed via [`ManagedDevice::set`], and controls show
//! [`PropertyStatus::shown`](crate::PropertyStatus::shown).
//!
//! Devices stay in the list with their last known values while they are not
//! connected, for as long as they are paired with this system. The system does
//! not always know whether a device is supported before that is connected. So
//! applications should save [`Manager::watch_known_devices`], and pass them to
//! [`Manager::new`] when started again.
//!
//! # Runtime
//!
//! [`Manager::run`] has to run on a Tokio runtime with its own thread, e.g. a
//! multi-threaded one. Everything else can be called from anywhere, e.g. from
//! the main thread of an application with the event loop of its toolkit.
//!
//! Before exiting, cancel the token given to [`Manager::run`] and wait until
//! that has completed, so that devices are not left in the middle of something.
//!
//! # Other languages
//!
//! The status and everything in it are plain data, and can be serialized with
//! the `serde` feature. Errors are described by [`ErrorInfo`](crate::ErrorInfo).

use std::collections::{HashMap, HashSet};
use std::future::pending;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::future::{join_all, BoxFuture};
use futures::stream::{BoxStream, FuturesUnordered};
use futures::{FutureExt, StreamExt};

use rfcomm::Address;

use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch, Notify};
use tokio::time::{sleep, timeout, Instant};

use tokio_util::context::TokioContext;
use tokio_util::sync::CancellationToken;

use crate::action::Record;
use crate::backend::RecordStream;
use crate::description::Description;
use crate::registry::Found;
use crate::store::Snapshot;
use crate::task::{complete_or_stop, complete_stream, Reporter};
use crate::value::Value;
use crate::{ActionId, Connection, Device, Error, MonitorId, PropertyId, Registry, Store};


/// Time limit for a single attempt to connect. The system usually gives up on
/// its own before that, but tries several times, which may take more than 10
/// seconds.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Time to wait before the first attempt, after a device has been connected to
/// the system. Both sides open their connections for audio at that time. The
/// device may never respond to ours if it gets in between, and the system may
/// not allow another attempt until the device is disconnected in that case.
const SETTLE_DELAY: Duration = Duration::from_secs(2);

/// Time to wait before trying again. Devices tend to refuse new connections
/// for a couple of seconds after a connection has been reset.
const RETRY_DELAY: Duration = Duration::from_secs(3);

/// Upper limit for the time to wait, which is increased with each attempt.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

/// How often to connect again to restore the normal operation of a device that
/// does not respond to that, before using it nevertheless.
const MAX_RECOVERY_TRIES: u32 = 3;

/// How often to try to find out whether a device is supported, if it is not in
/// the list yet. There may be other devices that never tell.
const MAX_IDENTIFY_TRIES: u32 = 5;


/// Time limit for restoring the normal operation of the devices when stopping.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);


/// Stays connected to all supported devices while [`Self::run`] is running.
/// Cheap to clone, all clones share the same devices.
#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

struct Inner {
    system: Box<dyn System>,
    bluetooth: watch::Sender<BluetoothState>,
    devices: watch::Sender<Vec<ManagedDevice>>,
    known: watch::Sender<Vec<KnownDevice>>,

    /// Devices that have been unpaired but are still used by the application.
    removed: Mutex<Vec<Weak<ManagedInner>>>,

    /// Held while running.
    running: tokio::sync::Mutex<()>,
}

/// A supported device, to be saved by applications, see [`Manager::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct KnownDevice {
    pub address: Address,

    /// Name of the device, as known to the system.
    pub name: Option<String>,

    /// ID of the backend supporting the device, see
    /// [`Backend::id`](crate::Backend::id).
    pub backend: String,
}

/// Whether the [`Manager`] can use Bluetooth. Serialized with its name in the
/// field `state`.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(tag = "state", rename_all = "kebab-case"))]
pub enum BluetoothState {
    /// Not known yet, e.g. while waiting for the user to allow using Bluetooth,
    /// or as the manager is not running.
    Unknown,

    On,

    /// Bluetooth is turned off, or there is no Bluetooth adapter.
    Off,

    /// The user does not allow the application to use Bluetooth, or has to
    /// change the system settings for that. The manager stops running, see
    /// [`Manager::run`].
    NotPermitted,

    /// Bluetooth cannot be used for another reason, e.g. as the respective
    /// service of the system is not running. The manager tries again after a
    /// while.
    Unavailable {
        error: Arc<Error>,
    },
}

impl BluetoothState {
    pub fn is_on(&self) -> bool {
        matches!(self, Self::On)
    }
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
            bluetooth: watch::Sender::new(BluetoothState::Unknown),
            known: watch::Sender::new(devices.iter().map(ManagedDevice::known).collect()),
            devices: watch::Sender::new(devices),
            removed: Default::default(),
            running: Default::default(),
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

    /// What to save to have the same devices in the list from the start next
    /// time, see [`Self::new`].
    pub fn known_devices(&self) -> Vec<KnownDevice> {
        self.inner.known.borrow().clone()
    }

    /// Watch what to save, starting with the current devices. Also notifies if
    /// a device has been renamed.
    pub fn watch_known_devices(&self) -> watch::Receiver<Vec<KnownDevice>> {
        self.inner.known.subscribe()
    }

    /// Whether Bluetooth can be used.
    pub fn bluetooth(&self) -> BluetoothState {
        self.inner.bluetooth.borrow().clone()
    }

    /// Watch whether Bluetooth can be used, starting with the current state.
    pub fn watch_bluetooth(&self) -> watch::Receiver<BluetoothState> {
        self.inner.bluetooth.subscribe()
    }

    /// Find devices and stay connected to them. Must be polled for the
    /// manager to work, e.g. by spawning it. If it is running already, this
    /// waits until that has stopped. Has to be called from a Tokio runtime.
    ///
    /// Cancel `stop` and wait until this has completed to disconnect from all
    /// devices, e.g. before exiting. Actions and monitors that are running are
    /// stopped, and restore the normal operation of their device before that.
    /// Changes of settings that have been started are completed as well.
    /// Dropping the future also disconnects, but does not wait for any of this.
    ///
    /// Continues while Bluetooth is turned off, and tries again after errors,
    /// see [`Self::watch_bluetooth`]. Only fails if the application is not
    /// allowed to use Bluetooth, with [`rfcomm::Error::PermissionDenied`]. Can
    /// be run again in any case.
    pub async fn run(&self, stop: CancellationToken) -> Result<(), rfcomm::Error> {
        let _running = tokio::select! {
            running = self.inner.running.lock() => running,
            () = stop.cancelled() => return Ok(()),
        };

        let result = {
            let _guard = StopGuard(self);
            let stopped = CancellationToken::new();
            let _stopped = stopped.clone().drop_guard();
            let (tasks, new_tasks) = mpsc::unbounded_channel();

            // The connections have to work in the meantime.
            let shut_down = async {
                stop.cancelled().await;
                self.shut_down().await;
            };

            tokio::select! {
                err = self.watch_system(tasks, &stopped) => Err(err),
                () = run_all(new_tasks) => unreachable!("the other branch holds the sender"),
                () = shut_down => Ok(()),
            }
        };

        if let Err(err) = self.inner.system.wait_closed().await {
            tracing::debug!("failed to wait for connections to close: {err}");
        }

        result
    }

    /// Complete changes, and restore the normal operation of all connected
    /// devices.
    async fn shut_down(&self) {
        let devices = self.devices();

        let shut_down = devices.iter().map(|managed| async move {
            let connected = managed.inner.connected.lock().unwrap().clone();
            let store = managed.inner.store.lock().unwrap().clone();

            if let (Some(connected), Some(store)) = (connected, store) {
                tokio::join!(store.wait_for_changes(), connected.device.shut_down());
            }
        });

        if timeout(STOP_TIMEOUT, join_all(shut_down)).await.is_err() {
            tracing::warn!("timed out restoring the devices");
        }
    }

    /// Keep track of the devices connected to the system, and start a task for
    /// each of them.
    async fn watch_system<'a>(
        &'a self,
        tasks: mpsc::UnboundedSender<BoxFuture<'a, ()>>,
        stopped: &'a CancellationToken,
    ) -> rfcomm::Error {
        let mut connected: HashMap<Address, watch::Sender<Option<Arc<dyn Adapter>>>> = HashMap::new();

        watch_events(&*self.inner.system, |event| match event {
            SystemEvent::Bluetooth(state) => {
                self.inner.bluetooth.send_replace(state);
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
                    let _ = tasks.send(self.manage(address, receiver, stopped).boxed());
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
    async fn manage(
        &self,
        address: Address,
        mut adapter: watch::Receiver<Option<Arc<dyn Adapter>>>,
        stopped: &CancellationToken,
    ) {
        loop {
            let current = adapter.borrow_and_update().clone();

            let stay_connected = async {
                if let Some(current) = current {
                    self.stay_connected(address, current, stopped).await;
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
    async fn stay_connected(&self, address: Address, adapter: Arc<dyn Adapter>, stopped: &CancellationToken) {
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
        let mut recovery_tries = 0;

        loop {
            // Closes the connection before waiting below, so that others can
            // use the device in the meantime.
            let err = {
                let (device, driver) = connect(&*target, &mut backoff).await;
                managed.connected();

                let connected = Connected {
                    device,
                    runtime: Handle::current(),
                    stopped: stopped.clone(),
                    silent: CancellationToken::new(),
                };

                tokio::select! {
                    res = driver => res.err().unwrap_or(Error::ConnectionLost(None)),
                    err = managed.sync(&connected, &mut recovery_tries) => err,
                    () = connected.silent.cancelled() => Error::NoResponse,
                }
            };

            if managed.status().state.is_ready() {
                tracing::debug!(%address, "connection lost: {err}");
                managed.disconnected(ConnectionState::Connecting { error: None });

                backoff = Backoff::new(Some(&managed));
                recovery_tries = 0;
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
        let device = match self.device(target.address()) {
            Some(device) => {
                device.rename(target.name());
                device
            },
            None => {
                let device = self.removed(target)
                    .unwrap_or_else(|| ManagedDevice::new(target.address(), target.backend(), target.name()));
                device.rename(target.name());
                self.inner.devices.send_modify(|devices| devices.push(device.clone()));
                device
            },
        };

        self.update_known();
        device
    }

    /// The device as before it was removed, if it is still used.
    fn removed(&self, target: &dyn Target) -> Option<ManagedDevice> {
        let mut removed = self.inner.removed.lock().unwrap();
        removed.retain(|device| device.strong_count() > 0);

        removed.iter()
            .filter_map(Weak::upgrade)
            .find(|device| device.address == target.address() && device.backend == target.backend())
            .map(|inner| ManagedDevice { inner })
    }

    /// Remove the matching devices from the list.
    fn remove(&self, filter: impl Fn(Address) -> bool) {
        self.inner.devices.send_if_modified(|devices| {
            let count = devices.len();
            let mut removed = self.inner.removed.lock().unwrap();

            for device in devices.extract_if(.., |device| filter(device.address())) {
                removed.retain(|other| !other.ptr_eq(&Arc::downgrade(&device.inner)));
                removed.push(Arc::downgrade(&device.inner));
            }
            devices.len() != count
        });

        self.update_known();
    }

    fn update_known(&self) {
        let current: Vec<_> = self.devices().iter().map(ManagedDevice::known).collect();

        self.inner.known.send_if_modified(|known| {
            let changed = *known != current;
            if changed {
                *known = current;
            }
            changed
        });
    }
}

impl std::fmt::Debug for Manager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Manager")
            .field("bluetooth", &self.bluetooth())
            .field("devices", &self.devices())
            .finish()
    }
}

/// Updates the state when the manager stops running.
struct StopGuard<'a>(&'a Manager);

impl Drop for StopGuard<'_> {
    fn drop(&mut self) {
        // Stays not permitted, for as long as this is not checked again.
        self.0.inner.bluetooth.send_if_modified(|state| {
            let changed = !matches!(state, BluetoothState::NotPermitted);
            if changed {
                *state = BluetoothState::Unknown;
            }
            changed
        });
    }
}

/// Updates the state of a device while the manager tries to stay connected to
/// it, and when it stops doing so.
struct ConnectGuard(ManagedDevice);

impl ConnectGuard {
    fn new(device: ManagedDevice) -> Self {
        device.disconnected(ConnectionState::Connecting { error: None });
        Self(device)
    }
}

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        self.0.disconnected(ConnectionState::Disconnected);
    }
}


/// Whether the [`Manager`] is connected to a device. Serialized with its name in
/// the field `state`.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(tag = "state", rename_all = "kebab-case"))]
pub enum ConnectionState {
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

    /// The values are up to date, and the device can be used. Those that the
    /// device did not send when connecting are not known.
    Ready,
}

impl ConnectionState {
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
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct Status {
    /// Name of the device, as known to the system.
    pub name: Option<String>,

    #[cfg_attr(feature = "serde", serde(flatten))]
    pub state: ConnectionState,

    /// What the device is and has, with the last known values. `None` until
    /// the manager has connected to the device for the first time.
    ///
    /// The description may change when connecting again, e.g. after a firmware
    /// update. Compare [`Snapshot::description`] with [`Arc::ptr_eq`] to notice
    /// that, e.g. to only create new controls if needed.
    pub snapshot: Option<Snapshot>,
}

/// A device of a [`Manager`]. Cheap to clone, all clones share the same status.
///
/// There is only one for each address. If the device is unpaired, it stays
/// [`ConnectionState::Disconnected`], but can be used again once it is paired
/// again.
///
/// Everything that needs the device fails with [`Error::NotReady`] unless
/// it is [`ConnectionState::Ready`]. Can be used from anywhere, not only from a
/// Tokio runtime.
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

    /// The current connection. Only to be used while [`ConnectionState::Ready`].
    connected: Mutex<Option<Connected>>,

    /// Notified to try again right away.
    retry: Notify,

    /// Actions restoring the normal operation of the device for those that are
    /// running, or that could not do so by themselves as the device could not be
    /// reached. With a number for each run.
    recovery: Mutex<Vec<(u64, ActionId)>>,

    /// Number of actions that have been run.
    runs: AtomicU64,
}

/// A connected device.
#[derive(Clone)]
struct Connected {
    device: Device,

    /// The runtime on which the connection is running.
    runtime: Handle,

    /// Cancelled once the manager that has connected to the device does not run
    /// any more.
    stopped: CancellationToken,

    /// Cancelled to connect again, as the device does not respond any more.
    silent: CancellationToken,
}

impl Connected {
    /// Allow a future that uses the device to be polled from anywhere.
    fn enter<F: Future>(&self, future: F) -> TokioContext<F> {
        TokioContext::new(future, self.runtime.clone())
    }

    /// Pass on a result. If the device did not respond in time, checks in the
    /// background whether it still does, as this may only be about what it was
    /// asked for.
    fn check<T>(&self, store: &Store, result: Result<T, Error>) -> Result<T, Error> {
        if matches!(result, Err(Error::NoResponse)) {
            let (connected, store) = (self.clone(), store.clone());
            self.runtime.spawn(async move { connected.refresh(&store).await });
        }

        result
    }

    /// Read all values again, and connect again if there is no response.
    async fn refresh(&self, store: &Store) -> Result<(), Error> {
        let result = store.refresh(&self.device).await;

        if matches!(result, Err(Error::NoResponse)) {
            self.reconnect();
        }

        result
    }

    /// Connect again, unless this has happened already.
    fn reconnect(&self) {
        tracing::debug!("device does not respond, connecting again");
        self.silent.cancel();
    }
}

impl ManagedDevice {
    fn new(address: Address, backend: &'static str, name: Option<String>) -> Self {
        let status = Status { name, state: ConnectionState::Disconnected, snapshot: None };

        let inner = ManagedInner {
            address,
            backend,
            status: watch::Sender::new(status),
            store: Mutex::new(None),
            connected: Mutex::new(None),
            retry: Notify::new(),
            recovery: Mutex::new(Vec::new()),
            runs: AtomicU64::new(0),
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
    /// device, including the one returned by [`watch::Receiver::wait_for`], as
    /// that may block forever. Use [`Self::status`] or clone it instead.
    pub fn watch(&self) -> watch::Receiver<Status> {
        self.inner.status.subscribe()
    }

    fn known(&self) -> KnownDevice {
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
    /// Does nothing if the device is [`ConnectionState::Ready`]. The manager
    /// notices if it does not respond any more, see [`Self::refresh`].
    pub fn retry(&self) {
        self.inner.retry.notify_one();
    }

    /// Ignore calls of [`Self::retry`] until now.
    fn forget_retry(&self) {
        let _ = self.inner.retry.notified().now_or_never();
    }

    /// Change a setting. The status contains the value as
    /// [`PropertyStatus::pending`](crate::PropertyStatus::pending) until this
    /// completes.
    ///
    /// Can be called for each step of a control: if the device is still busy,
    /// only the latest value is sent after that, and the others fail with
    /// [`Error::Cancelled`]. Starts right away, the future only waits for the
    /// result, see [`Store::set`].
    pub fn set(&self, id: &PropertyId, value: Value) -> impl Future<Output = Result<(), Error>> + Send + use<> {
        let started = self.connection().map(|(store, connected)| {
            let _runtime = connected.runtime.enter();
            (store.set(&connected.device, id, value), store, connected.clone())
        });
        finish(started)
    }

    /// Apply a value without storing it, e.g. while the user moves a slider,
    /// see [`Device::preview`]. Does not change the value in the status. Can be
    /// called for each step like [`Self::set`], see [`Store::preview`].
    pub fn preview(&self, id: &PropertyId, value: Value) -> impl Future<Output = Result<(), Error>> + Send + use<> {
        let started = self.connection().map(|(store, connected)| {
            let _runtime = connected.runtime.enter();
            (store.preview(&connected.device, id, value), store, connected.clone())
        });
        finish(started)
    }

    /// Read all values again, e.g. when a user interface is opened, see
    /// [`Store::refresh`]. Not needed after connecting.
    ///
    /// Connects again if the device does not respond. The manager also calls
    /// this if the device did not respond to something else in time.
    pub async fn refresh(&self) -> Result<(), Error> {
        let (store, connected) = self.connection()?;
        connected.enter(connected.refresh(&store)).await
    }

    /// Details about the device, e.g. firmware versions, see
    /// [`Device::details`].
    pub async fn details(&self) -> Result<Record, Error> {
        let (store, connected) = self.connection()?;
        let result = connected.enter(connected.device.details()).await;
        connected.check(&store, result)
    }

    /// Run an action, see [`Device::run`]. Cancel `stop` or drop the future to
    /// stop it.
    ///
    /// If the device cannot be reached to restore its normal operation, e.g. as
    /// the connection has been lost, the manager does so after connecting
    /// again, see [`ActionInfo::recovery`](crate::ActionInfo::recovery).
    pub async fn run(&self, id: &ActionId, params: Record, stop: CancellationToken) -> Result<Record, Error> {
        let (store, connected) = self.connection()?;
        let result = connected.enter(self.run_with(connected.device.clone(), id, params, stop)).await;
        connected.check(&store, result)
    }

    async fn run_with(
        &self,
        device: Device,
        id: &ActionId,
        params: Record,
        stop: CancellationToken,
    ) -> Result<Record, Error> {
        let description = device.describe().await?;

        let Some(recovery) = description.action(id).and_then(|action| action.recovery.clone()) else {
            return device.run(id, params, stop).await;
        };

        let (managed, id) = (self.clone(), id.clone());
        complete_or_stop(&stop, |stop| async move {
            let entry = managed.recovery_entry(recovery);
            managed.inner.recovery.lock().unwrap().push(entry.clone());

            let result = device.run(&id, params, stop).await;

            match &result {
                // Done after connecting again.
                Err(err) if err.is_connection_lost() => {},
                Err(err) if err.is_unreachable() => managed.restore(entry).await,
                // The device is back to normal, even if this has failed.
                _ => managed.inner.recovery.lock().unwrap().retain(|other| *other != entry),
            }

            result
        }).await
    }

    fn recovery_entry(&self, id: ActionId) -> (u64, ActionId) {
        (self.inner.runs.fetch_add(1, Ordering::Relaxed), id)
    }

    /// Restore the normal operation of the device after something that could not
    /// do so. If it cannot be reached now either, this is done after connecting
    /// again.
    async fn restore(&self, entry: (u64, ActionId)) {
        {
            let mut recovery = self.inner.recovery.lock().unwrap();
            if !recovery.contains(&entry) {
                recovery.push(entry.clone());
            }
        }

        // When connecting, this is set before looking at the entries, so one of
        // both does it.
        let connected = self.inner.connected.lock().unwrap().clone();

        if let Some(connected) = connected
            && let Err(Error::NoResponse) = self.recover(&connected.device, vec![entry]).await
        {
            connected.reconnect();
        }
    }

    /// Restore the normal operation of the device by running the given actions.
    /// Only fails if the device cannot be reached, those not done are kept then.
    async fn recover(&self, device: &Device, pending: Vec<(u64, ActionId)>) -> Result<(), Error> {
        let mut done = Vec::new();

        for (_, id) in &pending {
            if done.contains(id) {
                continue;
            }

            tracing::debug!(address=%self.address(), "restoring the device: {id}");

            match device.run(id, Record::new(), CancellationToken::new()).await {
                Ok(_) => {},
                // The manager is stopping.
                Err(Error::Cancelled) => return Ok(()),
                Err(err) if err.is_unreachable() => return Err(err),
                Err(err) => tracing::warn!(address=%self.address(), "failed to restore the device: {id}: {err}"),
            }

            done.push(id.clone());

            // Not those that have been started in the meantime.
            self.inner.recovery.lock().unwrap().retain(|entry| entry.1 != *id || !pending.contains(entry));
        }

        Ok(())
    }

    /// Start monitoring, see [`Device::monitor`].
    ///
    /// If the connection is lost, this continues once the device is ready again,
    /// starting with the last reported values, see
    /// [`MonitorInfo::resume`](crate::MonitorInfo::resume). Nothing is reported
    /// until then, see [`Self::watch`]. Ends when stopping the manager.
    ///
    /// If the device cannot be reached to restore its normal operation, the
    /// manager does so after connecting again, as for [`Self::run`].
    pub async fn monitor(&self, id: &MonitorId, params: Record, stop: CancellationToken) -> Result<RecordStream, Error> {
        let (store, connected) = self.connection()?;

        let monitoring = Monitoring {
            managed: self.clone(),
            id: id.clone(),
            params,
            store,
            connected: connected.clone(),
            unclear: false,
        };

        connected.enter(complete_stream(&stop, |stop, reporter| monitoring.run(stop, reporter))).await
    }

    fn connection(&self) -> Result<(Store, Connected), Error> {
        let ready = self.inner.status.borrow().state.is_ready();
        let store = self.inner.store.lock().unwrap().clone();
        let connected = self.inner.connected.lock().unwrap().clone();

        match (ready, store, connected) {
            (true, Some(store), Some(connected)) => Ok((store, connected)),
            _ => Err(Error::NotReady),
        }
    }

    /// Wait until the device is ready with another connection than the given
    /// one.
    async fn connected_again(&self, device: &Device) -> (Store, Connected) {
        let mut status = self.watch();

        loop {
            status.mark_unchanged();

            if let Ok((store, connected)) = self.connection() && !connected.device.is_same(device) {
                return (store, connected);
            }

            // The sender is not dropped before this is.
            let _ = status.changed().await;
        }
    }

    /// Keep the values up to date until the connection is lost. Counts how often
    /// the device did not respond when restoring it.
    async fn sync(&self, connected: &Connected, recovery_tries: &mut u32) -> Error {
        let device = &connected.device;
        let store = match device.describe().await {
            Ok(description) => self.store(description),
            Err(err) => return err,
        };

        // Before restoring it, as stopping the manager waits for that.
        *self.inner.connected.lock().unwrap() = Some(connected.clone());
        let pending = self.inner.recovery.lock().unwrap().clone();

        match self.recover(device, pending).await {
            Ok(()) => {},
            // It may respond to everything else. Tried again after connecting the
            // next time.
            Err(Error::NoResponse) if *recovery_tries >= MAX_RECOVERY_TRIES => {
                tracing::warn!(address=%self.address(), "the device does not respond when restoring it");
            },
            Err(err) => {
                *recovery_tries += u32::from(matches!(err, Error::NoResponse));
                return err;
            },
        }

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
    fn disconnected(&self, state: ConnectionState) {
        *self.inner.connected.lock().unwrap() = None;
        self.inner.status.send_modify(|status| status.state = state);
    }

    /// An attempt to connect has succeeded. The values are read next.
    fn connected(&self) {
        self.inner.status.send_if_modified(|status| match &mut status.state {
            ConnectionState::Connecting { error } => error.take().is_some(),
            ConnectionState::Disconnected | ConnectionState::Failed { .. } | ConnectionState::Ready => false,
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


/// Wait for a change that has been started with the given store and connection.
async fn finish(
    started: Result<(impl Future<Output = Result<(), Error>>, Store, Connected), Error>,
) -> Result<(), Error> {
    let (change, store, connected) = started?;
    connected.check(&store, change.await)
}

/// A monitor that continues when the device is connected again, see
/// [`ManagedDevice::monitor`].
struct Monitoring {
    managed: ManagedDevice,
    id: MonitorId,

    /// Parameters for starting again.
    params: Record,

    /// The connection used.
    store: Store,
    connected: Connected,

    /// Whether the device may still be in the state for monitoring, as it could
    /// not be reached when this ended.
    unclear: bool,
}

impl Monitoring {
    /// Monitor until this is stopped, or fails for another reason than losing
    /// the connection.
    async fn run(mut self, stop: CancellationToken, mut reporter: Reporter<Record>) -> Result<(), Error> {
        loop {
            let result = self.run_once(&stop, &mut reporter).await;
            let is_lost = result.as_ref().is_err_and(Error::is_connection_lost);
            self.unclear |= result.as_ref().is_err_and(Error::is_unreachable);

            if !is_lost || !reporter.is_started() {
                self.restore().await;

                return match result {
                    // Stopped right before starting again.
                    Err(Error::Cancelled) if reporter.is_started() => Ok(()),
                    result => self.connected.check(&self.store, result),
                };
            }

            let stopped = self.connected.stopped.clone();
            tokio::select! {
                biased;

                () = async { tokio::select! { () = stopped.cancelled() => {}, () = stop.cancelled() => {} } } => {
                    self.restore().await;
                    return Ok(());
                },
                (store, connected) = self.managed.connected_again(&self.connected.device) => {
                    self.store = store;
                    self.connected = connected;
                },
            }
        }
    }

    /// Monitor until this ends or the connection is lost.
    async fn run_once(&mut self, stop: &CancellationToken, reporter: &mut Reporter<Record>) -> Result<(), Error> {
        let device = &self.connected.device;
        let mut records = device.monitor(&self.id, self.params.clone(), stop.clone()).await?;
        self.unclear = false;

        let description = device.describe().await?;
        reporter.started();

        while let Some(record) = records.next().await {
            let record = record?;

            // To continue after this one.
            if let Some(monitor) = description.monitor(&self.id) {
                self.params = monitor.resume(std::mem::take(&mut self.params), &record);
            }
            reporter.report(record);
        }

        Ok(())
    }

    /// Restore the normal operation of the device if needed, now or after
    /// connecting again.
    async fn restore(&self) {
        if !self.unclear {
            return;
        }

        let recovery = self.store.description().monitor(&self.id).and_then(|monitor| monitor.recovery.clone());

        if let Some(recovery) = recovery {
            self.managed.restore(self.managed.recovery_entry(recovery)).await;
        }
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

        if snapshot.is_current() {
            self.state = ConnectionState::Ready;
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
        device.disconnected(ConnectionState::Failed { error: error.clone() });

        tokio::select! {
            () = device.inner.retry.notified() => self.delay = RETRY_DELAY,
            () = self.wait() => {},
        }

        device.disconnected(ConnectionState::Connecting { error: Some(error) });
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
    /// See [`rfcomm::wait_closed`].
    fn wait_closed(&self) -> BoxFuture<'_, Result<(), rfcomm::Error>>;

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
    Bluetooth(BluetoothState),

    /// The paired devices, which may have changed.
    Paired(Paired),

    Connected(Address, Arc<dyn Adapter>),
    Disconnected(Address),
}

/// Report the events of the system, including when Bluetooth is turned off and
/// on. Only fails if using it is not permitted. Tries again after other errors,
/// as these may be temporary, e.g. while the Bluetooth service restarts.
async fn watch_events(system: &dyn System, mut report: impl FnMut(SystemEvent)) -> rfcomm::Error {
    let mut backoff = Backoff::new(None);
    let mut ended_early = false;

    loop {
        let err = match system.open().await {
            Ok((adapter, events)) => {
                let start = Instant::now();
                report(SystemEvent::Bluetooth(BluetoothState::On));
                watch_devices(adapter, events, &mut report).await;

                // Usually as Bluetooth has been turned off. Wait if this keeps
                // happening.
                let early = start.elapsed() < RETRY_DELAY;
                if early && ended_early {
                    backoff.wait().await;
                } else {
                    backoff = Backoff::new(None);
                }
                ended_early = early;
                continue;
            },
            Err(rfcomm::Error::PoweredOff) => {
                report(SystemEvent::Bluetooth(BluetoothState::Off));
                match system.wait_powered_on().await {
                    Ok(()) => continue,
                    Err(err) => err,
                }
            },
            Err(err) => err,
        };

        if matches!(err, rfcomm::Error::PermissionDenied) {
            report(SystemEvent::Bluetooth(BluetoothState::NotPermitted));
            return err;
        }

        tracing::warn!("failed to access Bluetooth, trying again: {err}");
        report(SystemEvent::Bluetooth(BluetoothState::Unavailable { error: Arc::new(Error::bluetooth(err)) }));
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

    fn wait_closed(&self) -> BoxFuture<'_, Result<(), rfcomm::Error>> {
        rfcomm::wait_closed().boxed()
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
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use futures::channel::{mpsc, oneshot};

    use crate::backend::DeviceOps;
    use crate::action::{ActionInfo, FieldInfo, MonitorInfo};
    use crate::description::Description;
    use crate::info::Info;
    use crate::property::{Access, PropertyInfo};
    use crate::value::ValueKind;
    use crate::{FieldId, Model};

    use super::*;

    const HEADPHONES: Address = Address::new([0, 0, 0, 0, 0, 1]);
    const MOUSE: Address = Address::new([0, 0, 0, 0, 0, 2]);
    const ON: PropertyId = PropertyId::from_static("on");
    const TEST: ActionId = ActionId::from_static("test");
    const TEST_END: ActionId = ActionId::from_static("test-end");
    const MONITOR: MonitorId = MonitorId::from_static("monitor");
    const FIELD: FieldId = FieldId::from_static("field");

    #[test]
    fn test_send() {
        fn check<T: Send + Sync>(_: &T) {}
        fn check_send<T: Send>(_: T) {}

        let manager = Manager::new(Registry::new(), []);
        check(&manager);
        check_send(manager.run(CancellationToken::new()));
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

        /// Whether a test is running on the device, and number of times ending
        /// it fails.
        testing: watch::Sender<bool>,
        end_failures: Mutex<u32>,

        /// Time it takes to end it with the action, and number of times this
        /// has been run.
        end_delay: Mutex<Duration>,
        ended: AtomicU32,

        /// Whether the device is being monitored, which ending a test ends as
        /// well.
        monitoring: AtomicBool,

        /// Time it takes to end a test when it is stopped, and whether the
        /// device does not respond to that.
        stop_delay: Mutex<Duration>,
        stop_fails: Mutex<bool>,

        /// Time it takes to change a setting, which has no effect if the
        /// connection is closed until then.
        set_delay: Mutex<Duration>,

        /// Whether the device does not respond when changing a setting, and how
        /// starting a monitor fails the next time.
        set_fails: Mutex<bool>,
        monitor_error: Mutex<Option<Error>>,

        /// Whether the events of the system end right away, and number of times
        /// accessing Bluetooth.
        events_end: Mutex<bool>,
        opened: AtomicU32,

        /// Drop to close the connection.
        connection: Mutex<Option<oneshot::Sender<()>>>,

        /// Name of the device, and number of times it has been waited for
        /// connections to close.
        name: Mutex<Option<&'static str>>,
        closed: AtomicU32,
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

        async fn closed(&self) {
            while self.is_open() {
                sleep(Duration::from_millis(100)).await;
            }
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

                self.0.opened.fetch_add(1, Ordering::Relaxed);
                let (sender, receiver) = mpsc::unbounded();
                *self.0.events.lock().unwrap() = (!*self.0.events_end.lock().unwrap()).then_some(sender);
                Ok((Arc::new(self.clone()) as Arc<dyn Adapter>, receiver.boxed()))
            }.boxed()
        }

        fn wait_closed(&self) -> BoxFuture<'_, Result<(), rfcomm::Error>> {
            async move {
                assert!(!self.is_open());
                self.0.closed.fetch_add(1, Ordering::Relaxed);
                Ok(())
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
            Some(self.0.name.lock().unwrap().unwrap_or("Headphones").into())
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

            let action = |id, recovery| ActionInfo {
                id,
                info: Info::new("Test"),
                params: Vec::new(),
                result: Vec::new(),
                duration: None,
                recovery,
            };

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
                actions: vec![action(TEST, Some(TEST_END)), action(TEST_END, None)],
                monitors: vec![MonitorInfo {
                    id: MONITOR,
                    info: Info::new("Monitor"),
                    params: vec![FieldInfo {
                        default: Some(Value::Bool(false)),
                        ..FieldInfo::new(FIELD, "Field", ValueKind::Switch)
                    }],
                    fields: vec![FieldInfo::new(FIELD, "Field", ValueKind::Switch)],
                    recovery: Some(TEST_END),
                }],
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
            let fails = *self.0.set_fails.lock().unwrap() || *self.0.silent.lock().unwrap();
            let delay = *self.0.set_delay.lock().unwrap();

            async move {
                sleep(delay).await;
                if !self.is_open() {
                    return Err(Error::ConnectionLost(None));
                }

                *self.0.value.lock().unwrap() = value == Value::Bool(true);
                if fails { Err(Error::NoResponse) } else { Ok(()) }
            }.boxed()
        }

        /// The test runs until it is stopped or the connection is lost.
        fn run<'a>(
            &'a self,
            action: &'a ActionInfo,
            _params: Record,
            stop: CancellationToken,
        ) -> BoxFuture<'a, Result<Record, Error>> {
            async move {
                if action.id == TEST_END {
                    self.0.ended.fetch_add(1, Ordering::Relaxed);
                    let delay = *self.0.end_delay.lock().unwrap();
                    sleep(delay).await;

                    if fail(&self.0.end_failures) {
                        return Err(Error::NoResponse);
                    }
                    self.0.testing.send_replace(false);
                    self.0.monitoring.store(false, Ordering::Relaxed);
                    return Ok(Record::new());
                }

                self.0.testing.send_replace(true);

                tokio::select! {
                    () = stop.cancelled() => {
                        let delay = *self.0.stop_delay.lock().unwrap();
                        sleep(delay).await;

                        if *self.0.stop_fails.lock().unwrap() {
                            return Err(Error::NoResponse);
                        }
                        self.0.testing.send_replace(false);
                        Err(Error::Cancelled)
                    },
                    () = self.closed() => Err(Error::ConnectionLost(None)),
                }
            }.boxed()
        }

        /// Reports the opposite of its parameter, and then nothing until it is
        /// stopped or the connection is lost.
        fn monitor<'a>(
            &'a self,
            _monitor: &'a MonitorInfo,
            params: Record,
            stop: CancellationToken,
        ) -> BoxFuture<'a, Result<RecordStream, Error>> {
            if let Some(err) = self.0.monitor_error.lock().unwrap().take() {
                return async { Err(err) }.boxed();
            }

            self.0.monitoring.store(true, Ordering::Relaxed);
            let on = params.get(&FIELD) == Some(&Value::Bool(true));
            let record = Record::new().with(FIELD, Value::Bool(!on));
            let fake = self.clone();

            let end = async move {
                tokio::select! {
                    () = stop.cancelled() => {
                        if *fake.0.stop_fails.lock().unwrap() {
                            return Some(Err(Error::NoResponse));
                        }
                        fake.0.monitoring.store(false, Ordering::Relaxed);
                        None
                    },
                    () = fake.closed() => Some(Err(Error::ConnectionLost(None))),
                }
            };

            let records = futures::stream::iter([Ok(record)])
                .chain(futures::stream::once(end).filter_map(std::future::ready));
            async { Ok(records.boxed()) }.boxed()
        }
    }

    type Running = tokio::task::JoinHandle<Result<(), rfcomm::Error>>;

    /// Start a manager with Bluetooth turned on.
    async fn start(fake: &Fake) -> (Manager, Running) {
        fake.power(true);

        let manager = fake.manager();
        let task = run(&manager, &CancellationToken::new());

        manager.watch_bluetooth().wait_for(is_on).await.unwrap();
        (manager, task)
    }

    fn run(manager: &Manager, stop: &CancellationToken) -> Running {
        let (manager, stop) = (manager.clone(), stop.clone());
        tokio::spawn(async move { manager.run(stop).await })
    }

    fn is_on(state: &BluetoothState) -> bool {
        state.is_on()
    }

    fn is_off(state: &BluetoothState) -> bool {
        matches!(state, BluetoothState::Off)
    }

    fn is_unavailable(state: &BluetoothState) -> bool {
        matches!(state, BluetoothState::Unavailable { .. })
    }

    /// Fail instead of waiting forever for something that does not happen.
    const WAIT_TIMEOUT: Duration = Duration::from_secs(3600);

    async fn first_device(manager: &Manager) -> ManagedDevice {
        let mut devices = manager.watch_devices();
        let devices = timeout(WAIT_TIMEOUT, devices.wait_for(|d| !d.is_empty())).await.expect("no device");
        devices.unwrap()[0].clone()
    }

    async fn wait(device: &ManagedDevice, state: fn(&ConnectionState) -> bool) -> Status {
        let mut status = device.watch();
        let status = timeout(WAIT_TIMEOUT, status.wait_for(|s| state(&s.state))).await.expect("state not reached");
        status.unwrap().clone()
    }

    fn value(status: &Status) -> Option<Value> {
        status.snapshot.as_ref().unwrap().value(&ON).cloned()
    }

    fn ready(state: &ConnectionState) -> bool {
        state.is_ready()
    }

    fn connecting(state: &ConnectionState) -> bool {
        matches!(state, ConnectionState::Connecting { .. })
    }

    fn failed(state: &ConnectionState) -> bool {
        matches!(state, ConnectionState::Failed { .. })
    }

    fn disconnected(state: &ConnectionState) -> bool {
        matches!(state, ConnectionState::Disconnected)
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
        assert!(!status.snapshot.as_ref().unwrap().is_current());
        assert_eq!(value(&status), Some(Value::Bool(true)));

        // Cannot be used until it is connected again, and is not kept either.
        assert!(device.inner.connected.lock().unwrap().is_none());
        assert!(matches!(device.connection(), Err(Error::NotReady)));
        assert!(matches!(device.set(&ON, Value::Bool(false)).await, Err(Error::NotReady)));
        assert!(matches!(device.refresh().await, Err(Error::NotReady)));
        assert!(matches!(device.details().await, Err(Error::NotReady)));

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
        assert!(device.connection().is_err());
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

        // Does not matter if the attempt succeeds, also while still reading the
        // values.
        *fake.0.delay.lock().unwrap() = Duration::from_secs(1);
        fake.close();
        wait(&device, connecting).await;
        sleep(RETRY_DELAY + Duration::from_millis(500)).await;
        assert!(connecting(&device.status().state));
        assert_eq!(fake.attempts(), 8);
        device.retry();
        wait(&device, ready).await;

        // Does nothing if it is ready, also not later on.
        device.retry();
        sleep(Duration::from_secs(60)).await;
        assert!(device.status().state.is_ready());
        assert_eq!(fake.attempts(), 8);

        *fake.0.connect_failures.lock().unwrap() = 1;
        let start = Instant::now();
        fake.close();
        wait(&device, failed).await;
        wait(&device, ready).await;
        assert_eq!(start.elapsed(), RETRY_DELAY * 2 + Duration::from_secs(1));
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

    /// Same if it does not respond to something else than reading its values.
    #[tokio::test(start_paused = true)]
    async fn test_no_response_check() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        let set = async || device.set(&ON, Value::Bool(true)).await;
        let run = async || device.run(&TEST_END, Record::new(), CancellationToken::new()).await.map(drop);
        let monitor = async || {
            let stop = CancellationToken::new();
            device.monitor(&MONITOR, Record::new(), stop).await.map(drop)
        };

        // This may only be about what it was asked for.
        *fake.0.set_fails.lock().unwrap() = true;
        assert!(matches!(set().await, Err(Error::NoResponse)));
        sleep(Duration::from_secs(60)).await;
        assert!(device.status().state.is_ready());
        assert_eq!(fake.attempts(), 1);

        for i in 0..3 {
            *fake.0.end_failures.lock().unwrap() = u32::from(i == 1);
            *fake.0.monitor_error.lock().unwrap() = (i == 2).then_some(Error::NoResponse);
            *fake.0.silent.lock().unwrap() = true;

            let result = match i {
                0 => set().await,
                1 => run().await,
                _ => monitor().await,
            };
            assert!(matches!(result, Err(Error::NoResponse)));

            wait(&device, connecting).await;
            *fake.0.silent.lock().unwrap() = false;
            wait(&device, ready).await;
            assert_eq!(fake.attempts(), 2 + i);
        }
    }

    /// Settings are changed in the order of the calls.
    #[tokio::test(start_paused = true)]
    async fn test_order_of_calls() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        let first = device.set(&ON, Value::Bool(false));
        let second = device.set(&ON, Value::Bool(true));
        assert_eq!(device.status().snapshot.unwrap().property(&ON).unwrap().pending, Some(Value::Bool(true)));

        let (second, first) = tokio::join!(second, first);
        assert!(matches!((first, second), (Err(Error::Cancelled), Ok(()))));
        assert_eq!(value(&device.status()), Some(Value::Bool(true)));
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
        assert!(device.connection().is_err());

        // Added again once paired and connected.
        *fake.0.unpaired.lock().unwrap() = false;
        *fake.0.name.lock().unwrap() = Some("New name");
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let again = first_device(&manager).await;
        assert_eq!(wait(&again, ready).await.name.as_deref(), Some("New name"));

        // As the same one, so that it can still be used.
        assert!(device.status().state.is_ready());
        device.refresh().await.unwrap();
        drop(again);

        // Removed right away if not connected.
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        wait(&device, disconnected).await;
        sleep(Duration::from_secs(1)).await;
        assert_eq!(manager.devices().len(), 1);

        *fake.0.unpaired.lock().unwrap() = true;
        fake.event(rfcomm::Event::PairedChanged);
        manager.watch_devices().wait_for(|d| d.is_empty()).await.unwrap();

        // Not kept if it is not used any more.
        let removed = || manager.inner.removed.lock().unwrap().iter().filter(|d| d.strong_count() > 0).count();
        assert_eq!(removed(), 1);
        drop(device);
        sleep(Duration::from_secs(1)).await;
        assert_eq!(removed(), 0);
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
        let mut state = manager.watch_bluetooth();
        assert!(matches!(manager.bluetooth(), BluetoothState::Unknown));

        // Tries again after errors, even if it has never worked.
        *fake.0.open_failures.lock().unwrap() = 2;
        let task = run(&manager, &CancellationToken::new());
        state.wait_for(is_unavailable).await.unwrap();

        state.wait_for(is_off).await.unwrap();
        fake.power(true);
        state.wait_for(is_on).await.unwrap();

        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        // Continues after Bluetooth has been turned off and on.
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        fake.power(false);
        wait(&device, disconnected).await;
        state.wait_for(is_off).await.unwrap();

        fake.power(true);
        state.wait_for(is_on).await.unwrap();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;

        // Same after other errors, e.g. while the service restarts.
        *fake.0.open_failures.lock().unwrap() = 2;
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        fake.power(false);
        state.wait_for(is_unavailable).await.unwrap();
        fake.power(true);
        state.wait_for(is_on).await.unwrap();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;

        // Ends if using Bluetooth is not permitted any more, which stays known.
        *fake.0.denied.lock().unwrap() = true;
        fake.power(false);
        assert!(matches!(task.await.unwrap(), Err(rfcomm::Error::PermissionDenied)));
        assert!(disconnected(&device.status().state));
        assert!(matches!(manager.bluetooth(), BluetoothState::NotPermitted));
        assert!(!fake.is_open());

        // Works again once permitted.
        *fake.0.denied.lock().unwrap() = false;
        fake.power(true);
        let task = run(&manager, &CancellationToken::new());
        state.wait_for(is_on).await.unwrap();

        task.abort();
        state.wait_for(|state| matches!(state, BluetoothState::Unknown)).await.unwrap();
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
        manager.watch_bluetooth().wait_for(is_off).await.unwrap();
        assert_eq!(manager.devices().len(), 1);

        *fake.0.unpaired.lock().unwrap() = false;
        fake.power(true);
        manager.watch_bluetooth().wait_for(is_on).await.unwrap();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;
        assert_eq!(manager.devices().len(), 1);
    }

    /// The device is restored after connecting again if an action has not been
    /// completed.
    #[tokio::test(start_paused = true)]
    async fn test_recovery() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        let mut testing = fake.0.testing.subscribe();
        let run = || tokio::spawn({
            let device = device.clone();
            async move { device.run(&TEST, Record::new(), CancellationToken::new()).await }
        });

        // Stopped by dropping it, so there is nothing to restore later.
        let task = run();
        testing.wait_for(|t| *t).await.unwrap();
        task.abort();
        testing.wait_for(|t| !*t).await.unwrap();
        sleep(Duration::from_secs(1)).await;
        assert!(device.inner.recovery.lock().unwrap().is_empty());

        // Not possible the first time after connecting again. The device is not
        // ready until it is.
        let task = run();
        testing.wait_for(|t| *t).await.unwrap();
        *fake.0.end_failures.lock().unwrap() = 1;
        fake.close();
        assert!(task.await.unwrap().unwrap_err().is_connection_lost());
        assert!(matches!(**wait(&device, failed).await.state.error().unwrap(), Error::NoResponse));
        assert!(!fake.is_open());
        wait(&device, ready).await;
        assert!(!*testing.borrow());
        assert!(device.inner.recovery.lock().unwrap().is_empty());
        assert_eq!(fake.attempts(), 3);

        // Used nevertheless if this never works, and tried again the next time.
        let task = run();
        testing.wait_for(|t| *t).await.unwrap();
        *fake.0.end_failures.lock().unwrap() = 1000;
        for _ in 0..2 {
            let attempts = fake.attempts();
            fake.close();
            wait(&device, failed).await;
            wait(&device, ready).await;
            assert_eq!(fake.attempts(), attempts + 1 + MAX_RECOVERY_TRIES);
            assert!(*testing.borrow());
        }
        assert!(task.await.unwrap().is_err());

        *fake.0.end_failures.lock().unwrap() = 0;
        fake.close();
        wait(&device, connecting).await;
        wait(&device, ready).await;
        assert!(!*testing.borrow());
    }

    /// The device may not respond when ending an action.
    #[tokio::test(start_paused = true)]
    async fn test_recovery_no_response() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        *fake.0.stop_fails.lock().unwrap() = true;
        let testing = fake.0.testing.subscribe();
        let run = async || {
            let stop = CancellationToken::new();
            let stopped = async {
                testing.clone().wait_for(|t| *t).await.unwrap();
                stop.cancel();
            };
            let test = TEST;
            let (result, ()) = tokio::join!(device.run(&test, Record::new(), stop.clone()), stopped);
            assert!(matches!(result, Err(Error::NoResponse)));
        };

        // Tried again right away.
        run().await;
        assert!(!*testing.borrow());
        assert!(device.inner.recovery.lock().unwrap().is_empty());
        sleep(Duration::from_secs(60)).await;
        assert_eq!(fake.attempts(), 1);

        // Connects again if this fails as well.
        *fake.0.end_failures.lock().unwrap() = 1;
        run().await;
        assert!(*testing.borrow());
        wait(&device, connecting).await;
        wait(&device, ready).await;
        assert_eq!(fake.attempts(), 2);
        assert!(!*testing.borrow());
        assert!(device.inner.recovery.lock().unwrap().is_empty());
    }

    /// Only takes those as restored that have been.
    #[tokio::test(start_paused = true)]
    async fn test_recovery_entries() {
        let device = ManagedDevice::new(HEADPHONES, "test", None);
        let other = ActionId::from_static("other");

        let pending = vec![(0, TEST_END), (1, other.clone()), (2, TEST_END)];
        *device.inner.recovery.lock().unwrap() = [pending.clone(), vec![(3, TEST_END)]].concat();

        // Fails for the unknown one, which is not tried again either.
        device.recover(&Device::new("test", Fake::default()), pending).await.unwrap();
        assert_eq!(*device.inner.recovery.lock().unwrap(), [(3, TEST_END)]);
    }

    /// Stopping the manager waits until the device is back to normal.
    #[tokio::test(start_paused = true)]
    async fn test_stop() {
        let fake = Fake::default();
        fake.power(true);
        let manager = fake.manager();
        let mut testing = fake.0.testing.subscribe();

        // Up to a limit.
        for (delay, limit) in [(1, 1), (60, 5)] {
            *fake.0.stop_delay.lock().unwrap() = Duration::from_secs(delay);

            let stop = CancellationToken::new();
            let task = run(&manager, &stop);
            manager.watch_bluetooth().wait_for(is_on).await.unwrap();
            fake.event(rfcomm::Event::Connected(HEADPHONES));
            let device = first_device(&manager).await;
            wait(&device, ready).await;

            let action = tokio::spawn({
                let device = device.clone();
                async move { device.run(&TEST, Record::new(), CancellationToken::new()).await }
            });
            let mut records = device.monitor(&MONITOR, Record::new(), CancellationToken::new()).await.unwrap();
            assert!(records.next().await.unwrap().is_ok());
            testing.wait_for(|t| *t).await.unwrap();

            let closed = fake.0.closed.load(Ordering::Relaxed);
            let start = Instant::now();
            stop.cancel();
            task.await.unwrap().unwrap();

            assert_eq!(start.elapsed().as_secs(), limit);
            assert_eq!(*testing.borrow(), delay > limit);
            assert_eq!(fake.0.closed.load(Ordering::Relaxed), closed + 1);
            assert!(disconnected(&device.status().state));
            assert!(matches!(manager.bluetooth(), BluetoothState::Unknown));
            assert!(records.next().await.is_none());
            assert!(matches!(action.await.unwrap(), Err(Error::Cancelled)));
        }
    }

    /// Stopping the manager waits for changes, also for the last one if it is
    /// still waiting for an earlier one.
    #[tokio::test(start_paused = true)]
    async fn test_stop_while_changing() {
        let fake = Fake::default();
        fake.power(true);
        let manager = fake.manager();
        let stop = CancellationToken::new();
        let task = run(&manager, &stop);
        manager.watch_bluetooth().wait_for(is_on).await.unwrap();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        *fake.0.set_delay.lock().unwrap() = Duration::from_secs(1);
        let first = device.set(&ON, Value::Bool(false));
        sleep(Duration::from_millis(100)).await;
        let last = device.set(&ON, Value::Bool(true));

        stop.cancel();
        task.await.unwrap().unwrap();
        assert!(matches!(tokio::join!(first, last), (Ok(()), Ok(()))));
        assert!(*fake.0.value.lock().unwrap());
    }

    /// Monitoring continues once the device is connected again.
    #[tokio::test(start_paused = true)]
    async fn test_monitor() {
        let fake = Fake::default();
        let (manager, task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        assert!(matches!(
            device.monitor(&MONITOR, Record::new(), CancellationToken::new()).await.map(drop),
            Err(Error::NotReady),
        ));
        wait(&device, ready).await;

        let stop = CancellationToken::new();
        let mut records = device.monitor(&MONITOR, Record::new(), stop.clone()).await.unwrap();

        // Starts with the last reported value.
        for on in [true, false, true] {
            let record = records.next().await.unwrap().unwrap();
            assert_eq!(record.get(&FIELD), Some(&Value::Bool(on)));
            fake.close();
        }

        // Also stops while waiting for that.
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        let stopped = async {
            sleep(Duration::from_secs(60)).await;
            stop.cancel();
        };
        assert!(tokio::join!(records.next(), stopped).0.is_none());

        // As does stopping the manager, even while not connected.
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;
        let mut records = device.monitor(&MONITOR, Record::new(), CancellationToken::new()).await.unwrap();
        assert!(records.next().await.unwrap().is_ok());
        fake.event(rfcomm::Event::Disconnected(HEADPHONES));
        assert!(timeout(Duration::from_secs(60), records.next()).await.is_err());
        task.abort();
        assert!(records.next().await.is_none());

        // Other errors are not hidden.
        let _task = run(&manager, &CancellationToken::new());
        manager.watch_bluetooth().wait_for(is_on).await.unwrap();
        let id = MonitorId::from_static("unknown");
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;
        let result = device.monitor(&id, Record::new(), CancellationToken::new()).await;
        assert!(matches!(result.map(drop), Err(Error::UnknownMonitor(_))));
    }

    /// The device is restored if this has not been possible when stopping a
    /// monitor.
    #[tokio::test(start_paused = true)]
    async fn test_monitor_recovery() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;
        let monitoring = || fake.0.monitoring.load(Ordering::Relaxed);

        let monitor = async |stop: &CancellationToken| {
            let mut records = device.monitor(&MONITOR, Record::new(), stop.clone()).await.unwrap();
            assert!(records.next().await.unwrap().is_ok());
            assert!(monitoring());
            records
        };

        // Nothing to do.
        let stop = CancellationToken::new();
        let mut records = monitor(&stop).await;
        stop.cancel();
        assert!(records.next().await.is_none());
        assert!(!monitoring());
        assert!(device.inner.recovery.lock().unwrap().is_empty());

        // Same if it has been started again after losing the connection.
        let stop = CancellationToken::new();
        let mut records = monitor(&stop).await;
        fake.close();
        assert!(records.next().await.unwrap().is_ok());
        stop.cancel();
        assert!(records.next().await.is_none());
        assert_eq!(fake.0.ended.load(Ordering::Relaxed), 0);

        // Stopped at the same time as losing the connection.
        let stop = CancellationToken::new();
        let mut records = monitor(&stop).await;
        fake.close();
        *fake.0.stop_fails.lock().unwrap() = true;
        stop.cancel();
        assert!(!matches!(records.next().await, Some(Err(Error::ConnectionLost(_)))));
        *fake.0.stop_fails.lock().unwrap() = false;
        wait(&device, connecting).await;
        wait(&device, ready).await;
        assert!(!monitoring());

        // Stopped while not connected, also by dropping it. Done before the
        // device is ready, so that this does not end a new one.
        for dropped in [false, true] {
            let stop = CancellationToken::new();
            let mut records = monitor(&stop).await;
            fake.event(rfcomm::Event::Disconnected(HEADPHONES));
            wait(&device, disconnected).await;
            sleep(Duration::from_secs(1)).await;
            if dropped {
                drop(records);
                sleep(Duration::from_secs(1)).await;
            } else {
                stop.cancel();
                assert!(records.next().await.is_none());
            }
            assert!(monitoring());

            fake.event(rfcomm::Event::Connected(HEADPHONES));
            wait(&device, ready).await;
            assert!(!monitoring());
        }

        // Stopped while connecting again.
        let stop = CancellationToken::new();
        let mut records = monitor(&stop).await;
        *fake.0.delay.lock().unwrap() = Duration::from_secs(10);
        fake.close();
        sleep(RETRY_DELAY + Duration::from_secs(5)).await;
        assert!(fake.is_open() && connecting(&device.status().state));
        stop.cancel();
        assert!(records.next().await.is_none());
        assert!(!monitoring());
        *fake.0.delay.lock().unwrap() = Duration::ZERO;
        wait(&device, ready).await;

        // The device does not respond when stopping.
        *fake.0.stop_fails.lock().unwrap() = true;
        let stop = CancellationToken::new();
        let mut records = monitor(&stop).await;
        stop.cancel();
        assert!(matches!(records.next().await, Some(Err(Error::NoResponse))));
        assert!(records.next().await.is_none());
        assert!(!monitoring());
        assert!(device.inner.recovery.lock().unwrap().is_empty());
        assert_eq!(manager.devices().len(), 1);
    }

    /// Stopped right when starting again, which is not an error. The device is
    /// still in the state from before.
    #[tokio::test(start_paused = true)]
    async fn test_monitor_stopped() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        let mut records = device.monitor(&MONITOR, Record::new(), CancellationToken::new()).await.unwrap();
        assert!(records.next().await.unwrap().is_ok());

        fake.close();
        *fake.0.monitor_error.lock().unwrap() = Some(Error::Cancelled);
        assert!(fake.0.monitoring.load(Ordering::Relaxed));
        assert!(records.next().await.is_none());
        assert!(!fake.0.monitoring.load(Ordering::Relaxed));
        assert!(device.inner.recovery.lock().unwrap().is_empty());
    }

    /// Only continues after losing the connection if it has been started.
    #[tokio::test(start_paused = true)]
    async fn test_monitor_not_started() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        *fake.0.monitor_error.lock().unwrap() = Some(Error::ConnectionLost(None));
        let stop = CancellationToken::new();
        let result = timeout(WAIT_TIMEOUT, device.monitor(&MONITOR, Record::new(), stop)).await.unwrap();
        assert!(result.err().unwrap().is_connection_lost());
    }

    /// Stopping the manager waits until the device is restored after connecting
    /// again.
    #[tokio::test(start_paused = true)]
    async fn test_stop_while_restoring() {
        let fake = Fake::default();
        fake.power(true);
        let manager = fake.manager();
        let stop = CancellationToken::new();
        let task = run(&manager, &stop);
        manager.watch_bluetooth().wait_for(is_on).await.unwrap();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        let action = tokio::spawn({
            let device = device.clone();
            async move { device.run(&TEST, Record::new(), CancellationToken::new()).await }
        });
        fake.0.testing.subscribe().wait_for(|t| *t).await.unwrap();
        *fake.0.end_delay.lock().unwrap() = Duration::from_secs(2);
        fake.close();
        assert!(action.await.unwrap().unwrap_err().is_connection_lost());

        timeout(WAIT_TIMEOUT, async {
            while fake.0.ended.load(Ordering::Relaxed) == 0 {
                sleep(Duration::from_millis(100)).await;
            }
        }).await.unwrap();

        stop.cancel();
        task.await.unwrap().unwrap();
        assert!(!*fake.0.testing.borrow());
    }

    /// Does not keep opening Bluetooth if the events end right away.
    #[tokio::test(start_paused = true)]
    async fn test_events_end() {
        let fake = Fake::default();
        *fake.0.events_end.lock().unwrap() = true;
        let (manager, _task) = start(&fake).await;

        sleep(Duration::from_secs(60)).await;
        assert!(manager.bluetooth().is_on());
        assert!(fake.0.opened.load(Ordering::Relaxed) < 10);

        *fake.0.events_end.lock().unwrap() = false;
        sleep(MAX_RETRY_DELAY).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&first_device(&manager).await, ready).await;
    }

    /// Devices can be used without a Tokio runtime, e.g. from the main thread of
    /// an application.
    #[test]
    fn test_other_runtime() {
        let fake = Fake::default();
        fake.power(true);
        let manager = fake.manager();
        let stop = CancellationToken::new();

        let thread = std::thread::spawn({
            let (manager, stop) = (manager.clone(), stop.clone());
            move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .start_paused(true)
                    .build()
                    .unwrap()
                    .block_on(manager.run(stop))
            }
        });

        futures::executor::block_on(async {
            manager.watch_bluetooth().wait_for(is_on).await.unwrap();
            fake.event(rfcomm::Event::Connected(HEADPHONES));
            // Without time limit, which needs a Tokio runtime.
            let device = manager.watch_devices().wait_for(|d| !d.is_empty()).await.unwrap()[0].clone();
            device.watch().wait_for(|s| s.state.is_ready()).await.unwrap();

            device.set(&ON, Value::Bool(true)).await.unwrap();
            assert_eq!(value(&device.status()), Some(Value::Bool(true)));
            assert!(matches!(device.preview(&ON, Value::Bool(true)).await, Err(Error::Unsupported)));
            assert!(matches!(device.details().await, Err(Error::Unsupported)));
            device.refresh().await.unwrap();
            device.run(&TEST_END, Record::new(), CancellationToken::new()).await.unwrap();

            let mut records = device.monitor(&MONITOR, Record::new(), CancellationToken::new()).await.unwrap();
            assert!(records.next().await.unwrap().is_ok());
            fake.close();
            assert!(records.next().await.unwrap().is_ok());
        });

        stop.cancel();
        thread.join().unwrap().unwrap();
    }

    /// A change that completes after the store has been replaced does not affect
    /// the new one.
    #[tokio::test(start_paused = true)]
    async fn test_old_store() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;
        let (old, _) = device.connection().unwrap();

        *fake.0.label.lock().unwrap() = "changed".into();
        fake.close();
        wait(&device, connecting).await;
        wait(&device, ready).await;

        *fake.0.value.lock().unwrap() = true;
        old.refresh(&Device::new("test", fake.clone())).await.unwrap();
        assert_eq!(old.snapshot().value(&ON), Some(&Value::Bool(true)));
        assert_eq!(value(&device.status()), Some(Value::Bool(false)));
    }

    /// Only connects again if that has not happened yet.
    #[tokio::test(start_paused = true)]
    async fn test_no_response_reconnected() {
        let fake = Fake::default();
        let (manager, _task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;
        let (_, old) = device.connection().unwrap();

        fake.close();
        wait(&device, connecting).await;
        wait(&device, ready).await;

        old.reconnect();
        sleep(Duration::from_secs(60)).await;
        assert_eq!(fake.attempts(), 2);

        // Same for monitors.
        let (_, current) = device.connection().unwrap();
        assert!(device.connected_again(&old.device).now_or_never().is_some());
        assert!(device.connected_again(&current.device).now_or_never().is_none());

        current.reconnect();
        wait(&device, connecting).await;
        wait(&device, ready).await;
        assert_eq!(fake.attempts(), 3);
    }

    /// Running the manager again waits until it has stopped.
    #[tokio::test(start_paused = true)]
    async fn test_run_twice() {
        let fake = Fake::default();
        let (manager, task) = start(&fake).await;
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        let device = first_device(&manager).await;
        wait(&device, ready).await;

        let stop = CancellationToken::new();
        let second = run(&manager, &stop);
        let third = run(&manager, &stop);
        sleep(Duration::from_secs(60)).await;
        assert!(device.status().state.is_ready());
        assert_eq!(fake.attempts(), 1);

        task.abort();
        wait(&device, disconnected).await;
        manager.watch_bluetooth().wait_for(is_on).await.unwrap();
        fake.event(rfcomm::Event::Connected(HEADPHONES));
        wait(&device, ready).await;
        assert!(!second.is_finished());

        // Stops both of them, even though only one is running.
        stop.cancel();
        second.await.unwrap().unwrap();
        third.await.unwrap().unwrap();
    }

    #[cfg(feature = "serde")]
    #[test]
    fn test_state_serde() {
        use serde_json::{json, to_value};

        assert_eq!(to_value(BluetoothState::NotPermitted).unwrap(), json!({ "state": "not-permitted" }));

        let error = Arc::new(Error::NoResponse);
        let info = json!({
            "kind": "no-response",
            "message": "the device did not respond in time",
            "id": null,
            "reason": null,
        });

        let state = BluetoothState::Unavailable { error: error.clone() };
        assert_eq!(to_value(state).unwrap(), json!({ "state": "unavailable", "error": info }));

        let mut status = Status { name: None, state: ConnectionState::Failed { error }, snapshot: None };
        let json = json!({ "name": null, "state": "failed", "error": info, "snapshot": null });
        assert_eq!(to_value(&status).unwrap(), json);

        status.state = ConnectionState::Ready;
        assert_eq!(to_value(&status).unwrap(), json!({ "name": null, "state": "ready", "snapshot": null }));
    }

    #[cfg(feature = "serde")]
    #[test]
    fn test_known_device_serde() {
        let known = KnownDevice { address: HEADPHONES, name: Some("Headphones".into()), backend: "test".into() };
        let json = serde_json::json!({ "address": "00:00:00:00:00:01", "name": "Headphones", "backend": "test" });

        assert_eq!(serde_json::to_value(&known).unwrap(), json);
        assert_eq!(serde_json::from_value::<KnownDevice>(json).unwrap(), known);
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
        assert!(snapshot.is_current());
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
        let [known] = &manager.known_devices()[..] else { panic!("expected one device") };
        let known = known.clone();
        assert_eq!(known.backend, "test");
        assert!(Manager::new(Registry::new(), [known.clone()]).devices().is_empty());

        #[cfg(feature = "beyerdynamic")]
        {
            let known = KnownDevice { backend: "beyerdynamic".into(), ..known };
            // The device may have been saved twice.
            let manager = Manager::new(Registry::with_builtin(), [known.clone(), known.clone()]);
            assert_eq!(manager.devices().len(), 1);
            assert_eq!(manager.known_devices(), [known]);
        }

        // Renamed, and removed.
        let mut watch = manager.watch_known_devices();
        watch.mark_unchanged();
        fake.event(rfcomm::Event::PairedChanged);
        sleep(Duration::from_secs(1)).await;
        assert!(!watch.has_changed().unwrap());

        *fake.0.name.lock().unwrap() = Some("Renamed");
        fake.event(rfcomm::Event::PairedChanged);
        watch.changed().await.unwrap();
        assert_eq!(watch.borrow_and_update()[0].name.as_deref(), Some("Renamed"));
        assert_eq!(device.status().name.as_deref(), Some("Renamed"));

        *fake.0.unpaired.lock().unwrap() = true;
        fake.event(rfcomm::Event::PairedChanged);
        watch.changed().await.unwrap();
        assert!(watch.borrow_and_update().is_empty());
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
