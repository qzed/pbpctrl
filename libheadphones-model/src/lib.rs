//! Data model for describing and controlling headphones and earbuds of
//! different vendors: what a device is, which settings and states it has,
//! which actions it runs, and the values involved.
//!
//! This crate only holds data and has no dependencies besides the standard
//! library, so that vendor crates and frontends can share it. The `serde`
//! feature adds serialization.
//!
//! - [`id`]: Identifiers of settings, actions, and other things.
//! - [`known`]: Identifiers that mean the same for all vendors.
//! - [`description`]: What a device is, and what it offers.
//! - [`property`]: Settings and states.
//! - [`value`]: Generic value model of properties and records.
//! - [`action`]: Actions and monitors, which produce records.
//! - [`info`]: Battery levels and device details.
//! - [`eq`]: Custom EQ.
//! - [`change`]: Changes reported by a device.

pub mod action;
pub mod change;
pub mod description;
pub mod eq;
pub mod id;
pub mod info;
pub mod known;
pub mod property;
pub mod value;

mod error;

pub use action::{ActionInfo, FieldInfo, MonitorInfo, Record};
pub use description::{Description, Features, FormFactor, GroupInfo, Model};
pub use eq::{EqBand, EqBandInfo, EqualizerInfo};
pub use error::Error;
pub use change::Change;
pub use id::{ActionId, ChoiceName, FieldId, GroupId, Id, InvalidId, MonitorId, PropertyId};
pub use info::{Battery, BatteryLevel, ChargingState, Details, Part};
pub use property::{Access, PropertyInfo};
pub use value::{Choice, Unit, Value, ValueKind};
