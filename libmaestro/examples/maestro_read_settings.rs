//! Simple example for reading settings on the Pixel Buds Pro via the Maestro service.
//!
//! Usage:
//!   cargo run --example maestro_read_settings -- <bluetooth-device-address>

mod common;

use std::str::FromStr;

use anyhow::bail;
use bluer::{Address, Session};

use maestro::protocol::codec::Codec;
use maestro::protocol::utils;
use maestro::pwrpc::client::{Client, ClientHandle};
use maestro::pwrpc::Status;
use maestro::service::MaestroService;
use maestro::service::settings::{self, Setting, SettingId};
use maestro::service::state::StateId;


#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), anyhow::Error> {
    tracing_subscriber::fmt::init();

    // handle command line arguments
    let addr = std::env::args().nth(1).expect("need device address as argument");
    let addr = Address::from_str(&addr)?;

    // set up session
    let session = Session::new().await?;
    let adapter = session.default_adapter().await?;

    println!("Using adapter '{}'", adapter.name());

    // get device
    let dev = adapter.device(addr)?;
    let uuids = {
        let mut uuids = Vec::from_iter(dev.uuids().await?
            .unwrap_or_default()
            .into_iter());

        uuids.sort_unstable();
        uuids
    };

    println!("Found device:");
    println!("  alias:     {}", dev.alias().await?);
    println!("  address:   {}", dev.address());
    println!("  paired:    {}", dev.is_paired().await?);
    println!("  connected: {}", dev.is_connected().await?);
    println!("  UUIDs:");
    for uuid in uuids {
        println!("    {}", uuid);
    }
    println!();

    println!("Connecting to Maestro profile");
    let stream = common::connect_maestro_rfcomm(&session, &dev).await?;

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
    let settings_task = read_settings(handle, channel);

    tokio::select! {
        res = exec_task => {
            match res {
                Ok(_) => bail!("client terminated unexpectedly without error"),
                Err(e) => Err(e),
            }
        },
        res = settings_task => res,
    }
}

async fn read_settings(handle: ClientHandle, channel: u32) -> anyhow::Result<()> {
    let mut service = MaestroService::new(handle.clone(), channel);

    println!();
    println!("Read via types:");

    // read some typed settings via proxy structs
    print_setting(&mut service, "Auto-OTA enabled", settings::id::AutoOtaEnable).await?;
    print_setting(&mut service, "OHD enabled", settings::id::OhdEnable).await?;
    print_setting(&mut service, "OOBE finished", settings::id::OobeIsFinished).await?;
    print_setting(&mut service, "Gestures enabled", settings::id::GestureEnable).await?;
    print_setting(&mut service, "Diagnostics enabled", settings::id::DiagnosticsEnable).await?;
    print_setting(&mut service, "OOBE mode", settings::id::OobeMode).await?;
    print_setting(&mut service, "Gesture control", settings::id::GestureControl).await?;
    print_setting(&mut service, "Multi-point enabled", settings::id::MultipointEnable).await?;
    print_setting(&mut service, "ANCR gesture loop", settings::id::AncrGestureLoop).await?;
    print_setting(&mut service, "ANC status", settings::id::CurrentAncrState).await?;
    print_setting(&mut service, "OTTS mode", settings::id::OttsMode).await?;
    print_setting(&mut service, "Volume-EQ enabled", settings::id::VolumeEqEnable).await?;
    print_setting(&mut service, "Current user EQ", settings::id::CurrentUserEq).await?;
    print_setting(&mut service, "Volume balance/asymmetry", settings::id::VolumeAsymmetry).await?;
    print_setting(&mut service, "Mono output", settings::id::SumToMono).await?;
    print_setting(&mut service, "Volume level exposure notifications", settings::id::VolumeExposureNotifications).await?;
    print_setting(&mut service, "Speech detection", settings::id::SpeechDetection).await?;
    print_setting(&mut service, "Case sounds", settings::id::CaseSounds).await?;
    print_setting(&mut service, "Bud return sound", settings::id::BudReturnSound).await?;
    print_setting(&mut service, "Head gestures", settings::id::HeadGestures).await?;
    print_setting(&mut service, "Bedtime mode", settings::id::BedtimeMode).await?;
    print_setting(&mut service, "Live translate ANC", settings::id::LiveTranslateAnc).await?;
    print_setting(&mut service, "Tap to mute", settings::id::TapToMute).await?;

    // read transient state
    println!();
    println!("Transient state:");

    for id in [StateId::LiveTranslate, StateId::BedtimeMode, StateId::MicMute, StateId::PhoneBooth] {
        match service.read_state(id).await {
            Ok(value) => println!("  {value:?}"),
            Err(err) if err.code() == Status::Unknown => println!("  {id:?}: <not supported>"),
            Err(err) => return Err(err.into()),
        }
    }

    // read settings via variant
    println!();
    println!("Read via variants:");

    let value = service.read_setting(SettingId::GestureEnable).await?;
    println!("  Gesture enable: {:?}", value);

    Ok(())
}

/// Read and print a single setting.
///
/// Not all devices support all settings. Reading an unsupported setting fails
/// with status "unknown", so do not treat that as error.
async fn print_setting<T>(service: &mut MaestroService, name: &str, setting: T) -> anyhow::Result<()>
where
    T: Setting,
    T::Type: std::fmt::Display,
{
    let name = format!("{name}:");

    match service.read_setting(setting).await {
        Ok(value) => println!("  {name:<36} {value}"),
        Err(err) if err.code() == Status::Unknown => println!("  {name:<36} <not supported>"),
        Err(err) => return Err(err.into()),
    }

    Ok(())
}
