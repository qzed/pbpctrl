//! Data model for describing and controlling headphones and earbuds of
//! different vendors: what a device is, which settings and states it has,
//! which actions it runs, and the values involved.
//!
//! This crate only holds data and has no dependencies besides the standard
//! library, so that vendor crates and frontends can share it. The `serde`
//! feature adds serialization.
//!
//! - [`id`]: Identifiers of settings, actions, and other things.
//! - [`description`]: What a device is, and which settings and states it has.
//! - [`settings`]: Generic value model of settings and states.
//! - [`action`]: Actions and monitors, which produce records.
//! - [`info`]: Battery levels and device details.
//! - [`eq`]: Custom EQ.
//! - [`event`]: Changes reported by a device.

pub mod action;
pub mod description;
pub mod eq;
pub mod event;
pub mod id;
pub mod info;
pub mod settings;

mod error;

pub use action::{ActionInfo, FieldInfo, MonitorInfo, Record};
pub use description::{Description, Features, FormFactor, GroupInfo, Model};
pub use eq::{EqBand, EqBandInfo, EqualizerInfo};
pub use error::Error;
pub use event::Event;
pub use id::{ActionId, ChoiceName, FieldId, GroupId, Id, InvalidId, MonitorId, SettingId};
pub use info::{Battery, BatteryLevel, ChargingState, Details, Part};
pub use settings::{Category, Choice, SettingInfo, Unit, Value, ValueKind};
