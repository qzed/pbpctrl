//! Show the description and settings of the first connected supported
//! device, or change a setting.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_settings -- [<setting> <value> [--force]]

use std::time::Duration;

use anyhow::{Context, Result};

use headphones::{Choice, Device, Prominence, PropertyId, Registry, ValueKind};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let force = args.iter().any(|a| a == "--force");
    let args: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--force").collect();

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
        res = command(&device, &args, force) => res,
    }
}

async fn command(device: &Device, args: &[&str], force: bool) -> Result<()> {
    let start = std::time::Instant::now();
    let description = device.describe().await?;

    match args {
        [] => {
            println!("vendor:      {}", description.vendor);
            println!("model:       {}", description.model);
            println!("form factor: {:?}", description.form_factor);
            println!("described in {:.2?}", start.elapsed());
            println!();

            let ids: Vec<_> = description.properties.iter().map(|p| p.id.clone()).collect();
            let values = device.get_many(&ids).await?;
            println!("read in {:.2?}", start.elapsed());
            println!();

            for (setting, value) in description.properties.iter().zip(values) {
                let value = match value {
                    Ok(value) => setting.format(&value),
                    Err(err) => format!("error: {err}"),
                };

                let choices = |choices: &[Choice]| choices.iter()
                    .map(|c| format!("{} ({})", c.name, c.number))
                    .collect::<Vec<_>>()
                    .join(", ");

                let bound = |b: Option<String>| b.unwrap_or_default();

                let offered = match &setting.kind {
                    ValueKind::Switch => "on, off".to_string(),
                    ValueKind::Bool => "yes, no".to_string(),
                    ValueKind::Int { min, max, .. } => {
                        format!("{}..{}", bound(min.map(|v| v.to_string())), bound(max.map(|v| v.to_string())))
                    },
                    ValueKind::Float { min, max, step, .. } => {
                        let step = step.map(|s| format!(" by {s}")).unwrap_or_default();
                        format!("{}..{}{step}", bound(min.map(|v| v.to_string())), bound(max.map(|v| v.to_string())))
                    },
                    ValueKind::Choice(c) => choices(c),
                    ValueKind::Flags { choices: c, min } => format!("at least {min} of: {}", choices(c)),
                    ValueKind::Gains { bands, min, max, step, .. } => {
                        let step = step.map(|s| format!(" by {s}")).unwrap_or_default();
                        format!("{} gains, {min}..{max}{step}", bands.len())
                    },
                    ValueKind::Text { min_bytes, max_bytes } => match max_bytes {
                        Some(max) => format!("text, {min_bytes}..{max} bytes"),
                        None => format!("text, at least {min_bytes} bytes"),
                    },
                    ValueKind::Record(fields) => {
                        let ids: Vec<_> = fields.iter().map(|f| f.id.as_str()).collect();
                        format!("record of {}", ids.join(", "))
                    },
                };

                let group = setting.info.group.as_deref().unwrap_or_default();

                let flags = [
                    (!setting.access.write, "read-only"),
                    (!setting.access.read, "not readable"),
                    (setting.access.notify, "notifies"),
                    (setting.info.prominence == Prominence::Main, "main"),
                    (setting.info.prominence == Prominence::Detail, "detail"),
                    (setting.info.prominence == Prominence::Internal, "internal"),
                    (setting.interruption.is_some(), "disconnects"),
                ];

                let flags = flags
                    .iter()
                    .filter(|(on, _)| *on)
                    .map(|(_, name)| *name)
                    .collect::<Vec<_>>()
                    .join(", ");

                println!("{:<32} {:<14} [{offered}] {group} {flags}", setting.id, value);
                println!("    {}: {}", setting.info.title(), setting.info.description.as_deref().unwrap_or("-"));
            }
        },
        [id, value] => {
            let id: &PropertyId = &id.parse()?;
            let setting = device.property(id).await?;
            let value = setting.parse(value)?;

            println!("before: {}", setting.format(&device.get(id).await?));

            if force {
                device.set_unchecked(id, value).await?;
            } else {
                device.set(id, value).await?;
            }

            println!("after:  {}", setting.format(&device.get(id).await?));
        },
        _ => anyhow::bail!("usage: [<setting> <value> [--force]]"),
    }

    Ok(())
}
