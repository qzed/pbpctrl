//! Print changes reported by the first compatible paired Google Pixel Buds.
//!
//! Usage:
//!   cargo run -p googlepixel --example googlepixel_listen

use anyhow::{Context, Result};
use futures::StreamExt;

use googlepixel::{Event, Service};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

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
        res = client.run() => res?,
        res = listen(&service) => res?,
        res = tokio::signal::ctrl_c() => res?,
    }

    client.terminate().await?;
    Ok(())
}

async fn listen(service: &Service) -> Result<()> {
    let mut events = service.events()?;

    while let Some(event) = events.next().await {
        match event? {
            Event::Setting(value) => println!("setting: {} = {value}", value.id()),
            Event::Battery(battery) => println!("battery: {battery:?}"),
            Event::State(value) => println!("state: {} = {value}", value.id()),
            Event::StateUnknown(id) => println!("state: {id} = unknown"),
            Event::CustomEq(gains) => println!("custom EQ: {gains:?}"),
            Event::Missed => println!("may have missed changes of settings"),
        }
    }

    println!("the buds stopped reporting changes");
    Ok(())
}
