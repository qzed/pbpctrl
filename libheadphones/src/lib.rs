//! Unified access to headphones and earbuds of different vendors.
//!
//! Each vendor is supported by a [`Backend`], which translates between the
//! vendor crate and the interface here. Backends do not contain any device
//! specifics: these belong into the respective vendor crate. The
//! [`Registry`] holds the available backends and finds supported devices.
//!
//! - [`backend`]: Interface for adding support for a vendor.
//! - [`registry`]: Finding supported devices and connecting to them.
//! - [`device`]: Access to a connected device.
//! - [`store`]: Last known values of a device, kept up to date.
//! - [`manager`]: Staying connected to all supported devices.
//!
//! Applications usually only need the [`Manager`].
//!
//! The data model, e.g. descriptions and values, is defined in the
//! [`headphones_model`] crate and re-exported here.

pub mod backend;
pub mod backends;
pub mod device;
pub mod manager;
pub mod registry;
pub mod store;
mod task;

pub use headphones_model::{action, change, condition, description, eq, id, info, property, value};
pub use headphones_model::*;

pub use backend::{Backend, ChangeStream, Connection, DeviceOps, Driver, RecordStream};
pub use device::Device;
pub use manager::{BluetoothState, ConnectionState, KnownDevice, ManagedDevice, Manager, Status};
pub use registry::{Found, Registry};
pub use store::{Snapshot, Store};

/// Access to Bluetooth, e.g. [`rfcomm::run`] for programs without a user
/// interface.
pub use rfcomm;
pub use rfcomm::Address;
pub use tokio_util::sync::CancellationToken;
