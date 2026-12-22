use std::str::FromStr;

use anyhow::{Context, Result};

use airoha::race;
use beyerdynamic::{Link, Transport};
use gaia::Client;
use rfcomm::{Address, Session, Stream};


/// Connect to the device with the given address, using the transport it
/// advertises. Returns the GAIA client and a handle for RACE frames on the
/// same channel (only used by Airoha-based devices).
pub async fn connect(address: &str) -> Result<(Client<Link<Stream>>, race::Handle)> {
    let address = Address::from_str(address)?;

    let session = Session::new().await?;
    let dev = session.device(address)?;
    let info = dev.info().await?;

    println!("Found device:");
    println!("  name:      {}", info.name.as_deref().unwrap_or("unknown"));
    println!("  address:   {}", dev.address());
    println!("  connected: {}", info.connected);

    let transport = Transport::detect(&info.services)
        .context("device does not advertise a supported service")?;

    println!("  transport: {transport:?}");
    println!();

    let stream = dev.connect(transport.uuid()).await?;
    let (link, race) = Link::new(stream, transport.codec());

    Ok((Client::new(link), race))
}
