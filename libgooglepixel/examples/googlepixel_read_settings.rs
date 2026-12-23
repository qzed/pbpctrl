//! Read information and all supported settings of Google Pixel Buds.
//!
//! Usage:
//!   cargo run -p googlepixel --example googlepixel_read_settings -- [<bluetooth-device-address>]

use std::str::FromStr;
use std::time::Instant;

use anyhow::{Context, Result};

use googlepixel::Service;
use googlepixel::settings::Values;


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let session = rfcomm::Session::new().await?;

    let dev = match std::env::args().nth(1) {
        Some(address) => session.device(rfcomm::Address::from_str(&address)?)?,
        None => {
            let mut found = None;
            for dev in session.paired_devices().await? {
                let info = dev.info().await?;
                if googlepixel::is_compatible(&info) {
                    found = Some(dev);
                    break;
                }
            }
            found.context("no compatible device found")?
        },
    };

    let stream = dev.connect(googlepixel::UUID).await?;
    let (mut client, service) = googlepixel::connect(stream).await?;

    tokio::select! {
        res = client.run() => {
            res?;
            anyhow::bail!("client terminated unexpectedly");
        },
        res = read(&service) => res?,
    }

    client.terminate().await?;
    Ok(())
}

async fn read(service: &Service) -> Result<()> {
    let model = service.model().await?;
    println!("model: {model}");

    let battery = service.battery().await?;
    for (name, level) in [("left", battery.left), ("right", battery.right), ("case", battery.case)] {
        match level {
            Some(level) => println!("battery {name}: {}% ({})", level.percent, level.charging),
            None => println!("battery {name}: unknown"),
        }
    }
    println!();

    let start = Instant::now();
    let supported = service.supported_settings().await?;
    println!("supported settings ({} of {}, probed in {:.2?}):", supported.len(), googlepixel::settings::SettingId::ALL.len(), start.elapsed());

    for id in &supported {
        let offered = match id.values(model) {
            Values::Bool => "on, off".to_string(),
            Values::Range(range) => format!("{}..{}", range.start(), range.end()),
            Values::List(values) => values.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", "),
            Values::Flags { values, min } => {
                let values: Vec<_> = values.iter().map(|v| v.to_string()).collect();
                format!("at least {min} of: {}", values.join(", "))
            },
        };

        match service.get(*id).await {
            Ok(value) => println!("  {:<32} {:<12} [{offered}]", id.name(), value.to_string()),
            Err(e) => println!("  {:<32} error: {e}", id.name()),
        }
    }

    let unsupported: Vec<_> = googlepixel::settings::SettingId::ALL.iter()
        .filter(|id| !supported.contains(id))
        .map(|id| id.name())
        .collect();
    println!("unsupported: {}", if unsupported.is_empty() { "-".to_string() } else { unsupported.join(", ") });
    println!();

    println!("custom EQ:");
    for band in service.custom_eq().await? {
        println!("  {band}");
    }
    println!();

    println!("states:");
    for id in service.supported_states().await? {
        match service.state(*id).await {
            Ok(value) => println!("  {:<32} {value}", id.name()),
            Err(e) => println!("  {:<32} error: {e}", id.name()),
        }
    }

    Ok(())
}
