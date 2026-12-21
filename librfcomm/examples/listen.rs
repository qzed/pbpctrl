//! Connect to a service and print everything it sends.
//!
//! Usage:
//!   cargo run -p rfcomm --example listen -- <address> <uuid or channel>

use anyhow::{Context, Result};

use rfcomm::{Address, Session, Target, Uuid};

use tokio::io::AsyncReadExt;


fn main() -> Result<()> {
    tracing_subscriber::fmt::init();

    let mut args = std::env::args().skip(1);
    let address: Address = args.next().context("need device address as argument")?.parse()?;
    let target = args.next().context("need service UUID or channel as argument")?;

    let target = match target.parse() {
        Ok(channel) => Target::Channel(channel),
        Err(_) => Target::Service(Uuid::parse_str(&target)?),
    };

    rfcomm::run(move || app(address, target))
}

async fn app(address: Address, target: Target) -> Result<()> {
    let session = Session::new().await?;
    let mut stream = session.device(address)?.connect(target).await?;

    println!("Connected.");

    let mut buf = [0; 1024];
    loop {
        let len = stream.read(&mut buf).await?;
        if len == 0 {
            break;
        }

        println!("{:02x?}", &buf[..len]);
    }

    println!("Connection closed.");
    Ok(())
}
