//! Linux implementation, based on BlueZ.

use std::future::Future;
use std::time::Duration;

use bluer::{AdapterEvent, AdapterProperty, ErrorKind, InternalErrorKind, SessionEvent};
use bluer::rfcomm::{Profile, ProfileHandle, ReqError, Role, SocketAddr};

use futures::StreamExt;
use futures::future::try_join;

use uuid::Uuid;

use crate::{Address, DeviceInfo, Error, Result, Target};


pub use bluer::rfcomm::Stream;


/// Connections and profiles are removed in the background after dropping them. So
/// try again for a short time if they are in use, before reporting this.
const BUSY_TIMEOUT: Duration = Duration::from_millis(50);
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
        let adapter = session.default_adapter().await.map_err(error)?;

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

        Ok(devices)
    }

    pub fn device(&self, address: Address) -> Result<Device> {
        let device = self.adapter.device(bluer::Address(address.bytes())).map_err(error)?;
        Ok(Device { session: self.session.clone(), device })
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
                    tokio::time::sleep(BUSY_TIMEOUT).await;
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
        const RETRY_TIMEOUT: Duration = Duration::from_secs(1);
        const MAX_TRIES: u32 = 3;

        const PROFILE_UNAVAILABLE: &str = "org.bluez.Error.BREDR.ProfileUnavailable";

        let mut i = 0;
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
            i += 1;

            tracing::debug!(error=?err, "connecting to profile failed, trying again ({}/{})", i, MAX_TRIES);

            tokio::time::sleep(RETRY_TIMEOUT).await;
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
            Err(err) if err.kind == ErrorKind::NotPermitted => tokio::time::sleep(BUSY_TIMEOUT).await,
            result => return result.map_err(error),
        }
    }

    Err(Error::Busy)
}

fn error(err: bluer::Error) -> Error {
    match err.kind {
        ErrorKind::NotReady => Error::PoweredOff,
        _ => Error::Other(err.into()),
    }
}
