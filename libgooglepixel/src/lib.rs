//! Access to Google Pixel Buds via the Maestro protocol.
//!
//! Builds on [`maestro`] and handles what depends on the device, such as
//! detecting compatible devices, the model, and setting up the connection.
//! Verified with the Pixel Buds Pro and Pixel Buds Pro 2.

pub mod extras;
pub mod generic;
pub mod service;
pub mod settings;
pub mod shared;
pub mod states;
pub mod types;

#[cfg(test)]
mod fake;

#[cfg_attr(not(feature = "sound"), path = "sound_stub.rs")]
mod sound;

pub use maestro;
pub use service::{Error, Service};
pub use types::{Event, Model};

use maestro::protocol::codec::Codec;
use maestro::protocol::utils;
use maestro::pwrpc::Status;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::Framed;
use uuid::Uuid;


/// UUID of the RFCOMM service carrying the Maestro protocol.
pub const UUID: Uuid = maestro::UUID;

/// Bluetooth classes of the Pixel Buds Pro and Pixel Buds Pro 2.
const CLASSES: [u32; 2] = [0x240404, 0x244404];

/// Whether a device is supported, based on the information the system has
/// about it, without connecting: its Bluetooth class and advertised services.
pub fn is_compatible(info: &rfcomm::DeviceInfo) -> bool {
    info.class.is_some_and(|class| CLASSES.contains(&class)) && info.services.contains(&UUID)
}


/// RPC client for a connection, which needs to be run, see
/// [`maestro::pwrpc::client::Client::run`].
pub type Client<T> = maestro::pwrpc::client::Client<Framed<T, Codec>>;

/// Set up the protocol on a connection to the RFCOMM service with [`UUID`].
///
/// Returns the client, which needs to be run for the service to work, and
/// the service. Fails with [`Error::NoResponse`] if the buds do not respond.
pub async fn connect<T>(io: T) -> Result<(Client<T>, Service), Error>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let mut client = maestro::pwrpc::client::Client::new(Codec::new().wrap(io));

    let channel = utils::resolve_channel(&mut client).await
        .map_err(|err| match err.code() {
            Status::DeadlineExceeded => Error::NoResponse,
            _ => Error::Rpc(err),
        })?;

    let service = Service::new(client.handle(), channel);
    Ok((client, service))
}


#[cfg(test)]
mod test {
    use super::*;

    fn info(class: Option<u32>, services: &[Uuid]) -> rfcomm::DeviceInfo {
        let mut info = rfcomm::DeviceInfo::default();
        info.class = class;
        info.services = services.to_vec();
        info
    }

    #[test]
    fn test_compatible() {
        let other = uuid::uuid!("0000110b-0000-1000-8000-00805f9b34fb");

        assert!(is_compatible(&info(Some(0x244404), &[other, UUID])));
        assert!(is_compatible(&info(Some(0x240404), &[UUID])));
        assert!(!is_compatible(&info(Some(0x240404), &[other])));
        assert!(!is_compatible(&info(Some(0x200404), &[UUID])));
        assert!(!is_compatible(&info(None, &[UUID])));
    }
}
