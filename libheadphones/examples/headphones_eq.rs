//! Show or change the custom EQ of the first connected supported device.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_eq -- [--preview] [<gain>...]

use std::time::Duration;

use anyhow::{Context, Result};

use headphones::{known, Device, Registry, Value, ValueKind};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let preview = args.iter().any(|a| a == "--preview");
    let gains = args.iter()
        .filter(|a| *a != "--preview")
        .map(|a| a.parse::<f32>())
        .collect::<Result<Vec<_>, _>>()?;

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
        res = command(&device, &gains, preview) => res,
    }
}

async fn command(device: &Device, gains: &[f32], preview: bool) -> Result<()> {
    let description = device.describe().await?;
    let property = description.property(&known::property::CUSTOM_EQ).context("no custom EQ")?;

    let ValueKind::Gains { bands, min, max, step, .. } = &property.kind else {
        anyhow::bail!("unexpected type of the custom EQ");
    };

    let labels: Vec<_> = bands.iter().map(|b| b.label.as_str()).collect();
    println!("bands: {}", labels.join(", "));
    println!("gains: {min} to {max} dB, step: {step:?}, preview: {}", property.access.preview);

    if !gains.is_empty() {
        if preview {
            device.preview(&property.id, Value::Gains(gains.to_vec())).await?;
            println!("previewed: {gains:?}");
            return Ok(());
        }

        device.set(&property.id, Value::Gains(gains.to_vec())).await?;
    }

    let Value::Gains(gains) = device.get(&property.id).await? else {
        anyhow::bail!("unexpected value of the custom EQ");
    };

    for (band, gain) in bands.iter().zip(gains) {
        println!("  {:<14} {gain:+.1} dB", band.label);
    }

    if let Some(preset) = description.property(&known::property::EQ_PRESET) {
        println!("preset: {}", preset.format(&device.get(&preset.id).await?));
    }

    Ok(())
}
