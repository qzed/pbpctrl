//! Read information and settings from a beyerdynamic device.
//!
//! Usage:
//!   cargo run -p beyerdynamic --example beyerdynamic_read_settings -- <bluetooth-device-address>

mod common;

use std::fmt::Display;

use anyhow::{Result, bail};

use beyerdynamic::settings::SettingId;
use beyerdynamic::controls::VoicePrompts;
use beyerdynamic::types::{Battery, Model, RemainingTime};
use beyerdynamic::{Error, Service};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let address = std::env::args().nth(1).expect("need device address as argument");

    let (mut client, race) = common::connect(&address).await?;
    let service = Service::new(client.handle()).with_race(race);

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

    let model = service.model().await?;

    if model == Model::Aventho300 {
        print("feature version", service.feature_version().await);
    }

    print("color", service.color().await.map(|c| format!("{} ({:?} connected)", c.index, c.connected)));
    print("play status", service.play_status().await);
    println!();

    println!("Battery:");
    match service.battery().await {
        Ok(Battery::Headset { level }) => println!("  level:  {level}%"),
        Ok(Battery::Earbuds { left, right, case }) => {
            println!("  left:   {}", percent(left));
            println!("  right:  {}", percent(right));
            println!("  case:   {}", percent(case));
        },
        Err(e) => println!("  error: {e}"),
    }

    match service.remaining_time().await {
        Ok(RemainingTime::Headset { time }) => println!("  remaining time: {}", hours(time)),
        Ok(RemainingTime::Earbuds { left, right }) => {
            let (left, right) = (left.map(hours), right.map(hours));
            let (left, right) = (left.as_deref().unwrap_or("-"), right.as_deref().unwrap_or("-"));
            println!("  remaining time: {left} (left), {right} (right)");
        },
        Err(e) => println!("  error: {e}"),
    }
    println!();

    // Only read supported settings, the AMIRON 300 does not respond to
    // others at all.
    println!("Settings:");
    for &id in SettingId::supported(model) {
        print(id.name(), service.get(id).await);
    }

    if SettingId::supported(model).contains(&SettingId::AdaptiveAnc) {
        print("adaptive-anc-level (current)", service.adaptive_anc_level().await);
    }
    println!();

    println!("Voice prompts:");
    match service.voice_prompts().await {
        Ok(prompts) => {
            for (ty, enabled) in prompts.prompts {
                let name = VoicePrompts::name(model, ty).unwrap_or("unknown");
                println!("  {name} ({ty}): {}", if enabled { "on" } else { "off" });
            }
        },
        Err(e) => println!("  error: {e}"),
    }

    if !matches!(model, Model::Unknown(_)) {
        println!();
        println!("Custom EQ:");
        match service.custom_eq().await {
            Ok(bands) => {
                for (i, band) in bands.iter().enumerate() {
                    println!("  {i}: {band}");
                }
            },
            Err(e) => println!("  error: {e}"),
        }
    }

    if model == Model::Amiron300 {
        println!();
        println!("Touch controls:");
        match service.touch_controls().await {
            Ok(controls) => {
                for (slot, action) in controls.slots {
                    println!("  {slot}: {action}");
                }
            },
            Err(e) => println!("  error: {e}"),
        }
    }

    Ok(())
}

fn percent(level: Option<u8>) -> String {
    level.map(|l| format!("{l}%")).unwrap_or_else(|| "-".into())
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
