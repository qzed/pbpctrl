//! Print when devices are connected, disconnected, paired, or unpaired, starting with
//! the ones that are already connected.
//!
//! Usage:
//!   cargo run -p rfcomm --example events

use futures::StreamExt;

use rfcomm::{Event, Session};


fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    rfcomm::run(app)
}

async fn app() -> anyhow::Result<()> {
    loop {
        rfcomm::wait_powered_on().await?;
        println!("Bluetooth is turned on");

        watch().await?;
        println!("Bluetooth is turned off");
    }
}

/// Print events until Bluetooth is turned off.
async fn watch() -> anyhow::Result<()> {
    let session = Session::new().await?;
    let mut events = session.events().await?;

    while let Some(event) = events.next().await {
        let (address, state) = match event {
            Event::Connected(address) => (address, "connected"),
            Event::Disconnected(address) => (address, "disconnected"),
            Event::PairedChanged => {
                println!("paired devices: {}", session.paired_devices().await?.len());
                continue;
            }
            _ => continue,
        };

        let info = session.device(address)?.info().await.unwrap_or_default();
        let name = info.name.as_deref().unwrap_or("unknown");

        println!("{address} ({name}): {state}, connected according to the system: {}", info.connected);
    }

    Ok(())
}
