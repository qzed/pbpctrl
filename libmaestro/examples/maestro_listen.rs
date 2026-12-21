//! Simple example for listening to Maestro messages sent via the RFCOMM channel.
//!
//! Usage:
//!   cargo run --example maestro_listen -- <bluetooth-device-address>

mod common;

use std::str::FromStr;

use rfcomm::{Address, Session};
use futures::StreamExt;

use maestro::protocol::codec::Codec;
use maestro::protocol::utils;
use maestro::pwrpc::client::{Client, ClientHandle};
use maestro::service::{MaestroService, DosimeterService};


fn main() -> Result<(), anyhow::Error> {
    rfcomm::run(run)
}

async fn run() -> Result<(), anyhow::Error> {
    tracing_subscriber::fmt::init();

    // handle command line arguments
    let addr = std::env::args().nth(1).expect("need device address as argument");
    let addr = Address::from_str(&addr)?;

    // set up session
    let session = Session::new().await?;

    // get device
    let dev = session.device(addr)?;
    let info = dev.info().await?;

    println!("Found device:");
    println!("  name:      {}", info.name.as_deref().unwrap_or("unknown"));
    println!("  address:   {}", dev.address());
    println!("  connected: {}", info.connected);
    println!("  UUIDs:");
    for uuid in info.services {
        println!("    {}", uuid);
    }
    println!();

    // try to reconnect if connection is reset
    loop {
        println!("Connecting to Maestro profile");
        let stream = dev.connect(maestro::UUID).await?;

        println!("Profile connected");

        // set up stream for RPC communication
        let codec = Codec::new();
        let stream = codec.wrap(stream);

        // set up RPC client
        let mut client = Client::new(stream);
        let handle = client.handle();

        // retreive the channel numer
        let channel = utils::resolve_channel(&mut client).await?;

        let exec_task = common::run_client(client);
        let listen_task = run_listener(handle, channel);

        tokio::select! {
            res = exec_task => {
                match res {
                    Ok(_) => {
                        tracing::trace!("client terminated successfully");
                        return Ok(());
                    },
                    Err(e) => {
                        tracing::error!("client task terminated with error");

                        if is_connection_lost(&e) {
                            // The Pixel Buds Pro can hand off processing between each
                            // other. On a switch, the connection is reset (Linux) or
                            // closed (macOS). Wait a bit and then try to reconnect.
                            println!();
                            println!("Connection closed. Attempting to reconnect...");
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                            continue;
                        }

                        return Err(e);
                    },
                }
            },
            res = listen_task => {
                match res {
                    Ok(_) => {
                        tracing::error!("server terminated stream");
                        return Ok(());
                    }
                    Err(e) => {
                        tracing::error!("main task terminated with error");
                        return Err(e);
                    }
                }
            },
        }
    }
}

fn is_connection_lost(err: &anyhow::Error) -> bool {
    let is_reset = err.chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|cause| cause.kind() == std::io::ErrorKind::ConnectionReset);

    let is_closed = err.downcast_ref::<maestro::pwrpc::Error>()
        .is_some_and(|err| err.code() == maestro::pwrpc::Status::Aborted);

    is_reset || is_closed
}

async fn run_listener(handle: ClientHandle, channel: u32) -> anyhow::Result<()> {
    println!("Sending GetSoftwareInfo request");
    println!();

    let mut service = MaestroService::new(handle.clone(), channel);
    let mut dosimeter = DosimeterService::new(handle, channel);

    let info = service.get_software_info().await?;
    println!("{:#?}", info);

    let info = dosimeter.fetch_daily_summaries().await?;
    println!("{:#?}", info);

    println!();
    println!("Listening to settings changes...");
    println!();

    let task_rtinfo = run_listener_rtinfo(service.clone());
    let task_settings = run_listener_settings(service.clone());
    let task_dosimeter = run_listener_dosimeter(dosimeter.clone());

    tokio::select! {
        res = task_rtinfo => res,
        res = task_settings => res,
        res = task_dosimeter => res,
    }
}

async fn run_listener_rtinfo(mut service: MaestroService) -> anyhow::Result<()> {
    let mut call = service.subscribe_to_runtime_info()?;
    while let Some(msg) = call.stream().next().await {
        println!("{:#?}", msg?);
    }

    Ok(())
}

async fn run_listener_settings(mut service: MaestroService) -> anyhow::Result<()> {
    let mut call = service.subscribe_to_settings_changes()?;
    while let Some(msg) = call.stream().next().await {
        println!("{:#?}", msg?);
    }

    Ok(())
}

async fn run_listener_dosimeter(mut service: DosimeterService) -> anyhow::Result<()> {
    let mut call = service.subscribe_to_live_db()?;
    while let Some(msg) = call.stream().next().await {
        match msg?.volume_db() {
            Some(db) => println!("volume: {db:.0} dB"),
            None => println!("volume: silent"),
        }
    }

    Ok(())
}
