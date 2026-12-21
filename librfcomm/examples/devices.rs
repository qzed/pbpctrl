//! List all paired devices and their services.
//!
//! Usage:
//!   cargo run -p rfcomm --example devices

use rfcomm::Session;


fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    rfcomm::run(app)
}

async fn app() -> anyhow::Result<()> {
    let session = Session::new().await?;

    for device in session.paired_devices().await? {
        let info = device.info().await?;

        println!("{}", device.address());
        println!("  name:      {}", info.name.as_deref().unwrap_or("unknown"));
        println!("  class:     {}", info.class.map_or("unknown".into(), |class| format!("{class:#08x}")));
        println!("  connected: {}", info.connected);
        println!("  services:");

        for uuid in info.services {
            println!("    {uuid}");
        }
    }

    Ok(())
}
