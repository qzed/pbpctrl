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
//! - [`description`]: What a device is and which settings it has.
//! - [`settings`]: Generic setting model.

pub mod backend;
pub mod backends;
pub mod description;
pub mod device;
pub mod registry;
pub mod settings;

mod error;

pub use backend::{Backend, Connection, DeviceOps, Driver};
pub use description::{Description, FormFactor, Model};
pub use device::Device;
pub use error::Error;
pub use registry::{Found, Registry};
pub use settings::{Choice, SettingInfo, Value, ValueKind};
