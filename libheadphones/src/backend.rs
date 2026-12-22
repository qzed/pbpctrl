//! Interface for adding support for a vendor.

use std::any::Any;
use std::pin::Pin;

use futures::future::BoxFuture;

use crate::description::Description;
use crate::info::{Battery, Details};
use crate::settings::{SettingInfo, Value};
use crate::{Device, Error};


/// Keeps the connection to a device running and must be polled for the
/// [`Device`] to work, e.g. by spawning it or in a `select!` next to the code
/// using the device. Completes when the connection is closed.
pub type Driver = Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>;

/// A connected device and the driver keeping the connection running.
pub type Connection = (Device, Driver);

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

/// Operations on a connected device, implemented by backends. Frontends use
/// [`Device`], which adds caching and checks.
pub trait DeviceOps: Send + Sync {
    /// The service of the vendor crate, see [`Device::vendor`].
    fn vendor(&self) -> &dyn Any;

    /// What the device is and which settings it has, see
    /// [`Device::describe`]. Only called once per connection.
    fn describe(&self) -> BoxFuture<'_, Result<Description, Error>>;

    /// Read a setting from the description.
    fn get<'a>(&'a self, setting: &'a SettingInfo) -> BoxFuture<'a, Result<Value, Error>>;

    /// Change a setting from the description. The value is not necessarily
    /// offered, see [`Device::set_unchecked`], but must be rejected if it
    /// does not have the right type or cannot be sent to the device.
    fn set<'a>(&'a self, setting: &'a SettingInfo, value: Value) -> BoxFuture<'a, Result<(), Error>>;

    /// Battery levels, see [`Device::battery`]. Must be implemented if the
    /// description lists this feature.
    fn battery(&self) -> BoxFuture<'_, Result<Battery, Error>> {
        Box::pin(async { Err(Error::Unsupported) })
    }

    /// Device details, see [`Device::details`]. Must be implemented if the
    /// description lists this feature.
    fn details(&self) -> BoxFuture<'_, Result<Details, Error>> {
        Box::pin(async { Err(Error::Unsupported) })
    }
}
