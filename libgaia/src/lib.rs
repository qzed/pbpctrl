//! Client library for the GAIA protocol.
//!
//! GAIA ("Generic Application Interface Architecture") is a protocol designed
//! by Qualcomm (originally CSR) for controlling Bluetooth audio devices. It is
//! used by Qualcomm-based headphones, but some vendors also use its framing on
//! devices with chips from other manufacturers.
//!
//! Every packet carries a 16-bit vendor ID, which acts as a namespace for its
//! commands. Qualcomm's own commands are just one vendor among others, and a
//! single connection can carry commands of multiple vendors.
//!
//! This crate implements version 3 of the protocol (and the identically
//! structured version 4) over a byte stream, such as an RFCOMM connection:
//!
//! - [`packet`]: Packet types, i.e. vendor IDs, command IDs, and packet kinds.
//! - [`codec`]: Frame codec, converting packets to and from bytes.
//! - [`client`]: Client for sending commands, receiving their responses, and
//!   receiving notifications.

use uuid::{uuid, Uuid};

/// UUID of the RFCOMM service under which GAIA is advertised by Qualcomm's
/// reference firmware.
///
/// Defined as `00001107-d102-11e1-9b23-00025b00a5a5`. Note that some devices
/// advertise GAIA under a vendor-specific UUID instead.
pub const UUID: Uuid = uuid!("00001107-d102-11e1-9b23-00025b00a5a5");

pub mod client;
pub mod codec;
pub mod packet;

pub use client::{Client, ClientHandle, Error};
pub use codec::Codec;
pub use packet::{CommandId, Packet, PacketKind, VendorId};
