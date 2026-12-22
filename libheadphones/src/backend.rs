//! Interface for adding support for a vendor.

use std::pin::Pin;

use futures::future::BoxFuture;

use crate::{Device, Error};


/// Keeps the connection to a device running and must be polled for the
/// [`Device`] to work, e.g. by spawning it or in a `select!` next to the code
/// using the device. Completes when the connection is closed.
pub type Driver = Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>;

/// A connected device and the driver keeping the connection running.
pub type Connection = (Box<dyn Device>, Driver);

/// Support for the devices of a vendor.
///
/// Backends are registered in a [`Registry`](crate::Registry), which asks
/// each of them whether it supports a device and then uses it to connect.
pub trait Backend: Send + Sync {
    /// Stable ID of this backend, e.g. `googlepixel`.
    fn id(&self) -> &'static str;

    /// Name of the vendor or device family, e.g. `Google Pixel Buds`.
    fn name(&self) -> &'static str;

    /// Whether this backend supports the device, based on the information
    /// the system has about it. Must not connect to the device.
    fn probe(&self, info: &rfcomm::DeviceInfo) -> bool;

    /// Connect to a device this backend supports, see [`Backend::probe`].
    /// Does not time out: if the device is not in range, this may take a
    /// while. The attempt can be aborted by dropping the future.
    fn connect<'a>(
        &'a self,
        device: &'a rfcomm::Device,
        info: &'a rfcomm::DeviceInfo,
    ) -> BoxFuture<'a, Result<Connection, Error>>;
}
