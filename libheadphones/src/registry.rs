//! Finding supported devices and connecting to them.

use std::sync::Arc;

use crate::{Backend, Connection, Error};


/// The available backends.
#[derive(Clone, Default)]
pub struct Registry {
    backends: Vec<Arc<dyn Backend>>,
}

impl Registry {
    /// Registry without any backends.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registry with all backends included in this build, see
    /// [`backends`](crate::backends).
    pub fn with_builtin() -> Self {
        Self { backends: crate::backends::builtin() }
    }

    /// Add a backend. Backends registered first take precedence if more
    /// than one supports a device.
    pub fn register(&mut self, backend: impl Backend + 'static) {
        self.backends.push(Arc::new(backend));
    }

    /// The registered backends, in order of precedence.
    pub fn backends(&self) -> impl Iterator<Item = &dyn Backend> {
        self.backends.iter().map(|b| b.as_ref())
    }

    /// The backend supporting a device, based on the information the system
    /// has about it.
    pub fn probe(&self, info: &rfcomm::DeviceInfo) -> Option<Arc<dyn Backend>> {
        self.backends.iter().find(|b| b.probe(info)).cloned()
    }

    /// Paired devices supported by any backend. Devices that are currently
    /// connected come first.
    ///
    /// Devices that are not connected are not included if the system does not
    /// know their services. If it does not for a connected device, this asks
    /// the device, which may take a moment.
    pub async fn discover(&self, session: &rfcomm::Session) -> Result<Vec<Found>, Error> {
        let mut found = Vec::new();

        for device in session.paired_devices().await.map_err(Error::bluetooth)? {
            let address = device.address();

            match self.identify(device).await {
                Ok(Some(device)) => {
                    tracing::debug!(%address, backend=device.backend.id(), "found supported device");
                    found.push(device);
                },
                Ok(None) => tracing::trace!(%address, "device not supported"),
                Err(err) => tracing::debug!(%address, "failed to get device info: {err}"),
            }
        }

        // Stable, so otherwise the order of the system is kept.
        found.sort_by_key(|f| !f.info.connected);

        Ok(found)
    }

    /// Find the backend for a specific device.
    pub async fn find(&self, device: rfcomm::Device) -> Result<Found, Error> {
        self.identify(device).await.map_err(Error::bluetooth)?.ok_or(Error::NoBackend)
    }

    /// Find the backend for a device, asking the device for its services if
    /// it is connected and the system does not know them.
    async fn identify(&self, device: rfcomm::Device) -> Result<Option<Found>, rfcomm::Error> {
        let info = device.info().await?;

        if info.connected {
            self.identify_connected(device, info).await
        } else {
            Ok(self.found(device, info))
        }
    }

    /// Like [`Self::identify`], for a device that is known to be connected.
    pub(crate) async fn identify_connected(
        &self,
        device: rfcomm::Device,
        mut info: rfcomm::DeviceInfo,
    ) -> Result<Option<Found>, rfcomm::Error> {
        // Only Bluetooth Classic devices have a class, others do not support
        // RFCOMM.
        if info.services.is_empty() && info.class.is_some() {
            tracing::debug!(address=%device.address(), "services not known, asking the device");
            device.update_services().await?;
            info = device.info().await?;
        }

        Ok(self.found(device, info))
    }

    /// The device, if any backend supports it.
    pub(crate) fn found(&self, device: rfcomm::Device, info: rfcomm::DeviceInfo) -> Option<Found> {
        let backend = self.probe(&info)?;
        Some(Found { device, info, backend })
    }
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.backends().map(|b| b.id())).finish()
    }
}


/// A device supported by a backend.
#[derive(Clone)]
pub struct Found {
    pub device: rfcomm::Device,

    /// Information the system had about the device when it was found.
    pub info: rfcomm::DeviceInfo,

    /// The backend supporting the device.
    pub backend: Arc<dyn Backend>,
}

impl Found {
    pub fn address(&self) -> rfcomm::Address {
        self.device.address()
    }

    /// Name of the device, as known to the system.
    pub fn name(&self) -> Option<&str> {
        self.info.name.as_deref()
    }

    /// Connect to the device, see [`Backend::connect`].
    pub async fn connect(&self) -> Result<Connection, Error> {
        self.backend.connect(&self.device, &self.info).await
    }

    /// Connect to the device again after the connection has been lost.
    ///
    /// Waits until the system reports that the device is connected, and then
    /// tries until it succeeds. Does not time out, and continues while Bluetooth
    /// is turned off. Only fails if the application is not allowed to use
    /// Bluetooth any more.
    pub async fn reconnect(&self) -> Result<Connection, Error> {
        crate::manager::reconnect(self).await.map_err(Error::bluetooth)
    }
}

impl std::fmt::Debug for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Found")
            .field("device", &self.device)
            .field("info", &self.info)
            .field("backend", &self.backend.id())
            .finish()
    }
}


#[cfg(test)]
mod test {
    use futures::future::BoxFuture;
    use uuid::{uuid, Uuid};

    use super::*;

    const SERVICE: Uuid = uuid!("00000000-0000-0000-0000-000000000001");

    struct Fake(&'static str);

    impl Backend for Fake {
        fn id(&self) -> &'static str {
            self.0
        }

        fn name(&self) -> &'static str {
            self.0
        }

        fn probe(&self, info: &rfcomm::DeviceInfo) -> bool {
            info.services.contains(&SERVICE)
        }

        fn connect<'a>(
            &'a self,
            _device: &'a rfcomm::Device,
            _info: &'a rfcomm::DeviceInfo,
        ) -> BoxFuture<'a, Result<Connection, Error>> {
            Box::pin(async { Err(Error::Unsupported) })
        }
    }

    fn info(services: Vec<Uuid>) -> rfcomm::DeviceInfo {
        let mut info = rfcomm::DeviceInfo::default();
        info.class = Some(0x240404);
        info.services = services;
        info
    }

    #[test]
    fn test_register() {
        let mut registry = Registry::new();
        assert!(registry.probe(&info(vec![SERVICE])).is_none());

        registry.register(Fake("first"));
        registry.register(Fake("second"));

        // Backends registered first take precedence.
        let backend = registry.probe(&info(vec![SERVICE])).unwrap();
        assert_eq!(backend.id(), "first");

        assert!(registry.probe(&info(vec![])).is_none());
        assert_eq!(registry.backends().map(|b| b.id()).collect::<Vec<_>>(), ["first", "second"]);
    }

    #[test]
    fn test_builtin() {
        let registry = Registry::with_builtin();

        #[cfg(feature = "googlepixel")]
        {
            let pixel = info(vec![googlepixel::UUID]);
            assert_eq!(registry.probe(&pixel).unwrap().id(), "googlepixel");
        }

        #[cfg(feature = "beyerdynamic")]
        {
            let amiron = info(vec![beyerdynamic::Transport::Spp.uuid()]);
            assert_eq!(registry.probe(&amiron).unwrap().id(), "beyerdynamic");
        }

        assert!(registry.probe(&info(vec![SERVICE])).is_none());
    }
}
