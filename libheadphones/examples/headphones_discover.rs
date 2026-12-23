//! List supported paired devices, and optionally connect to the ones that are
//! currently connected.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_discover -- [--connect]

use std::time::Duration;

use anyhow::Result;

use headphones::Registry;


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let connect = std::env::args().any(|arg| arg == "--connect");

    let registry = Registry::with_builtin();
    println!("backends: {registry:?}");

    let session = rfcomm::Session::new().await?;
    let found = registry.discover(&session).await?;

    for dev in &found {
        println!(
            "{}  {:<14} {:<10} {}",
            dev.address(),
            dev.backend.id(),
            if dev.info.connected { "connected" } else { "-" },
            dev.name().unwrap_or("unknown"),
        );
    }

    if !connect {
        return Ok(());
    }

    for dev in found.iter().filter(|dev| dev.info.connected) {
        println!();
        println!("connecting to {} ({})", dev.name().unwrap_or("unknown"), dev.address());

        let (device, mut driver) = tokio::time::timeout(Duration::from_secs(30), dev.connect()).await??;

        let model = async {
            if let Some(service) = device.vendor().downcast_ref::<googlepixel::Service>() {
                return Ok::<_, anyhow::Error>(service.model().await?.to_string());
            }

            if let Some(service) = device.vendor().downcast_ref::<beyerdynamic::Service>() {
                return Ok(service.model().await?.to_string());
            }

            anyhow::bail!("unknown backend")
        };

        tokio::select! {
            res = &mut driver => {
                res?;
                anyhow::bail!("connection closed unexpectedly");
            },
            model = model => println!("  backend: {}, model: {}", device.backend(), model?),
        }
    }

    Ok(())
}
