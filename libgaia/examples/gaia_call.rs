//! Send a single GAIA command and print the response.
//!
//! Usage:
//!   cargo run -p gaia --example gaia_call -- <address> <uuid|channel> <version> <vendor> <feature> <command> [payload]
//!
//! Numbers can be decimal or hexadecimal with `0x` prefix. The payload is a
//! hex string, e.g. `0102ff`.
//!
//! Example: Query the Qualcomm API version on a device with standard GAIA service
//!   cargo run -p gaia --example gaia_call -- <address> 00001107-d102-11e1-9b23-00025b00a5a5 3 0x001d 0 0

mod common;

use anyhow::{Result, bail};
use bytes::Bytes;

use gaia::{Client, Codec};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 6 || args.len() > 7 {
        bail!("usage: gaia_call <address> <uuid|channel> <version> <vendor> <feature> <command> [payload]");
    }

    let target = common::parse_target(&args[1])?;
    let version = common::parse_number(&args[2])?;
    let (vendor, command) = common::parse_command(&args[3], &args[4], &args[5])?;
    let payload = match args.get(6) {
        Some(payload) => common::parse_hex(payload)?,
        None => Bytes::new(),
    };

    if version > 0xff {
        bail!("version must be an 8-bit value");
    }

    let stream = common::connect(&args[0], target).await?;

    let mut client = Client::new(Codec::new(version as u8).wrap(stream));
    let handle = client.handle();

    let call = async {
        println!("Sending command: vendor={vendor} command={command} payload={}", common::hex(&payload));
        handle.call(vendor, command, payload).await
    };

    let result = tokio::select! {
        res = client.run() => {
            res?;
            bail!("client terminated unexpectedly");
        },
        res = call => res,
    };

    client.terminate().await?;

    match result {
        Ok(payload) => println!("Response: {}", common::hex(&payload)),
        Err(e) => println!("Error: {e}"),
    }

    Ok(())
}
