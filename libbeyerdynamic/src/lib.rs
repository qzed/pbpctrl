//! Client library for the settings protocol of current beyerdynamic
//! headphones, such as the AMIRON 300 and AVENTHO 300.
//!
//! The protocol uses the framing of Qualcomm's GAIA protocol (see the `gaia`
//! crate) with beyerdynamic's vendor ID. Depending on the chip of the device,
//! it is either sent via an actual GAIA connection (Qualcomm-based devices,
//! e.g. the AVENTHO 300), or via a custom RFCOMM service (Airoha-based
//! devices, e.g. the AMIRON 300), see [`Transport`].
//!
//! Tested with the AMIRON 300 and the AVENTHO 300.
//!
//! - [`codec`]: Frame codec for GAIA frames and the Airoha RACE frames sent on
//!   the same channel.
//! - [`link`]: Connection splitting GAIA and RACE frames.
//! - [`types`]: Types of the information provided by the device.
//! - [`settings`]: Settings that can be read and changed.
//! - [`controls`]: Touch controls, voice prompts, and media control.
//! - [`eq`]: Custom EQ.
//! - [`service`]: High-level access to information, settings, and events.

use gaia::VendorId;
use uuid::{uuid, Uuid};

pub mod codec;
pub mod controls;
pub mod eq;
pub mod link;
pub mod settings;
pub mod service;
pub mod types;

pub use codec::Codec;
pub use link::Link;
pub use service::{Error, Event, Service};


/// beyerdynamic's GAIA vendor ID.
pub const VENDOR: VendorId = VendorId(0x2e50);

/// The GAIA feature ID under which all commands are sent.
pub const FEATURE: u8 = 0x11;


/// Transport used to communicate with the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Custom RFCOMM service, used by Airoha-based devices such as the AMIRON
    /// 300. Uses GAIA framing with protocol version 4.
    Spp,

    /// GAIA service, used by Qualcomm-based devices such as the AVENTHO 300.
    /// Uses protocol version 3.
    Gaia,
}

impl Transport {
    /// All transports, in order of preference.
    pub const ALL: [Transport; 2] = [Transport::Spp, Transport::Gaia];

    /// UUID of the RFCOMM service of this transport.
    pub const fn uuid(&self) -> Uuid {
        match self {
            Self::Spp => uuid!("54943f52-bdfd-48a0-855a-3b5471a6b4ab"),
            Self::Gaia => uuid!("54943f52-bd0d-48a0-855a-3b5471a6b4ab"),
        }
    }

    /// GAIA protocol version used by this transport.
    pub const fn version(&self) -> u8 {
        match self {
            Self::Spp => 4,
            Self::Gaia => 3,
        }
    }

    /// Select the transport based on the services advertised by a device.
    pub fn detect(services: &[Uuid]) -> Option<Transport> {
        Self::ALL.into_iter().find(|t| services.contains(&t.uuid()))
    }

    /// Create a codec for this transport.
    pub fn codec(&self) -> Codec {
        Codec::new(self.version())
    }
}
