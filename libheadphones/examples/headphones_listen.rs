//! Print changes reported by the first connected supported device.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_listen

use std::time::Duration;

use anyhow::{Context, Result};
use futures::StreamExt;

use headphones::{Change, Device, Registry};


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
        res = &mut driver => res.map_err(Into::into),
        res = listen(&device) => res,
        res = tokio::signal::ctrl_c() => res.map_err(Into::into),
    }
}

async fn listen(device: &Device) -> Result<()> {
    let description = device.describe().await?;
    let mut changes = device.changes().await?;

    println!("listening");

    while let Some(change) = changes.next().await {
        match change {
            Change::Property { id, value: Some(value) } => {
                let value = description.property(&id).map(|p| p.format(&value)).unwrap_or_default();
                println!("{id} = {value}");
            },
            Change::Property { id, value: None } => println!("{id} = unavailable"),
            Change::Battery(battery) => {
                let levels: Vec<_> = battery.levels.iter()
                    .map(|l| format!("{}: {}", l.part, l.percent.map(|p| format!("{p}%")).unwrap_or("unknown".into())))
                    .collect();
                println!("battery: {}", levels.join(", "));
            },
            Change::Other { label, value } => println!("{label}: {value}"),
        }
    }

    println!("the device stopped reporting changes");
    Ok(())
}
