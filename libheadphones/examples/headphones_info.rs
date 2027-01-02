//! Show the battery levels and details of the first connected supported
//! device.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_info

use std::time::Duration;

use anyhow::{Context, Result};

use headphones::{known, Device, Registry};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let session = rfcomm::Session::new().await?;
    let found = Registry::with_builtin().discover(&session).await?;
    let found = found.into_iter()
        .find(|f| f.info.connected)
        .context("no connected supported device")?;

    let (device, mut driver) = tokio::time::timeout(Duration::from_secs(30), found.connect()).await??;

    tokio::select! {
        res = &mut driver => {
            res?;
            anyhow::bail!("connection closed unexpectedly");
        },
        res = show(&device) => res,
    }
}

async fn show(device: &Device) -> Result<()> {
    println!("battery:");
    for level in device.battery().await?.levels {
        let percent = level.percent.map(|p| format!("{p}%")).unwrap_or_else(|| "unknown".into());
        let charging = level.charging.map(|c| format!(", {c}")).unwrap_or_default();
        let remaining = level.remaining
            .map(|t| format!(", {}h {:02}min left", t.as_secs() / 3600, t.as_secs() / 60 % 60))
            .unwrap_or_default();

        println!("  {:<10} {percent}{charging}{remaining}", level.part.label());
    }

    let description = device.describe().await?;

    if let Some(name) = description.property(&known::property::NAME) {
        println!();
        println!("name: {}", name.format(&device.get(&name.id).await?));
    }

    if description.details.is_empty() {
        return Ok(());
    }

    // Fields in the order of the description, with their labels.
    let details = device.details().await?;
    println!();

    for field in &description.details {
        if let Some(value) = details.get(&field.id) {
            println!("{:<28} {}", format!("{}:", field.info.title()), field.kind.format(value));
        }
    }

    Ok(())
}
