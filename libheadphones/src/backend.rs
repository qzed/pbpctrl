//! Interface for adding support for a vendor.

use std::any::Any;
use std::pin::Pin;

use futures::future::BoxFuture;
use futures::stream::BoxStream;

use tokio_util::sync::CancellationToken;

use crate::action::{ActionInfo, MonitorInfo, Record};
use crate::description::Description;
use crate::change::Change;
use crate::info::Battery;
use crate::property::PropertyInfo;
use crate::value::Value;
use crate::{Device, Error};


/// Keeps the connection to a device running and must be polled for the
/// [`Device`] to work, e.g. by spawning it or in a `select!` next to the code
/// using the device. Completes when the connection is closed.
pub type Driver = Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>;

/// A connected device and the driver keeping the connection running.
pub type Connection = (Device, Driver);

/// Records reported by a monitor, see [`Device::monitor`].
pub type RecordStream = BoxStream<'static, Result<Record, Error>>;

/// Changes reported by a device, see [`Device::changes`].
pub type ChangeStream = BoxStream<'static, Result<Change, Error>>;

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

    /// What the device is and which properties it has, see
    /// [`Device::describe`]. Only called once per connection.
    fn describe(&self) -> BoxFuture<'_, Result<Description, Error>>;

    /// Read a property of the description. Only called for readable
    /// properties.
    fn get<'a>(&'a self, property: &'a PropertyInfo) -> BoxFuture<'a, Result<Value, Error>>;

    /// Read several properties of the description, in the given order, e.g.
    /// to read properties stored together only once. Only called for
    /// readable properties. Reads them one after the other by default.
    fn get_many<'a>(&'a self, properties: &'a [&'a PropertyInfo]) -> BoxFuture<'a, Vec<Result<Value, Error>>> {
        Box::pin(async move {
            let mut values = Vec::with_capacity(properties.len());

            for property in properties {
                values.push(self.get(property).await);
            }

            values
        })
    }

    /// Change a setting of the description. The value is not necessarily
    /// offered, see [`Device::set_unchecked`], but must be rejected if it
    /// does not have the right type or cannot be sent to the device.
    fn set<'a>(&'a self, property: &'a PropertyInfo, value: Value) -> BoxFuture<'a, Result<(), Error>>;

    /// Battery levels, see [`Device::battery`]. Not implemented for devices
    /// without any.
    fn battery(&self) -> BoxFuture<'_, Result<Battery, Error>> {
        Box::pin(async { Err(Error::Unsupported) })
    }

    /// Device details, see [`Device::details`]. Must be implemented if the
    /// description lists detail fields.
    fn details(&self) -> BoxFuture<'_, Result<Record, Error>> {
        Box::pin(async { Err(Error::Unsupported) })
    }

    /// Apply a value of a setting without storing it, see
    /// [`Device::preview`]. Must be implemented if the description has
    /// properties with [`Access::preview`](crate::Access::preview).
    fn preview<'a>(&'a self, _property: &'a PropertyInfo, _value: Value) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Err(Error::Unsupported) })
    }

    /// Changes reported by the device, see [`Device::changes`], with values of
    /// the kind of the property. Those of properties that are not in the
    /// description are ignored. Ends with an error when the device stops
    /// reporting. Must be implemented if the description has properties with
    /// [`Access::notify`](crate::Access::notify).
    fn changes(&self) -> BoxFuture<'_, Result<ChangeStream, Error>> {
        Box::pin(async { Err(Error::Unsupported) })
    }

    /// Run an action of the description, see [`Device::run`]. The parameters
    /// have been checked, and defaults are filled in. Always completed.
    ///
    /// Must restore the normal operation of the device before completing, also
    /// after an error. If that fails, the respective error takes precedence:
    /// with any error other than [`Error::ConnectionLost`] and
    /// [`Error::NoResponse`], in particular [`Error::Cancelled`], the device is
    /// taken as restored.
    fn run<'a>(
        &'a self,
        _action: &'a ActionInfo,
        _params: Record,
        _stop: CancellationToken,
    ) -> BoxFuture<'a, Result<Record, Error>> {
        Box::pin(async { Err(Error::Unsupported) })
    }

    /// Start a monitor of the description, see [`Device::monitor`]. The
    /// parameters have been checked, and defaults are filled in. The stream is
    /// always polled until it ends, and must restore the normal operation of
    /// the device before that.
    fn monitor<'a>(
        &'a self,
        _monitor: &'a MonitorInfo,
        _params: Record,
        _stop: CancellationToken,
    ) -> BoxFuture<'a, Result<RecordStream, Error>> {
        Box::pin(async { Err(Error::Unsupported) })
    }
}
