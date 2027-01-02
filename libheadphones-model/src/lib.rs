//! Data model for describing and controlling headphones and earbuds of
//! different vendors: what a device is, which settings and states it has,
//! which actions it runs, and the values involved.
//!
//! This crate only holds data and has no dependencies besides the standard
//! library, so that vendor crates and frontends can share it. The `serde`
//! feature adds serialization.
//!
//! Labels, descriptions, and other human-readable texts are in English. To
//! translate them, use the ID of what they belong to, which does not change.
//!
//! - [`id`]: Identifiers of settings, actions, and other things.
//! - [`known`]: Identifiers that mean the same for all vendors.
//! - [`description`]: What a device is, and what it offers.
//! - [`property`]: Settings and states.
//! - [`value`]: Generic value model of properties and records.
//! - [`action`]: Actions and monitors, which produce records.
//! - [`condition`]: Conditions on the state of a device.
//! - [`info`]: How to show settings and other things, and battery levels.
//! - [`eq`]: Bands of an EQ.
//! - [`change`]: Changes reported by a device.

pub mod action;
pub mod change;
pub mod condition;
pub mod description;
pub mod eq;
pub mod id;
pub mod info;
pub mod known;
pub mod property;
pub mod value;

mod error;

pub use action::{ActionInfo, ActionStatus, FieldInfo, FieldValue, MonitorInfo, Record};
pub use description::{Description, FormFactor, GroupInfo, Model};
pub use eq::{EqBandInfo, EqPresetCurve};
pub use error::{Error, ErrorInfo, ErrorKind};
pub use change::Change;
pub use condition::{Condition, Requirement};
pub use id::{ActionId, ChoiceName, FieldId, GroupId, Id, InvalidId, MonitorId, PropertyId};
pub use info::{Battery, BatteryLevel, ChargingState, Info, Part, Prominence};
pub use property::{Access, Interruption, PropertyInfo, PropertyStatus};
pub use value::{Choice, Unit, Value, ValueKind};
