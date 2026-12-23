//! Show or change the custom EQ of the first connected supported device.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_eq -- [--preview] [<gain>...]

use std::time::Duration;

use anyhow::{Context, Result};

use headphones::{Device, Registry};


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
    let info = description.features.equalizer.as_ref().context("no custom EQ")?;

    let bands: Vec<_> = info.bands.iter().map(|b| b.label.as_str()).collect();
    println!("bands: {}", bands.join(", "));
    println!("gains: {} to {} dB, step: {:?}, preview: {}", info.min, info.max, info.step, info.preview);

    if !gains.is_empty() {
        if preview {
            device.preview_equalizer(gains).await?;
            println!("previewed: {gains:?}");
            return Ok(());
        }

        device.set_equalizer(gains).await?;
    }

    for (band, gain) in info.bands.iter().zip(device.equalizer().await?) {
        println!("  {:<14} {gain:+.1} dB", band.label);
    }

    if let Some((id, value)) = &info.selected_by {
        let property = description.property(id).context("unknown property")?;
        println!("selected by: {id} = {}", property.format(value));
    }

    Ok(())
}
