//! Linux implementation, based on BlueZ.

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::task::{Context, Poll};
use std::time::Duration;

use bluer::{AdapterEvent, AdapterProperty, DeviceEvent, DeviceProperty, ErrorKind, InternalErrorKind, SessionEvent};
use bluer::rfcomm::{Profile, ProfileHandle, ReqError, Role, SocketAddr};

use futures::StreamExt;
use futures::future::try_join;
use futures::stream::{self, BoxStream, SelectAll};

use uuid::Uuid;

use crate::{Address, DeviceInfo, Error, Event, Result, Target};


pub use bluer::rfcomm::Stream;


/// Connections and profiles are removed in the background after dropping them. So
/// try again for a short time if they are in use, before reporting this.
const BUSY_DELAY: Duration = Duration::from_millis(50);
const BUSY_MAX_TRIES: u32 = 20;


pub fn run<F, Fut, T>(f: F) -> T
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = T>,
    T: Send + 'static,
{
    crate::block_on(f)
}

pub async fn wait_closed() -> Result<()> {
    // Sockets are closed on drop, and the system cleans up everything else.
    Ok(())
}


pub async fn wait_powered_on() -> Result<()> {
    let session = bluer::Session::new().await.map_err(error)?;

    // Subscribe first, so that we do not miss any changes. Same for the adapter below.
    let mut adapters = session.events().await.map_err(error)?
        .filter(|event| std::future::ready(matches!(event, SessionEvent::AdapterAdded(_))))
        .boxed();

    loop {
        match session.default_adapter().await {
            Ok(adapter) => {
                let mut powered = adapter.events().await.map_err(error)?
                    .filter(|event| std::future::ready(is_powered(event) == Some(true)))
                    .boxed();

                if adapter.is_powered().await.map_err(error)? || powered.next().await.is_some() {
                    return Ok(());
                }

                // The adapter has been removed, so use the next one.
            }
            Err(err) if err.kind == ErrorKind::NotFound => {
                adapters.next().await.ok_or_else(|| Error::Other("Bluetooth service stopped".into()))?;
            }
            Err(err) => return Err(error(err)),
        }
    }
}

/// Whether the adapter has been turned on or off, if this is what has changed.
fn is_powered(event: &AdapterEvent) -> Option<bool> {
    match event {
        AdapterEvent::PropertyChanged(AdapterProperty::Powered(on)) => Some(*on),
        _ => None,
    }
}


#[derive(Debug, Clone)]
pub struct Session {
    session: bluer::Session,
    adapter: bluer::Adapter,
}

impl Session {
    pub async fn new() -> Result<Self> {
        let session = bluer::Session::new().await.map_err(error)?;
        let adapter = session.default_adapter().await.map_err(|err| match err.kind {
            ErrorKind::NotFound => Error::PoweredOff,
            _ => error(err),
        })?;

        if !adapter.is_powered().await.map_err(error)? {
            return Err(Error::PoweredOff);
        }

        Ok(Self { session, adapter })
    }

    pub async fn paired_devices(&self) -> Result<Vec<Device>> {
        let mut devices = Vec::new();

        for address in self.adapter.device_addresses().await.map_err(error)? {
            let device = self.device(Address::new(address.0))?;

            if device.device.is_paired().await.map_err(error)? {
                devices.push(device);
            }
        }

        // The system forgets the devices of an adapter while that is removed, but does
        // not report this as error. Check this last, as it may happen at any time.
        if !self.adapter.is_powered().await.map_err(error)? {
            return Err(Error::PoweredOff);
        }

        Ok(devices)
    }

    pub fn device(&self, address: Address) -> Result<Device> {
        let device = self.adapter.device(bluer::Address(address.bytes())).map_err(error)?;
        Ok(Device { session: self.session.clone(), device })
    }

    pub async fn events(&self) -> Result<Events> {
        Events::new(self.adapter.clone()).await
    }
}


/// Changes reported by the system.
enum Change {
    Added(bluer::Address),
    Removed(bluer::Address),
    Connected(bluer::Address, bool),
    Paired(bluer::Address, bool),

    /// The adapter has been turned off or removed.
    End,
}

/// Collects the changes of all devices, as these are reported separately.
struct Watcher {
    adapter: bluer::Adapter,
    changes: SelectAll<BoxStream<'static, Change>>,
    connected: HashSet<bluer::Address>,
    paired: HashSet<bluer::Address>,
    events: VecDeque<Event>,
    ended: bool,
}

