//! Print events sent by a beyerdynamic device, e.g. battery updates or ANC mode
//! changes via touch controls.
//!
//! Usage:
//!   cargo run -p beyerdynamic --example beyerdynamic_listen -- <bluetooth-device-address>

mod common;

use anyhow::{Result, bail};
use futures::StreamExt;

use beyerdynamic::{Event, Service};
use beyerdynamic::types::{Battery, RemainingTime};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let address = std::env::args().nth(1).expect("need device address as argument");

    let mut client = common::connect(&address).await?;
    let service = Service::new(client.handle());
    let mut events = service.events()?;

    // Required for the AVENTHO 300.
    service.register_notifications().await?;

    println!("Listening for events, press Ctrl-C to stop");

    let print = async {
        while let Some(event) = events.next().await {
            print_event(&event);
        }
    };

    tokio::select! {
        res = client.run() => {
            res?;
            bail!("client terminated unexpectedly");
        },
        _ = print => {},
        res = tokio::signal::ctrl_c() => res?,
    }

    client.terminate().await?;
    Ok(())
}

fn print_event(event: &Event) {
    match event {
        Event::Battery(Battery::Headset { level }) => println!("battery: {level}%"),
        Event::Battery(Battery::Earbuds { left, right, case }) => {
            println!("battery: {left}% (left), {right}% (right), {case}% (case)");
        },
        Event::RemainingTime(RemainingTime::Headset { time }) => {
            println!("remaining time: {}", hours(*time));
        },
        Event::RemainingTime(RemainingTime::Earbuds { left, right }) => {
            println!("remaining time: {} (left), {} (right)", hours(*left), hours(*right));
        },
        Event::AdaptiveAncLevel(level) => println!("adaptive-anc-level: {level}"),
        Event::Setting(value) => println!("{}: {value}", value.id()),
        Event::Unknown { command, payload } => {
            println!("unknown: command 0x{command:02x}, payload {payload:02x?}");
        },
    }
}

fn hours(time: std::time::Duration) -> String {
    let minutes = time.as_secs() / 60;
    format!("{}:{:02} h", minutes / 60, minutes % 60)
}
