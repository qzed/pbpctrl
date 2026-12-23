use std::str::FromStr;

use anyhow::{Context, Result, bail};
use bytes::Bytes;

use gaia::{CommandId, VendorId};
use rfcomm::{Address, Session, Stream, Target, Uuid};


/// Parse a number, either decimal or hexadecimal with `0x` prefix.
pub fn parse_number(s: &str) -> Result<u32> {
    let value = match s.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => s.parse(),
    };

    value.with_context(|| format!("invalid number: '{s}'"))
}

/// Parse a hex string such as `0102ff` or `01 02 ff`.
pub fn parse_hex(s: &str) -> Result<Bytes> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();

    if !s.is_ascii() {
        bail!("invalid hex string: '{s}'");
    }

    if !s.len().is_multiple_of(2) {
        bail!("invalid hex string: odd number of digits");
    }

    let bytes = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("invalid hex string: '{s}'"))?;

    Ok(bytes.into())
}

/// Format bytes as hex string, e.g. `[01 02 ff]`.
pub fn hex(data: &[u8]) -> String {
    let bytes: Vec<String> = data.iter().map(|b| format!("{b:02x}")).collect();
    format!("[{}]", bytes.join(" "))
}

/// Parse vendor, feature, and command ID.
pub fn parse_command(vendor: &str, feature: &str, id: &str) -> Result<(VendorId, CommandId)> {
    let vendor = parse_number(vendor)?;
    let feature = parse_number(feature)?;
    let id = parse_number(id)?;

    if vendor > 0xffff {
        bail!("vendor ID must be a 16-bit value");
    }
    if feature > 0x7f {
        bail!("feature ID must be a 7-bit value");
    }
    if id > 0x7f {
        bail!("command ID must be a 7-bit value");
    }

    Ok((VendorId(vendor as u16), CommandId::new(feature as u8, id as u8)))
}

/// Parse the RFCOMM target: Either a service UUID or a channel number.
pub fn parse_target(s: &str) -> Result<Target> {
    if let Ok(channel) = s.parse::<u8>() {
        return Ok(Target::Channel(channel));
    }

    let uuid = Uuid::from_str(s).with_context(|| format!("invalid UUID or channel: '{s}'"))?;
    Ok(Target::Service(uuid))
}

/// Print device information and open an RFCOMM connection.
pub async fn connect(address: &str, target: Target) -> Result<Stream> {
    let address = Address::from_str(address)?;

    let session = Session::new().await?;
    let dev = session.device(address)?;
    let info = dev.info().await?;

    println!("Found device:");
    println!("  name:      {}", info.name.as_deref().unwrap_or("unknown"));
    println!("  address:   {}", dev.address());
    println!("  connected: {}", info.connected);
    println!("  UUIDs:");
    for uuid in info.services {
        println!("    {uuid}");
    }
    println!();

    println!("Connecting to {target:?}");
    let stream = dev.connect(target).await?;
    println!("Connected");
    println!();

    Ok(stream)
}
