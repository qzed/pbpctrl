mod bt;
mod cli;

#[cfg_attr(not(feature = "sound"), path = "sound_stub.rs")]
mod sound;

use std::time::Duration;

use anyhow::Result;
use clap::{Parser, CommandFactory};
use futures::{Future, StreamExt};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use maestro::protocol::{utils, addr};
use maestro::protocol::addr::Peer;
use maestro::protocol::types::{DosimeterSummary, EartipFitTestResult, HeadGestureResult, HeadGestureType};
use maestro::pwrpc::client::{Client, ClientHandle};
use maestro::protocol::codec::Codec;
use maestro::service::{DosimeterService, EartipFitTestService, HeadGestureService, MaestroService};
use maestro::service::settings::{self, Setting, SettingValue};
use maestro::service::state::{self, State, StateValue};

use cli::*;
use sound::TestSound;


#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    // Print log messages to stderr, so that the output can be used with pipes.
    let filter = std::env::var("RUST_LOG").ok()
        .and_then(|filter| filter.parse().ok())
        .unwrap_or_else(|| Targets::new().with_default(LevelFilter::INFO));

    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(filter)
        .init();

    let args = Args::parse();

    // set up session
    let session = bluer::Session::new().await?;
    let adapter = session.default_adapter().await?;

    // set up device
    let dev = if let Some(address) = args.device {
        tracing::debug!("using provided address: {}", address);
        adapter.device(address)?
    } else {
        tracing::debug!("no device specified, searching for compatible one");
        bt::find_maestro_device(&adapter).await?
    };

    // set up profile
    let stream = bt::connect_maestro_rfcomm(&session, &dev).await?;

    // set up codec
    let codec = Codec::new();
    let stream = codec.wrap(stream);

    // set up RPC client
    let mut client = Client::new(stream);
    let handle = client.handle();

    // resolve channel
    let channel = utils::resolve_channel(&mut client).await?;

    match args.command {
        Command::Show { command } => match command {
            ShowCommand::Software => run(client, cmd_show_software(handle, channel)).await,
            ShowCommand::Hardware => run(client, cmd_show_hardware(handle, channel)).await,
            ShowCommand::Runtime => run(client, cmd_show_runtime(handle, channel)).await,
            ShowCommand::Battery => run(client, cmd_show_battery(handle, channel)).await,
            ShowCommand::Hearing => run(client, cmd_show_hearing(handle, channel)).await,
        },
        Command::Test { command } => match command {
            TestCommand::EartipSeal { no_sound } => {
                let task = cmd_test_eartip_seal(handle, channel, !no_sound);
                let result = run_to_completion(client, task).await;

                // The buds may still be in test mode if anything went wrong,
                // e.g., if the connection has been lost.
                if result.is_err() {
                    reset_test_mode(&session, &dev).await;
                }

                result
            },
        },
        Command::Monitor { command } => match command {
            MonitorCommand::HeadGestures => {
                run_to_completion(client, cmd_monitor_head_gestures(handle, channel)).await
            },
        },
        Command::Get { setting } => match setting {
            GetSetting::AutoOta => {
                run(client, cmd_get_setting(handle, channel, settings::id::AutoOtaEnable)).await
            },
            GetSetting::Ohd => {
                run(client, cmd_get_setting(handle, channel, settings::id::OhdEnable)).await
            },
            GetSetting::OobeIsFinished => {
                run(client, cmd_get_setting(handle, channel, settings::id::OobeIsFinished)).await
            },
            GetSetting::Gestures => {
                run(client, cmd_get_setting(handle, channel, settings::id::GestureEnable)).await
            },
            GetSetting::Diagnostics => {
                run(client, cmd_get_setting(handle, channel, settings::id::DiagnosticsEnable)).await
            }
            GetSetting::OobeMode => {
                run(client, cmd_get_setting(handle, channel, settings::id::OobeMode)).await
            },
            GetSetting::GestureControl => {
                run(client, cmd_get_setting(handle, channel, settings::id::GestureControl)).await
            },
            GetSetting::Multipoint => {
                run(client, cmd_get_setting(handle, channel, settings::id::MultipointEnable)).await
            },
            GetSetting::AncGestureLoop => {
                run(client, cmd_get_setting(handle, channel, settings::id::AncrGestureLoop)).await
            }
            GetSetting::Anc => {
                run(client, cmd_get_setting(handle, channel, settings::id::CurrentAncrState)).await
            },
            GetSetting::VolumeEq => {
                run(client, cmd_get_setting(handle, channel, settings::id::VolumeEqEnable)).await
            },
            GetSetting::Eq => {
                run(client, cmd_get_setting(handle, channel, settings::id::CurrentUserEq)).await
            },
            GetSetting::Balance => {
                run(client, cmd_get_setting(handle, channel, settings::id::VolumeAsymmetry)).await
            },
            GetSetting::Mono => {
                run(client, cmd_get_setting(handle, channel, settings::id::SumToMono)).await
            },
            GetSetting::VolumeExposureNotifications => {
                run(client, cmd_get_setting(handle, channel, settings::id::VolumeExposureNotifications)).await
            },
            GetSetting::SpeechDetection => {
                run(client, cmd_get_setting(handle, channel, settings::id::SpeechDetection)).await
            },
            GetSetting::CaseSounds => {
                run(client, cmd_get_setting(handle, channel, settings::id::CaseSounds)).await
            },
            GetSetting::BudReturnSound => {
                run(client, cmd_get_setting(handle, channel, settings::id::BudReturnSound)).await
            },
            GetSetting::HeadGestures => {
                run(client, cmd_get_setting(handle, channel, settings::id::HeadGestures)).await
            },
            GetSetting::BedtimeMode => {
                run(client, cmd_get_setting(handle, channel, settings::id::BedtimeMode)).await
            },
            GetSetting::BedtimeModeActive => {
                run(client, cmd_get_state(handle, channel, state::id::BedtimeMode)).await
            },
            GetSetting::LiveTranslateAnc => {
                run(client, cmd_get_setting(handle, channel, settings::id::LiveTranslateAnc)).await
            },
            GetSetting::TapToMute => {
                run(client, cmd_get_setting(handle, channel, settings::id::TapToMute)).await
            },
        },
        Command::Set { setting } => match setting {
            SetSetting::AutoOta { value } => {
                let value = SettingValue::AutoOtaEnable(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::Ohd { value } => {
                let value = SettingValue::OhdEnable(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::OobeIsFinished { value } => {
                let value = SettingValue::OobeIsFinished(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::Gestures { value } => {
                let value = SettingValue::GestureEnable(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::Diagnostics { value } => {
                let value = SettingValue::DiagnosticsEnable(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::OobeMode { value } => {
                let value = SettingValue::OobeMode(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::GestureControl { left, right } => {
                let value = settings::GestureControl { left: left.into(), right: right.into() };
                let value = SettingValue::GestureControl(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::Multipoint { value } => {
                let value = SettingValue::MultipointEnable(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::AncGestureLoop { off, active, aware, adaptive } => {
                let value = settings::AncrGestureLoop { off, active, aware, adaptive };

                if !value.is_valid() {
                    use clap::error::ErrorKind;

                    let mut cmd = Args::command();
                    let err = cmd.error(
                        ErrorKind::InvalidValue,
                        "This command requires at least tow enabled ('true') modes"
                    );
                    err.exit();
                }

                let value = SettingValue::AncrGestureLoop(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::Anc { value } => {
                match value {
                    AncState::Off => {
                        let value = SettingValue::CurrentAncrState(settings::AncState::Off);
                        run(client, cmd_set_setting(handle, channel, value)).await
                    },
                    AncState::Aware => {
                        let value = SettingValue::CurrentAncrState(settings::AncState::Aware);
                        run(client, cmd_set_setting(handle, channel, value)).await
                    },
                    AncState::Active => {
                        let value = SettingValue::CurrentAncrState(settings::AncState::Active);
                        run(client, cmd_set_setting(handle, channel, value)).await
                    },
                    AncState::Adaptive => {
                        let value = SettingValue::CurrentAncrState(settings::AncState::Adaptive);
                        run(client, cmd_set_setting(handle, channel, value)).await
                    },
                    AncState::CycleNext => {
                        run(client, cmd_anc_cycle(handle, channel, true)).await
                    },
                    AncState::CyclePrev => {
                        run(client, cmd_anc_cycle(handle, channel, false)).await
                    },
                }
            },
            SetSetting::VolumeEq { value } => {
                let value = SettingValue::VolumeEqEnable(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::Eq { low_bass, bass, mid, treble, upper_treble } => {
                let value = settings::EqBands::new(low_bass, bass, mid, treble, upper_treble);
                let value = SettingValue::CurrentUserEq(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::Balance { value } => {
                let value = settings::VolumeAsymmetry::from_normalized(value);
                let value = SettingValue::VolumeAsymmetry(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::Mono { value } => {
                let value = SettingValue::SumToMono(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::VolumeExposureNotifications { value } => {
                let value = SettingValue::VolumeExposureNotifications(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::SpeechDetection { value } => {
                let value = SettingValue::SpeechDetection(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::CaseSounds { value } => {
                let value = SettingValue::CaseSounds(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::BudReturnSound { value } => {
                let value = SettingValue::BudReturnSound(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::HeadGestures { value } => {
                let value = SettingValue::HeadGestures(value.into());
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::BedtimeMode { value } => {
                let value = SettingValue::BedtimeMode(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::BedtimeModeActive { value } => {
                let value = StateValue::BedtimeMode(value);
                run(client, cmd_set_state(handle, channel, value)).await
            },
            SetSetting::LiveTranslateAnc { value } => {
                let value = SettingValue::LiveTranslateAnc(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
            SetSetting::TapToMute { value } => {
                let value = SettingValue::TapToMute(value);
                run(client, cmd_set_setting(handle, channel, value)).await
            },
        },
    }
}

async fn cmd_show_software(handle: ClientHandle, channel: u32) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    let info = service.get_software_info().await?;

    let fw_ver_case = info.firmware.as_ref()
        .and_then(|fw| fw.case.as_ref())
        .map(|fw| fw.version_string.as_str())
        .unwrap_or("unknown");

    let fw_ver_left = info.firmware.as_ref()
        .and_then(|fw| fw.left.as_ref())
        .map(|fw| fw.version_string.as_str())
        .unwrap_or("unknown");

    let fw_ver_right = info.firmware.as_ref()
        .and_then(|fw| fw.right.as_ref())
        .map(|fw| fw.version_string.as_str())
        .unwrap_or("unknown");

    let fw_unk_case = info.firmware.as_ref()
        .and_then(|fw| fw.case.as_ref())
        .map(|fw| fw.unknown.as_str())
        .unwrap_or("unknown");

    let fw_unk_left = info.firmware.as_ref()
        .and_then(|fw| fw.left.as_ref())
        .map(|fw| fw.unknown.as_str())
        .unwrap_or("unknown");

    let fw_unk_right = info.firmware.as_ref()
        .and_then(|fw| fw.right.as_ref())
        .map(|fw| fw.unknown.as_str())
        .unwrap_or("unknown");

    println!("firmware:");
    println!("  case:      {fw_ver_case} ({fw_unk_case})");
    println!("  left bud:  {fw_ver_left} ({fw_unk_left})");
    println!("  right bud: {fw_ver_right} ({fw_unk_right})");

    Ok(())
}

async fn cmd_show_hardware(handle: ClientHandle, channel: u32) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    let info = service.get_hardware_info().await?;

    let serial_case = info.serial_number.as_ref()
        .map(|ser| ser.case.as_str())
        .unwrap_or("unknown");

    let serial_left = info.serial_number.as_ref()
        .map(|ser| ser.left.as_str())
        .unwrap_or("unknown");

    let serial_right = info.serial_number.as_ref()
        .map(|ser| ser.right.as_str())
        .unwrap_or("unknown");

    println!("serial numbers:");
    println!("  case:      {serial_case}");
    println!("  left bud:  {serial_left}");
    println!("  right bud: {serial_right}");

    Ok(())
}

async fn cmd_show_runtime(handle: ClientHandle, channel: u32) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    let mut call = service.subscribe_to_runtime_info()?;

    let info = call.stream().next().await
        .ok_or_else(|| anyhow::anyhow!("stream terminated without item"))??;

    let bat_level_case = info.battery_info.as_ref()
        .and_then(|b| b.case.as_ref())
        .map(|b| b.level);

    let bat_state_case = info.battery_info.as_ref()
        .and_then(|b| b.case.as_ref())
        .map(|b| if b.state == 2 { "charging" } else if b.state == 1 { "not charging" } else { "unknown" })
        .unwrap_or("unknown");

    let bat_level_left = info.battery_info.as_ref()
        .and_then(|b| b.left.as_ref())
        .map(|b| b.level);

    let bat_state_left = info.battery_info.as_ref()
        .and_then(|b| b.left.as_ref())
        .map(|b| if b.state == 2 { "charging" } else if b.state == 1 { "not charging" } else { "unknown" })
        .unwrap_or("unknown");

    let bat_level_right = info.battery_info.as_ref()
        .and_then(|b| b.right.as_ref())
        .map(|b| b.level);

    let bat_state_right = info.battery_info.as_ref()
        .and_then(|b| b.right.as_ref())
        .map(|b| if b.state == 2 { "charging" } else if b.state == 1 { "not charging" } else { "unknown" })
        .unwrap_or("unknown");

    let place_left = info.placement.as_ref()
        .map(|p| if p.left_bud_in_case { "in case" } else { "out of case" })
        .unwrap_or("unknown");

    let place_right = info.placement.as_ref()
        .map(|p| if p.right_bud_in_case { "in case" } else { "out of case" })
        .unwrap_or("unknown");

    println!("clock: {} ms", info.timestamp_ms);
    println!();

    println!("battery:");
    if let Some(lvl) = bat_level_case {
        println!("  case:      {lvl}% ({bat_state_case})");
    } else {
        println!("  case:      unknown");
    }
    if let Some(lvl) = bat_level_left {
        println!("  left bud:  {lvl}% ({bat_state_left})");
    } else {
        println!("  left bud:  unknown");
    }
    if let Some(lvl) = bat_level_right {
        println!("  right bud: {lvl}% ({bat_state_right})");
    } else {
        println!("  right bud: unknown");
    }
    println!();

    println!("placement:");
    println!("  left bud:  {place_left}");
    println!("  right bud: {place_right}");

    let address = addr::address_for_channel(channel);
    let peer_local = address.map(|a| a.source());
    let peer_remote = address.map(|a| a.target());

    println!();
    println!("connection:");
    if let Some(peer) = peer_local {
        println!("  local:  {peer:?}");
    } else {
        println!("  local:  unknown");
    }
    if let Some(peer) = peer_remote {
        println!("  remote: {peer:?}");
    } else {
        println!("  remote: unknown");
    }

    Ok(())
}

async fn cmd_show_battery(handle: ClientHandle, channel: u32) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    let mut call = service.subscribe_to_runtime_info()?;

    let info = call.stream().next().await
        .ok_or_else(|| anyhow::anyhow!("stream terminated without item"))??;

    let bat_level_case = info.battery_info.as_ref()
        .and_then(|b| b.case.as_ref())
        .map(|b| b.level);

    let bat_state_case = info.battery_info.as_ref()
        .and_then(|b| b.case.as_ref())
        .map(|b| if b.state == 2 { "charging" } else if b.state == 1 { "not charging" } else { "unknown" })
        .unwrap_or("unknown");

    let bat_level_left = info.battery_info.as_ref()
        .and_then(|b| b.left.as_ref())
        .map(|b| b.level);

    let bat_state_left = info.battery_info.as_ref()
        .and_then(|b| b.left.as_ref())
        .map(|b| if b.state == 2 { "charging" } else if b.state == 1 { "not charging" } else { "unknown" })
        .unwrap_or("unknown");

    let bat_level_right = info.battery_info.as_ref()
        .and_then(|b| b.right.as_ref())
        .map(|b| b.level);

    let bat_state_right = info.battery_info.as_ref()
        .and_then(|b| b.right.as_ref())
        .map(|b| if b.state == 2 { "charging" } else if b.state == 1 { "not charging" } else { "unknown" })
        .unwrap_or("unknown");

    if let Some(lvl) = bat_level_case {
        println!("case:      {lvl}% ({bat_state_case})");
    } else {
        println!("case:      unknown");
    }
    if let Some(lvl) = bat_level_left {
        println!("left bud:  {lvl}% ({bat_state_left})");
    } else {
        println!("left bud:  unknown");
    }
    if let Some(lvl) = bat_level_right {
        println!("right bud: {lvl}% ({bat_state_right})");
    } else {
        println!("right bud: unknown");
    }

    Ok(())
}

async fn cmd_show_hearing(handle: ClientHandle, channel: u32) -> Result<()> {
    let mut service = DosimeterService::new(handle.clone(), channel);

    let mut call = service.subscribe_to_live_db()?;
    let live = call.stream().next().await
        .ok_or_else(|| anyhow::anyhow!("stream terminated without item"))??;

    // Each bud tracks its own exposure, so we need to query them separately.
    let (left, right) = tokio::join!(
        fetch_exposure(handle.clone(), channel, Peer::LeftBtCore),
        fetch_exposure(handle, channel, Peer::RightBtCore),
    );

    if let Some(db) = live.volume_db() {
        println!("volume: {db:.0} dB");
    } else {
        println!("volume: silent");
    }

    println!();

    println!("exposure (relative to WHO recommended limit):");

    for (name, summary) in [("left", left?), ("right", right?)] {
        let daily = summary.as_ref().map(|s| s.daily_exposure());
        let weekly = summary.as_ref().map(|s| s.weekly_exposure());

        println!("  {name} bud:");
        println!("    last 24 hours: {}", format_exposure(daily, DosimeterSummary::DAILY_EXPOSURE_LIMIT));
        println!("    last 7 days:   {}", format_exposure(weekly, DosimeterSummary::WEEKLY_EXPOSURE_LIMIT));
    }

    Ok(())
}

fn format_exposure(value: Option<f32>, limit: f32) -> String {
    match value {
        Some(value) => {
            let pa2h = value * DosimeterSummary::EXPOSURE_TO_PA2H;
            let percent = value / limit * 100.0;

            format!("{pa2h:.6} Pa²h ({percent:.1}%)")
        },
        None => "unknown".to_string(),
    }
}

/// Fetch the exposure summary from the given bud. Returns `None` if the bud
/// does not respond, e.g., because it is in the case.
async fn fetch_exposure(handle: ClientHandle, channel: u32, bud: Peer) -> Result<Option<DosimeterSummary>> {
    const TIMEOUT: Duration = Duration::from_secs(2);

    let mut service = DosimeterService::new(handle, channel_for_bud(channel, bud)?);

    match tokio::time::timeout(TIMEOUT, service.fetch_daily_summaries()).await {
        Ok(summary) => Ok(Some(summary?)),
        Err(_) => Ok(None),
    }
}

/// Get the channel for the given bud, based on the currently used one.
fn channel_for_bud(channel: u32, bud: Peer) -> Result<u32> {
    addr::address_for_channel(channel)
        .and_then(|addr| addr::channel_id(addr.source(), bud))
        .ok_or_else(|| anyhow::anyhow!("no channel available for {bud:?}"))
}

/// Run the eartip seal test.
///
/// Note: This handles Ctrl-C by itself, as we always need to end the test and
/// restore the normal operating mode of the buds.
async fn cmd_test_eartip_seal(handle: ClientHandle, channel: u32, play_sound: bool) -> Result<()> {
    const MODE_DELAY: Duration = Duration::from_millis(1600);
    const END_TIMEOUT: Duration = Duration::from_secs(2);

    let mut service = MaestroService::new(handle.clone(), channel);
    let mut left = EartipFitTestService::new(handle.clone(), channel_for_bud(channel, Peer::LeftBtCore)?);
    let mut right = EartipFitTestService::new(handle, channel_for_bud(channel, Peer::RightBtCore)?);

    println!("Testing eartip seal, this can take up to 40 seconds.");

    let sound = if play_sound {
        TestSound::play()
            .inspect_err(|err| println!("Could not play test sound: {err:#}."))
            .ok()
    } else {
        None
    };

    if sound.is_some() {
        println!("Make sure that the volume is at around 50% and stay still...");
    } else {
        println!("Make sure that music with a lot of bass is playing at around 50% volume and stay still...");
    }
    println!();

    let test = async {
        service.write_setting(SettingValue::OttsMode(1)).await?;
        tokio::time::sleep(MODE_DELAY).await;

        anyhow::Ok(tokio::join!(run_eartip_test(&mut left), run_eartip_test(&mut right)))
    };

    let result = tokio::select! {
        res = test => res.map(Some),
        sig = tokio::signal::ctrl_c() => sig.map(|_| None).map_err(Into::into),
    };

    if let Some(sound) = sound {
        sound.stop().await;
    }

    // Always clean up. Tests that provided a result have already ended by
    // themselves. Ending the test may fail if it is not running or if the bud is
    // not connected, so ignore any errors for that.
    let (left_done, right_done) = match &result {
        Ok(Some((left, right))) => (left.is_ok(), right.is_ok()),
        _ => (false, false),
    };

    if !left_done {
        let _ = tokio::time::timeout(END_TIMEOUT, left.end_test()).await;
    }
    if !right_done {
        let _ = tokio::time::timeout(END_TIMEOUT, right.end_test()).await;
    }

    tokio::time::timeout(END_TIMEOUT, service.write_setting(SettingValue::OttsMode(0))).await
        .map_err(|_| anyhow::anyhow!("timed out ending test mode"))??;

    let Some((left, right)) = result? else {
        println!("Test cancelled.");
        return Ok(());
    };

    println!("left bud:  {}", format_eartip_result(left));
    println!("right bud: {}", format_eartip_result(right));

    Ok(())
}

/// Reconnect and switch the buds back to their normal operating mode.
async fn reset_test_mode(session: &bluer::Session, dev: &bluer::Device) {
    const MAX_TRIES: u32 = 3;
    const RETRY_DELAY: Duration = Duration::from_secs(3);
    const TIMEOUT: Duration = Duration::from_secs(10);

    eprintln!("Test failed, reconnecting to end test mode...");

    let reset = async {
        for i in 1..=MAX_TRIES {
            // The buds tend to refuse new connections for a couple of seconds
            // after a connection has been reset.
            tokio::time::sleep(RETRY_DELAY).await;

            match tokio::time::timeout(TIMEOUT, try_reset_test_mode(session, dev)).await {
                Ok(Ok(())) => return true,
                Ok(Err(err)) => tracing::warn!("failed to end test mode ({i}/{MAX_TRIES}): {err:#}"),
                Err(_) => tracing::warn!("failed to end test mode ({i}/{MAX_TRIES}): timed out"),
            }
        }

        false
    };

    let success = tokio::select! {
        success = reset => success,
        _ = tokio::signal::ctrl_c() => false,
    };

    if success {
        eprintln!("The buds are back in their normal mode.");
    } else {
        eprintln!("The buds may still be in test mode. Run the test again to reset this.");
    }
}

async fn try_reset_test_mode(session: &bluer::Session, dev: &bluer::Device) -> Result<()> {
    let stream = bt::connect_maestro_rfcomm(session, dev).await?;
    let mut client = Client::new(Codec::new().wrap(stream));
    let handle = client.handle();
    let channel = utils::resolve_channel(&mut client).await?;

    run_to_completion(client, cmd_set_setting(handle, channel, SettingValue::OttsMode(0))).await
}

async fn run_eartip_test(service: &mut EartipFitTestService) -> Result<EartipFitTestResult> {
    const START_TIMEOUT: Duration = Duration::from_secs(10);
    const RESULT_TIMEOUT: Duration = Duration::from_secs(40);

    tokio::time::timeout(START_TIMEOUT, service.start_test()).await
        .map_err(|_| anyhow::anyhow!("bud did not respond"))??;

    let mut call = service.subscribe_to_results()?;

    // The stream is closed once the test is complete. The last result is the
    // final one.
    let wait_for_result = async {
        let mut stream = call.stream();
        let mut last = None;

        while let Some(result) = stream.next().await {
            let result = result?;
            tracing::debug!(?result, "received eartip test result");
            last = Some(result);
        }

        last.ok_or_else(|| anyhow::anyhow!("test ended without result"))
    };

    tokio::time::timeout(RESULT_TIMEOUT, wait_for_result).await
        .map_err(|_| anyhow::anyhow!("timed out waiting for result"))?
}

fn format_eartip_result(result: Result<EartipFitTestResult>) -> String {
    // Default values used by the official app for the Pixel Buds Pro 2.
    const FIT_MIN: f32 = 80.0;
    const FIT_MAX: f32 = 200.0;
    const NOISE_MAX: f32 = 40.0;
    const INVALID: f32 = 255.0;

    let result = match result {
        Ok(result) => result,
        Err(err) => return format!("failed ({err})"),
    };

    let (fit, noise) = (result.fit_score, result.noise_score);

    let verdict = if fit >= INVALID || noise >= INVALID {
        "no valid result"
    } else if noise > NOISE_MAX {
        "too noisy, try reseating the bud or a quieter environment, and run the test again"
    } else if fit > FIT_MIN && fit <= FIT_MAX {
        "good"
    } else {
        "needs adjustment, try reseating the bud or a different eartip"
    };

    format!("{verdict} (fit: {fit:.1}, noise: {noise:.1})")
}

/// Detect and print head gestures.
///
/// Note: This handles Ctrl-C by itself, as we always need to end the detection.
async fn cmd_monitor_head_gestures(handle: ClientHandle, channel: u32) -> Result<()> {
    const END_TIMEOUT: Duration = Duration::from_secs(2);

    let mut service = HeadGestureService::new(handle, channel);

    let detect = async {
        service.start_detection().await?;
        let mut call = service.subscribe_to_results()?;

        println!("Nod or shake your head, press Ctrl-C to stop...");
        println!();

        let mut stream = call.stream();
        while let Some(result) = stream.next().await {
            let result = result?;
            tracing::debug!(?result, "received head gesture result");

            println!("{}", format_head_gesture(&result));
        }

        anyhow::bail!("detection has been stopped by the buds")
    };

    let result = tokio::select! {
        res = detect => res,
        sig = tokio::signal::ctrl_c() => sig.map_err(Into::into),
    };

    // Always clean up, but prefer reporting any previous error.
    let end = tokio::time::timeout(END_TIMEOUT, service.end_detection()).await
        .map_err(|_| anyhow::anyhow!("timed out ending detection"))
        .and_then(|res| res.map_err(Into::into));

    result.and(end)
}

fn format_head_gesture(result: &HeadGestureResult) -> String {
    let gesture = result.event.as_ref().map_or(result.gesture, |event| event.gesture);

    let name = match HeadGestureType::try_from(gesture) {
        Ok(HeadGestureType::HeadGestureNod) => "nod".to_owned(),
        Ok(HeadGestureType::HeadGestureShake) => "shake".to_owned(),
        _ => format!("unknown gesture ({gesture})"),
    };

    match &result.event {
        Some(event) => format!("{name} (count: {})", event.count),
        None => name,
    }
}

async fn cmd_get_setting<T>(handle: ClientHandle, channel: u32, setting: T) -> Result<()>
where
    T: Setting,
    T::Type: std::fmt::Display,
{
    let mut service = MaestroService::new(handle, channel);

    let value = service.read_setting(setting).await.map_err(describe_setting_error)?;
    println!("{value}");

    Ok(())
}

async fn cmd_set_setting(handle: ClientHandle, channel: u32, setting: SettingValue) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    service.write_setting(setting).await.map_err(describe_setting_error)?;
    Ok(())
}

async fn cmd_get_state<T>(handle: ClientHandle, channel: u32, state: T) -> Result<()>
where
    T: State,
    T::Type: std::fmt::Display,
{
    let mut service = MaestroService::new(handle, channel);

    let value = service.read_state(state).await.map_err(describe_setting_error)?;
    println!("{value}");

    Ok(())
}

async fn cmd_set_state(handle: ClientHandle, channel: u32, state: StateValue) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    service.write_state(state).await.map_err(describe_setting_error)?;
    Ok(())
}

/// Add a description for errors caused by accessing unsupported settings.
///
/// The buds respond with status "unknown" if they do not know a setting.
fn describe_setting_error(err: maestro::pwrpc::Error) -> anyhow::Error {
    let unsupported = err.code() == maestro::pwrpc::Status::Unknown;
    let err = anyhow::Error::from(err);

    if unsupported {
        err.context("this setting does not seem to be supported by your device")
    } else {
        err
    }
}

async fn cmd_anc_cycle(handle: ClientHandle, channel: u32, forward: bool) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    let enabled = service.read_setting(settings::id::AncrGestureLoop).await?;
    let state = service.read_setting(settings::id::CurrentAncrState).await?;

    if let settings::AncState::Unknown(x) = state {
        anyhow::bail!("unknown ANC state: {x}");
    }

    let states = [
        (settings::AncState::Active, enabled.active),
        (settings::AncState::Off, enabled.off),
        (settings::AncState::Aware, enabled.aware),
        (settings::AncState::Adaptive, enabled.adaptive),
    ];

    let index = states.iter().position(|(s, _)| *s == state).unwrap();

    for offs in 1..states.len() {
        let next = if forward {
            index + offs
        } else {
            index + states.len() - offs
        } % states.len();

        let (state, enabled) = states[next];
        if enabled {
            service.write_setting(SettingValue::CurrentAncrState(state)).await?;
            break;
        }
    }

    Ok(())
}

pub async fn run<S, E, F>(client: Client<S>, task: F) -> Result<()>
where
    S: futures::Sink<maestro::pwrpc::types::RpcPacket>,
    S: futures::Stream<Item = Result<maestro::pwrpc::types::RpcPacket, E>> + Unpin,
    maestro::pwrpc::Error: From<E>,
    maestro::pwrpc::Error: From<S::Error>,
    F: Future<Output=Result<(), anyhow::Error>>,
{
    run_to_completion(client, async {
        tokio::select! {
            res = task => res,
            sig = tokio::signal::ctrl_c() => {
                sig?;
                tracing::trace!("client termination requested");
                Ok(())
            },
        }
    }).await
}

/// Same as `run()`, but does not abort the task on Ctrl-C. The task is expected
/// to handle this by itself.
pub async fn run_to_completion<S, E, F>(mut client: Client<S>, task: F) -> Result<()>
where
    S: futures::Sink<maestro::pwrpc::types::RpcPacket>,
    S: futures::Stream<Item = Result<maestro::pwrpc::types::RpcPacket, E>> + Unpin,
    maestro::pwrpc::Error: From<E>,
    maestro::pwrpc::Error: From<S::Error>,
    F: Future<Output=Result<(), anyhow::Error>>,
{
    tokio::select! {
        res = client.run() => {
            res?;
            anyhow::bail!("client terminated unexpectedly");
        },
        res = task => {
            res?;
            tracing::trace!("task terminated successfully");
        }
    }

    client.terminate().await?;

    tracing::trace!("client terminated successfully");
    Ok(())
}
