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
//! - [`description`]: What a device is, and which settings and states it has.
//! - [`settings`]: Generic value model of settings and states.
//! - [`action`]: Actions and monitors, which produce records.
//! - [`info`]: Battery levels and device details.
//! - [`eq`]: Custom EQ.
//! - [`event`]: Changes reported by a device.

pub mod action;
pub mod backend;
pub mod backends;
pub mod description;
pub mod device;
pub mod eq;
pub mod event;
pub mod info;
pub mod registry;
pub mod settings;

mod error;
mod id;

pub use action::{ActionInfo, FieldInfo, MonitorInfo, Record};
pub use backend::{Backend, Connection, DeviceOps, Driver, RecordStream};
pub use description::{Description, Features, FormFactor, GroupInfo, Model};
pub use eq::{EqBand, EqBandInfo, EqualizerInfo};
pub use event::Event;
pub use info::{Battery, BatteryLevel, ChargingState, Details, Part};
pub use device::Device;
pub use error::Error;
pub use id::{ActionId, ChoiceName, FieldId, GroupId, Id, InvalidId, MonitorId, SettingId};
pub use registry::{Found, Registry};
pub use settings::{Category, Choice, SettingInfo, Unit, Value, ValueKind};
pub use tokio_util::sync::CancellationToken;
