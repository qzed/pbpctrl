//! Interactively send GAIA commands and print all received packets.
//!
//! Usage:
//!   cargo run -p gaia --example gaia_shell -- <address> <uuid|channel> <version>
//!
//! Reads commands from stdin, one per line, in the form
//!
//!   <vendor> <feature> <command> [payload]
//!
//! where numbers can be decimal or hexadecimal with `0x` prefix, and the
//! payload is a hex string (e.g. `0102ff` or `01 02 ff`). Empty lines and lines
//! starting with `#` are ignored. Commands are sent right away, without
//! waiting for the response to the previous one. All packets received from
//! the device are printed, including responses and notifications.

mod common;

use anyhow::{Result, bail};
use bytes::Bytes;
use futures::StreamExt;
use tokio::io::{AsyncBufReadExt, BufReader};

use gaia::{Client, ClientHandle, Codec};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        bail!("usage: gaia_shell <address> <uuid|channel> <version>");
    }

    let target = common::parse_target(&args[1])?;
    let version = common::parse_number(&args[2])?;

    if version > 0xff {
        bail!("version must be an 8-bit value");
    }

    let stream = common::connect(&args[0], target).await?;

    let mut client = Client::new(Codec::new(version as u8).wrap(stream));
    let handle = client.handle();
    let mut packets = handle.packets()?;

    println!("Enter commands as '<vendor> <feature> <command> [payload]'");

    let printer = async {
        while let Some(packet) = packets.next().await {
            println!("<- {packet}");
        }
    };

    tokio::select! {
        res = client.run() => res?,
        res = input(&handle) => res?,
        _ = printer => {},
        res = tokio::signal::ctrl_c() => res?,
    }

    client.terminate().await?;
    Ok(())
}

async fn input(handle: &ClientHandle) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut calls = tokio::task::JoinSet::new();

    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            println!("!! invalid command: expected '<vendor> <feature> <command> [payload]'");
            continue;
        }

        let parsed = common::parse_command(parts[0], parts[1], parts[2]).and_then(|(vendor, command)| {
            let payload = if parts.len() > 3 {
                common::parse_hex(&parts[3..].concat())?
            } else {
                Bytes::new()
            };
            Ok((vendor, command, payload))
        });

        let (vendor, command, payload) = match parsed {
            Ok(parsed) => parsed,
            Err(e) => {
                println!("!! {e:#}");
                continue;
            },
        };

        println!("-> Command vendor={vendor} command={command} payload={}", common::hex(&payload));

        let handle = handle.clone();
        calls.spawn(async move {
            if let Err(e) = handle.call(vendor, command, payload).await {
                println!("!! {e}");
            }
        });
    }

    // Wait for outstanding responses.
    calls.join_all().await;

    // Give the printer a chance to catch up before exiting.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    Ok(())
}
