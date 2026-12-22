//! Change a setting of the first compatible paired Google Pixel Buds.
//!
//! Usage:
//!   cargo run -p googlepixel --example googlepixel_set_setting -- <setting> <value>

use anyhow::{Context, Result};

use googlepixel::Service;
use googlepixel::settings::SettingId;


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let mut args = std::env::args().skip(1);
    let id: SettingId = args.next().context("missing setting")?.parse()
        .map_err(|_| anyhow::anyhow!("unknown setting"))?;
    let value = args.next().context("missing value")?;

    let session = rfcomm::Session::new().await?;

    let mut found = None;
    for dev in session.paired_devices().await? {
        let info = dev.info().await?;
        if googlepixel::is_compatible(&info) {
            found = Some(dev);
            break;
        }
    }
    let dev = found.context("no compatible device found")?;

    let stream = dev.connect(googlepixel::UUID).await?;
    let (mut client, service) = googlepixel::connect(stream).await?;

    tokio::select! {
        res = client.run() => {
            res?;
            anyhow::bail!("client terminated unexpectedly");
        },
        res = set(&service, id, &value) => res?,
    }

    client.terminate().await?;
    Ok(())
}

async fn set(service: &Service, id: SettingId, value: &str) -> Result<()> {
    let model = service.model().await?;

    // Parse the value by the names of the generic model.
    let value = id.kind(model).parse(value)
        .ok()
        .and_then(|value| id.from_value(&value).ok())
        .with_context(|| format!("invalid value for {id}"))?;

    if !id.values(model).contains(&value) {
        anyhow::bail!("{value} is not offered for {id}");
    }

    println!("before: {id} = {}", service.get(id).await?);
    service.set(value).await?;
    println!("after:  {id} = {}", service.get(id).await?);

    Ok(())
}
