//! Support for the RACE protocol of Airoha-based Bluetooth audio devices.
//!
//! RACE is Airoha's protocol for device configuration and control. Devices
//! usually carry it on the same channel as a vendor's own protocol, so this
//! crate does not manage a connection itself: The transport forwards RACE
//! frames to a [`race::Handle`] and sends the frames it receives from it.
//!
//! - [`race`]: Frames and requests.
//! - [`nvkey`]: Reading persistent configuration entries (NVKeys).
//! - [`peq`]: Parametric EQ: configuration and coefficient calculation.

pub mod nvkey;
pub mod peq;
pub mod race;
