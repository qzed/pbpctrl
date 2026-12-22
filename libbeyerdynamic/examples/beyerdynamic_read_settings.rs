//! Read information and settings from a beyerdynamic device.
//!
//! Usage:
//!   cargo run -p beyerdynamic --example beyerdynamic_read_settings -- <bluetooth-device-address>

mod common;

use std::fmt::Display;

use anyhow::{Result, bail};

use beyerdynamic::settings::SettingId;
use beyerdynamic::types::{Battery, RemainingTime};
use beyerdynamic::{Error, Service};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let address = std::env::args().nth(1).expect("need device address as argument");

    let mut client = common::connect(&address).await?;
    let service = Service::new(client.handle());

    tokio::select! {
        res = client.run() => {
            res?;
            bail!("client terminated unexpectedly");
        },
        res = read(&service) => res?,
    }

    client.terminate().await?;
    Ok(())
}

async fn read(service: &Service) -> Result<()> {
    println!("Device:");
    print("model", service.model().await);
    print("name", service.name().await);
    print("serial numbers", service.serial_numbers().await.map(|s| s.join(", ")));
    print("firmware", service.firmware_versions().await.map(|v| {
        v.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ")
    }));
    println!();

    println!("Battery:");
    match service.battery().await {
        Ok(Battery::Headset { level }) => println!("  level:  {level}%"),
        Ok(Battery::Earbuds { left, right, case }) => {
            println!("  left:   {left}%");
            println!("  right:  {right}%");
            println!("  case:   {case}%");
        },
        Err(e) => println!("  error: {e}"),
    }

    match service.remaining_time().await {
        Ok(RemainingTime::Headset { time }) => println!("  remaining time: {}", hours(time)),
        Ok(RemainingTime::Earbuds { left, right }) => {
            println!("  remaining time: {} (left), {} (right)", hours(left), hours(right));
        },
        Err(e) => println!("  error: {e}"),
    }
    println!();

    // Only read supported settings, the AMIRON 300 does not respond to
    // others at all.
    let model = service.model().await?;

    println!("Settings:");
    for &id in SettingId::supported(model) {
        print(id.name(), service.get(id).await);
    }

    if SettingId::supported(model).contains(&SettingId::AdaptiveAnc) {
        print("adaptive-anc-level (current)", service.adaptive_anc_level().await);
    }

    Ok(())
}

fn print<T: Display>(name: &str, value: Result<T, Error>) {
    match value {
        Ok(value) => println!("  {name}: {value}"),
        Err(e) => println!("  {name}: error: {e}"),
    }
}

fn hours(time: std::time::Duration) -> String {
    let minutes = time.as_secs() / 60;
    format!("{}:{:02} h", minutes / 60, minutes % 60)
}