impl Watcher {
    async fn new(adapter: bluer::Adapter) -> Result<Self> {
        // Subscribe first, so that we do not miss any devices.
        let changes = adapter.events().await.map_err(error)?
            .filter_map(|event| async move {
                match event {
                    AdapterEvent::DeviceAdded(address) => Some(Change::Added(address)),
                    AdapterEvent::DeviceRemoved(address) => Some(Change::Removed(address)),
                    event => (is_powered(&event) == Some(false)).then_some(Change::End),
                }
            })
            .chain(stream::iter([Change::End]));

        let mut watcher = Self {
            adapter,
            changes: SelectAll::new(),
            connected: HashSet::new(),
            paired: HashSet::new(),
            events: VecDeque::new(),
            ended: false,
        };

        watcher.changes.push(changes.boxed());

        // This may have changed since the session has been created.
        if !watcher.adapter.is_powered().await.map_err(error)? {
            return Err(Error::PoweredOff);
        }

        for address in watcher.adapter.device_addresses().await.map_err(error)? {
            watcher.watch(address).await;
        }

        // Nothing has changed yet.
        watcher.events.retain(|event| *event != Event::PairedChanged);

        Ok(watcher)
    }

    /// Start watching a device.
    async fn watch(&mut self, address: bluer::Address) {
        // This only fails if the device has been removed in the meantime.
        if let Err(err) = self.try_watch(address).await {
            tracing::debug!(%address, "failed to watch device: {err}");
        }
    }

    async fn try_watch(&mut self, address: bluer::Address) -> bluer::Result<()> {
        let device = self.adapter.device(address)?;

        let changes = device.events().await?
            .filter_map(move |event| async move {
                match event {
                    DeviceEvent::PropertyChanged(DeviceProperty::Connected(connected)) => {
                        Some(Change::Connected(address, connected))
                    }
                    DeviceEvent::PropertyChanged(DeviceProperty::Paired(paired)) => {
                        Some(Change::Paired(address, paired))
                    }
                    _ => None,
                }
            });

        self.changes.push(changes.boxed());

        let connected = device.is_connected().await?;
        self.update(address, connected);

        let paired = device.is_paired().await?;
        self.update_paired(address, paired);

        Ok(())
    }

    fn update(&mut self, address: bluer::Address, connected: bool) {
        if connected && self.connected.insert(address) {
            self.events.push_back(Event::Connected(Address::new(address.0)));
        } else if !connected && self.connected.remove(&address) {
            self.events.push_back(Event::Disconnected(Address::new(address.0)));
        }
    }

    /// Only reports actual changes, as the system also adds and removes devices that
    /// are just nearby.
    fn update_paired(&mut self, address: bluer::Address, paired: bool) {
        let changed = if paired { self.paired.insert(address) } else { self.paired.remove(&address) };

        if changed {
            self.events.push_back(Event::PairedChanged);
        }
    }

    async fn next(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Some(event);
            }

            if self.ended {
                return None;
            }

            match self.changes.next().await? {
                Change::Added(address) => self.watch(address).await,
                Change::Removed(address) => {
                    self.update(address, false);
                    self.update_paired(address, false);
                }
                Change::Connected(address, connected) => self.update(address, connected),
                Change::Paired(address, paired) => self.update_paired(address, paired),
                Change::End => {
                    self.ended = true;

                    // The system may not report these in time.
                    for address in std::mem::take(&mut self.connected) {
                        self.events.push_back(Event::Disconnected(Address::new(address.0)));
                    }
                }
            }
        }
    }
}

pub struct Events(BoxStream<'static, Event>);

impl Events {
    async fn new(adapter: bluer::Adapter) -> Result<Self> {
        let watcher = Watcher::new(adapter).await?;

        let events = stream::unfold(watcher, |mut watcher| async move {
            let event = watcher.next().await?;
            Some((event, watcher))
        });

        Ok(Self(events.boxed()))
    }

    pub fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        self.0.poll_next_unpin(cx)
    }
}

impl std::fmt::Debug for Events {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Events").finish_non_exhaustive()
    }
}


#[derive(Debug, Clone)]
pub struct Device {
    session: bluer::Session,
    device: bluer::Device,
}

impl Device {
    pub fn address(&self) -> Address {
        Address::new(self.device.address().0)
    }

    pub async fn info(&self) -> Result<DeviceInfo> {
        let services = self.device.uuids().await.map_err(error)?.unwrap_or_default();

        let mut services: Vec<_> = services.into_iter().collect();
        services.sort_unstable();

        Ok(DeviceInfo {
            name: self.device.name().await.map_err(error)?,
            class: self.device.class().await.map_err(error)?,
            connected: self.device.is_connected().await.map_err(error)?,
            services,
        })
    }

    pub async fn update_services(&self) -> Result<()> {
        const TIMEOUT: Duration = Duration::from_secs(10);

        // BlueZ does this on its own once the device is connected, so just wait for it.
        tokio::time::timeout(TIMEOUT, self.wait_services()).await
            .map_err(|_| Error::Timeout)?
    }

