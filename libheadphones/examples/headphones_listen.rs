//! Print the values of the first connected supported device, and then their
//! changes, using a store that keeps them up to date.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_listen

use std::time::Duration;

use anyhow::{Context, Result};
use futures::StreamExt;

use headphones::{Battery, Change, Registry, Store};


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

    let store = tokio::select! {
        res = &mut driver => { res?; anyhow::bail!("connection closed") },
        res = Store::for_device(&device) => res?,
    };

    // Each part of a user interface would rather watch its own values via
    // `Store::watch`.
    let mut changes = store.changes();
    let print = async {
        while let Some(change) = changes.next().await {
            match change {
                Change::Property { id, value } => {
                    let property = store.description().property(&id).context("unknown property")?;
                    let value = value.map(|v| property.format(&v)).unwrap_or("unavailable".into());
                    println!("{}: {value}", property.info.title());
                },
                Change::Battery(battery) => println!("battery: {}", battery_line(&battery)),
                Change::Missed => println!("missed changes"),
            }
        }
        anyhow::Ok(())
    };

    tokio::select! {
        res = &mut driver => res.map_err(Into::into),
        err = store.sync(&device) => Err(err.into()),
        res = print => res,
        res = tokio::signal::ctrl_c() => res.map_err(Into::into),
    }
}

fn battery_line(battery: &Battery) -> String {
    let levels: Vec<_> = battery.levels.iter()
        .map(|l| format!("{}: {}", l.part, l.percent.map(|p| format!("{p}%")).unwrap_or("unknown".into())))
        .collect();

    levels.join(", ")
}
