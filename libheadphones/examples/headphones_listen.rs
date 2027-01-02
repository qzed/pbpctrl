//! Print the values of the first connected supported device, and then their
//! changes, using a store that keeps them up to date.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_listen

use std::time::Duration;

use anyhow::{Context, Result};

use headphones::{Battery, Registry, Store};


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
        res = device.describe() => Store::new(res?),
    };

    let mut watch = store.watch();
    let print = async {
        let mut last = watch.borrow_and_update().clone();

        while watch.changed().await.is_ok() {
            let snapshot = watch.borrow_and_update().clone();

            for ((property, state), (_, old)) in snapshot.properties().zip(last.properties()) {
                if state.value != old.value {
                    let value = state.value.as_ref().map(|v| property.format(v)).unwrap_or("unavailable".into());
                    println!("{}: {value}", property.info.title());
                }
                if state.blocked != old.blocked {
                    println!("{}: blocked: {}", property.info.title(), state.blocked.as_deref().unwrap_or("no"));
                }
            }

            if let Some(battery) = snapshot.battery() && last.battery() != Some(battery) {
                println!("battery: {}", battery_line(battery));
            }

            last = snapshot;
        }
    };

    tokio::select! {
        res = &mut driver => res.map_err(Into::into),
        err = store.sync(&device) => Err(err.into()),
        () = print => Ok(()),
        res = tokio::signal::ctrl_c() => res.map_err(Into::into),
    }
}

fn battery_line(battery: &Battery) -> String {
    let levels: Vec<_> = battery.levels.iter()
        .map(|l| format!("{}: {}", l.part, l.percent.map(|p| format!("{p}%")).unwrap_or("unknown".into())))
        .collect();

    levels.join(", ")
}