    async fn wait_services(&self) -> Result<()> {
        // Subscribe first, so that we do not miss any changes.
        let mut events = self.device.events().await.map_err(error)?.boxed();

        if self.device.is_connected().await.map_err(error)? {
            if self.device.is_services_resolved().await.map_err(error)? {
                return Ok(());
            }

            while let Some(DeviceEvent::PropertyChanged(property)) = events.next().await {
                match property {
                    DeviceProperty::ServicesResolved(true) => return Ok(()),
                    DeviceProperty::Connected(false) => break,
                    _ => {}
                }
            }
        }

        Err(Error::Other("the device is not connected".into()))
    }

    pub async fn connect(&self, target: Target) -> Result<Stream> {
        match target {
            Target::Service(uuid) => self.connect_service(uuid).await,
            Target::Channel(channel) => self.connect_channel(channel).await,
        }
    }

    async fn connect_channel(&self, channel: u8) -> Result<Stream> {
        let address = SocketAddr::new(self.device.address(), channel);

        for _ in 0..BUSY_MAX_TRIES {
            match Stream::connect(address).await {
                Err(err) if err.kind() == std::io::ErrorKind::ResourceBusy => {
                    tokio::time::sleep(BUSY_DELAY).await;
                }
                result => return result.map_err(|err| Error::Other(err.into())),
            }
        }

        Err(Error::Busy)
    }

    async fn connect_service(&self, uuid: Uuid) -> Result<Stream> {
        tracing::debug!(%uuid, "registering profile");

        // Registering a profile must not be cancelled, as it would never be removed
        // in that case. So do this in a separate task, which continues to run if we
        // get dropped. The profile is then removed by dropping the handle.
        let mut handle = tokio::spawn(register_profile(self.session.clone(), uuid)).await
            .map_err(|err| Error::Other(err.into()))??;

        tracing::debug!(%uuid, "connecting to profile");
        let (_, stream) = try_join(
            self.connect_profile(uuid),
            self.accept_connection(&mut handle),
        ).await?;

        Ok(stream)
    }

    async fn connect_profile(&self, uuid: Uuid) -> Result<()> {
        const RETRY_DELAY: Duration = Duration::from_secs(1);
        const MAX_TRIES: u32 = 4;

        const PROFILE_UNAVAILABLE: &str = "org.bluez.Error.BREDR.ProfileUnavailable";

        let mut i = 1;
        while let Err(err) = self.device.connect_profile(&uuid).await {
            if i >= MAX_TRIES {
                return Err(match &err.kind {
                    ErrorKind::NotAvailable => Error::ServiceNotFound(uuid),
                    ErrorKind::Internal(InternalErrorKind::DBus(name)) if name == PROFILE_UNAVAILABLE => {
                        Error::ServiceNotFound(uuid)
                    }
                    _ => error(err),
                });
            }

            tracing::debug!(error=?err, "connecting to profile failed, trying again ({i}/{MAX_TRIES})");
            i += 1;

            tokio::time::sleep(RETRY_DELAY).await;
        }

        tracing::debug!(address=%self.address(), %uuid, "profile connected");
        Ok(())
    }

    async fn accept_connection(&self, handle: &mut ProfileHandle) -> Result<Stream> {
        while let Some(req) = handle.next().await {
            tracing::debug!(address=%req.device(), "received new profile connection request");

            if req.device() == self.device.address() {
                tracing::debug!(address=%req.device(), "accepting profile connection request");
                return req.accept().map_err(error);
            } else {
                req.reject(ReqError::Rejected);
            }
        }

        Err(Error::Other("profile terminated without requests".into()))
    }
}


async fn register_profile(session: bluer::Session, uuid: Uuid) -> Result<ProfileHandle> {
    let profile = Profile {
        uuid,
        role: Some(Role::Client),
        require_authentication: Some(false),
        require_authorization: Some(false),
        auto_connect: Some(false),
        ..Default::default()
    };

    for _ in 0..BUSY_MAX_TRIES {
        match session.register_profile(profile.clone()).await {
            // This means that the UUID is already registered by us.
            Err(err) if err.kind == ErrorKind::NotPermitted => tokio::time::sleep(BUSY_DELAY).await,
            result => return result.map_err(error),
        }
    }

    Err(Error::Busy)
}

fn error(err: bluer::Error) -> Error {
    // Reported by the message bus if its policy does not allow to use BlueZ.
    const ACCESS_DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";

    match &err.kind {
        ErrorKind::NotReady => Error::PoweredOff,
        ErrorKind::Internal(InternalErrorKind::DBus(name)) if name == ACCESS_DENIED => Error::PermissionDenied,
        _ => Error::Other(err.into()),
    }
}
