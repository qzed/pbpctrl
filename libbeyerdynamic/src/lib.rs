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
use tokio::io::{AsyncRead, AsyncWrite};
use uuid::{uuid, Uuid};

pub mod codec;
pub mod controls;
pub mod eq;
pub mod generic;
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


/// Whether a device is supported, based on the information the system has
/// about it, without connecting. See [`Transport::detect`].
pub fn is_compatible(info: &rfcomm::DeviceInfo) -> bool {
    Transport::detect(info).is_some()
}

/// GAIA client for a connection to a device.
pub type Client<T> = gaia::Client<Link<T>>;

/// Set up the protocol on a connection opened to the RFCOMM service of the
/// given transport, see [`Transport::uuid`].
///
/// The returned client must be run, see [`gaia::Client::run`], for the
/// service to work.
pub fn connect<T>(io: T, transport: Transport) -> (Client<T>, Service)
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let (link, race) = Link::new(io, transport.codec());
    let client = gaia::Client::new(link);

    let service = match transport {
        Transport::Spp => Service::new(client.handle()).with_race(race),
        Transport::Gaia => Service::new(client.handle()),
    };

    (client, service)
}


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

    /// Select the transport based on the information the system has about a
    /// device, without connecting.
    ///
    /// The service UUIDs are specific to beyerdynamic. However, the AMIRON
    /// 300 also has a separate Bluetooth LE identity, which advertises the
    /// same UUID as GATT service, but cannot be used for RFCOMM. As only
    /// Bluetooth Classic devices have a device class, this is used to tell
    /// them apart.
    pub fn detect(info: &rfcomm::DeviceInfo) -> Option<Transport> {
        info.class?;

        Self::ALL.into_iter().find(|t| info.services.contains(&t.uuid()))
    }

    /// Create a codec for this transport.
    pub fn codec(&self) -> Codec {
        Codec::new(self.version())
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_compatible() {
        let other = uuid!("0000110b-0000-1000-8000-00805f9b34fb");

        let info = |class: Option<u32>, services: &[Uuid]| {
            let mut info = rfcomm::DeviceInfo::default();
            info.class = class;
            info.services = services.to_vec();
            info
        };

        assert!(is_compatible(&info(Some(0x240404), &[other, Transport::Spp.uuid()])));
        assert!(is_compatible(&info(Some(0x2c4404), &[Transport::Gaia.uuid()])));
        assert!(!is_compatible(&info(Some(0x240404), &[other])));

        // Bluetooth LE identity of the AMIRON 300.
        assert!(!is_compatible(&info(None, &[other, Transport::Spp.uuid()])));

        let both = info(Some(0x240404), &[Transport::Gaia.uuid(), Transport::Spp.uuid()]);
        assert_eq!(Transport::detect(&both), Some(Transport::Spp));
    }
}
