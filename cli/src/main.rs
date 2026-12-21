mod bt;
mod cli;
mod json;
mod time;

#[cfg_attr(not(feature = "sound"), path = "sound_stub.rs")]
mod sound;

use std::io::Write;
use std::pin::Pin;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, CommandFactory};
use futures::{Future, Sink, Stream, StreamExt};
use serde_json::{json, Value};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use maestro::protocol::{utils, addr};
use maestro::protocol::addr::Peer;
use maestro::protocol::types::{
    settings_rsp, BatteryState, DeviceBatteryInfo, DosimeterSummary, EartipFitTestResult, HardwareConfig, HardwareInfo,
    HardwareVersion, HeadGestureResult, HeadGestureType, RuntimeInfo,
};
use maestro::pwrpc::Status;
use maestro::pwrpc::client::{Client, ClientHandle};
use maestro::pwrpc::types::RpcPacket;
use maestro::protocol::codec::Codec;
use maestro::service::{DosimeterService, EartipFitTestService, HeadGestureService, MaestroService, MultipointService};
use maestro::service::settings::{self, Setting, SettingValue};
use maestro::service::state::{self, MicMuteReason, MicMuteState, State, StateValue};

use cli::*;
use json::ToJson;
use sound::TestSound;


/// Time limit for connecting to the buds.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Time limit for anything that the buds are expected to respond to immediately.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);


fn main() -> ExitCode {
    // Print log messages to stderr, so that the output can be used with pipes.
    let filter = std::env::var("RUST_LOG").ok()
        .and_then(|filter| filter.parse().ok())
        .unwrap_or_else(|| Targets::new().with_default(LevelFilter::INFO));

    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(filter)
        .init();

    let args = Args::parse();
    let json = args.json;

    let Err(err) = rfcomm::run(move || run_command(args)) else {
        return ExitCode::SUCCESS;
    };

    // Fall back to stderr if we cannot write to stdout.
    if !json || print_line(json::error(&err)).is_err() {
        eprintln!("Error: {err:?}");
    }

    ExitCode::FAILURE
}

async fn run_command(args: Args) -> Result<()> {
    let json = args.json;

    // set up session
    let session = rfcomm::Session::new().await?;

    // set up device
    let dev = if let Some(address) = args.device {
        tracing::debug!("using provided address: {}", address);
        session.device(address)?
    } else {
        tracing::debug!("no device specified, searching for compatible one");
        bt::find_maestro_device(&session).await?
    };

    // set up profile
    let stream = tokio::select! {
        stream = tokio::time::timeout(CONNECT_TIMEOUT, dev.connect(maestro::UUID)) => {
            stream.map_err(|_| anyhow::anyhow!("timed out connecting to the buds, try reconnecting them"))??
        },
        // Stop connecting properly instead of being terminated. On macOS, the
        // latter may block the connection for all programs until the buds
        // disconnect.
        sig = tokio::signal::ctrl_c() => {
            sig?;
            anyhow::bail!("interrupted while connecting");
        },
    };

    // set up codec
    let codec = Codec::new();
    let stream = codec.wrap(stream);

    // set up RPC client
    let mut client = Client::new(stream);
    let handle = client.handle();

    // resolve channel
    let channel = utils::resolve_channel(&mut client).await
        .map_err(|err| match err.code() {
            Status::DeadlineExceeded => anyhow::anyhow!("the buds did not respond, try reconnecting them"),
            _ => err.into(),
        })?;

    match args.command {
        Command::Show { command } => match command {
            ShowCommand::Software => run(client, cmd_show_software(handle, channel, json)).await,
            ShowCommand::Hardware => run(client, cmd_show_hardware(handle, channel, json)).await,
            ShowCommand::Runtime => run(client, cmd_show_runtime(handle, channel, json)).await,
            ShowCommand::Battery => run(client, cmd_show_battery(handle, channel, json)).await,
            ShowCommand::Hearing => run(client, cmd_show_hearing(handle, channel, json)).await,
        },
        Command::Source { command } => match command {
            SourceCommand::Show => run(client, cmd_source_show(handle, channel, json)).await,
            SourceCommand::Take => {
                run_to_completion(client, cmd_source_take(handle, channel)).await
            },
        },
        Command::Test { command } => match command {
            TestCommand::EartipSeal { no_sound } => {
                let task = cmd_test_eartip_seal(handle, channel, !no_sound, json);
                let result = run_to_completion(client, task).await;

                // The buds may still be in test mode if anything went wrong,
                // e.g., if the connection has been lost.
                if result.is_err() {
                    reset_test_mode(&dev).await;
                }

                result
            },
        },
        Command::Monitor { command } => match command {
            MonitorCommand::Runtime => {
                cmd_monitor_runtime(&dev, client, channel, json).await
            },
            MonitorCommand::HeadGestures => {
                run_to_completion(client, cmd_monitor_head_gestures(handle, channel, json)).await
            },
            MonitorCommand::MicMute => {
                cmd_monitor_mic_mute(&dev, client, channel, json).await
            },
        },
        Command::Get { setting } => match setting {
            GetSetting::AutoOta => {
                run(client, cmd_get_setting(handle, channel, json, "auto_ota", settings::id::AutoOtaEnable)).await
            },
            GetSetting::Ohd => {
                run(client, cmd_get_setting(handle, channel, json, "ohd", settings::id::OhdEnable)).await
            },
            GetSetting::OobeIsFinished => {
                run(client, cmd_get_setting(handle, channel, json, "oobe_is_finished", settings::id::OobeIsFinished)).await
            },
            GetSetting::Gestures => {
                run(client, cmd_get_setting(handle, channel, json, "gestures", settings::id::GestureEnable)).await
            },
            GetSetting::Diagnostics => {
                run(client, cmd_get_setting(handle, channel, json, "diagnostics", settings::id::DiagnosticsEnable)).await
            }
            GetSetting::OobeMode => {
                run(client, cmd_get_setting(handle, channel, json, "oobe_mode", settings::id::OobeMode)).await
            },
            GetSetting::GestureControl => {
                run(client, cmd_get_setting(handle, channel, json, "gesture_control", settings::id::GestureControl)).await
            },
            GetSetting::Multipoint => {
                run(client, cmd_get_setting(handle, channel, json, "multipoint", settings::id::MultipointEnable)).await
            },
            GetSetting::AncGestureLoop => {
                run(client, cmd_get_setting(handle, channel, json, "anc_gesture_loop", settings::id::AncrGestureLoop)).await
            }
            GetSetting::Anc => {
                run(client, cmd_get_setting(handle, channel, json, "anc", settings::id::CurrentAncrState)).await
            },
            GetSetting::VolumeEq => {
                run(client, cmd_get_setting(handle, channel, json, "volume_eq", settings::id::VolumeEqEnable)).await
            },
            GetSetting::Eq => {
                run(client, cmd_get_setting(handle, channel, json, "eq", settings::id::CurrentUserEq)).await
            },
            GetSetting::Balance => {
                run(client, cmd_get_setting(handle, channel, json, "balance", settings::id::VolumeAsymmetry)).await
            },
            GetSetting::Mono => {
                run(client, cmd_get_setting(handle, channel, json, "mono", settings::id::SumToMono)).await
            },
            GetSetting::VolumeExposureNotifications => {
                run(client, cmd_get_setting(handle, channel, json, "volume_exposure_notifications", settings::id::VolumeExposureNotifications)).await
            },
            GetSetting::SpeechDetection => {
                run(client, cmd_get_setting(handle, channel, json, "speech_detection", settings::id::SpeechDetection)).await
            },
            GetSetting::CaseSounds => {
                run(client, cmd_get_setting(handle, channel, json, "case_sounds", settings::id::CaseSounds)).await
            },
            GetSetting::BudReturnSound => {
                run(client, cmd_get_setting(handle, channel, json, "bud_return_sound", settings::id::BudReturnSound)).await
            },
            GetSetting::HeadGestures => {
                run(client, cmd_get_setting(handle, channel, json, "head_gestures", settings::id::HeadGestures)).await
            },
            GetSetting::BedtimeMode => {
                run(client, cmd_get_setting(handle, channel, json, "bedtime_mode", settings::id::BedtimeMode)).await
            },
            GetSetting::BedtimeModeActive => {
                run(client, cmd_get_state(handle, channel, json, "bedtime_mode_active", state::id::BedtimeMode)).await
            },
            GetSetting::LiveTranslateAnc => {
                run(client, cmd_get_setting(handle, channel, json, "live_translate_anc", settings::id::LiveTranslateAnc)).await
            },
            GetSetting::TapToMute => {
                run(client, cmd_get_setting(handle, channel, json, "tap_to_mute", settings::id::TapToMute)).await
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

async fn cmd_show_software(handle: ClientHandle, channel: u32, json: bool) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    let info = service.get_software_info().await?;

    if json {
        return print_line(json::software(&info));
    }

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

    let fw_build_case = info.firmware.as_ref()
        .and_then(|fw| fw.case.as_ref())
        .map(|fw| format_build_timestamp(&fw.build_timestamp))
        .unwrap_or_else(|| "unknown".into());

    let fw_build_left = info.firmware.as_ref()
        .and_then(|fw| fw.left.as_ref())
        .map(|fw| format_build_timestamp(&fw.build_timestamp))
        .unwrap_or_else(|| "unknown".into());

    let fw_build_right = info.firmware.as_ref()
        .and_then(|fw| fw.right.as_ref())
        .map(|fw| format_build_timestamp(&fw.build_timestamp))
        .unwrap_or_else(|| "unknown".into());

    println!("firmware:");
    println!("  case:      {fw_ver_case} ({fw_build_case})");
    println!("  left bud:  {fw_ver_left} ({fw_build_left})");
    println!("  right bud: {fw_ver_right} ({fw_build_right})");
    println!();
    println!("clock:     {}", format_timestamp_ms(info.timestamp_ms));
    println!("random id: {:#018x}", info.random_id);

    Ok(())
}

async fn cmd_show_hardware(handle: ClientHandle, channel: u32, json: bool) -> Result<()> {
    let mut service = MaestroService::new(handle.clone(), channel);

    let mut info = service.get_hardware_info().await?;

    // Each bud only knows its own configuration and potentially the one of the
    // case, so we also need to ask the other one.
    let other = match addr::address_for_channel(channel).map(|addr| addr.target()) {
        Some(Peer::LeftBtCore) => Peer::RightBtCore,
        _ => Peer::LeftBtCore,
    };

    if let Some(other) = fetch_hardware_info(handle, channel, other).await? {
        info.fatp_config = merge_hardware_config(info.fatp_config, other.fatp_config);
        info.smt_config = merge_hardware_config(info.smt_config, other.smt_config);
    }

    if json {
        return print_line(json::hardware(&info));
    }

    let serial_case = info.serial_number.as_ref()
        .map(|ser| ser.case.as_str())
        .unwrap_or("unknown");

    let serial_left = info.serial_number.as_ref()
        .map(|ser| ser.left.as_str())
        .unwrap_or("unknown");

    let serial_right = info.serial_number.as_ref()
        .map(|ser| ser.right.as_str())
        .unwrap_or("unknown");

    if let Some(model) = device_model(info.device_type) {
        println!("device type: {} ({model})", info.device_type);
    } else {
        println!("device type: {}", info.device_type);
    }
    if let Some(sku) = info.sku {
        println!("sku:         {sku}");
    } else {
        println!("sku:         unknown");
    }
    println!();

    println!("hardware version:");
    println!("  case:      {}", hardware_version_name(info.case_version));
    println!("  buds:      {}", hardware_version_name(info.bud_version));
    println!();

    println!("fatp config:");
    print_hardware_config(info.fatp_config.as_ref());
    println!();

    println!("smt config:");
    print_hardware_config(info.smt_config.as_ref());
    println!();

    println!("serial numbers:");
    println!("  case:      {serial_case}");
    println!("  left bud:  {serial_left}");
    println!("  right bud: {serial_right}");

    Ok(())
}

async fn cmd_show_runtime(handle: ClientHandle, channel: u32, json: bool) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    let mut call = service.subscribe_to_runtime_info()?;

    let info = call.stream().next().await
        .ok_or_else(|| anyhow::anyhow!("stream terminated without item"))??;

    let address = addr::address_for_channel(channel);
    let peer_local = address.map(|a| a.source());
    let peer_remote = address.map(|a| a.target());

    if json {
        return print_line(json::runtime(&info, peer_local, peer_remote));
    }

    let bat_level_case = info.battery_info.as_ref()
        .and_then(|b| b.case.as_ref())
        .map(|b| b.level);

    let bat_state_case = info.battery_info.as_ref()
        .and_then(|b| b.case.as_ref())
        .map(|b| battery_state_name(b.state))
        .unwrap_or("unknown");

    let bat_level_left = info.battery_info.as_ref()
        .and_then(|b| b.left.as_ref())
        .map(|b| b.level);

    let bat_state_left = info.battery_info.as_ref()
        .and_then(|b| b.left.as_ref())
        .map(|b| battery_state_name(b.state))
        .unwrap_or("unknown");

    let bat_level_right = info.battery_info.as_ref()
        .and_then(|b| b.right.as_ref())
        .map(|b| b.level);

    let bat_state_right = info.battery_info.as_ref()
        .and_then(|b| b.right.as_ref())
        .map(|b| battery_state_name(b.state))
        .unwrap_or("unknown");

    let place_left = info.placement.as_ref()
        .map(|p| if p.left_bud_in_case { "in case" } else { "out of case" })
        .unwrap_or("unknown");

    let place_right = info.placement.as_ref()
        .map(|p| if p.right_bud_in_case { "in case" } else { "out of case" })
        .unwrap_or("unknown");

    println!("clock: {}", format_timestamp_ms(info.timestamp_ms));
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
    println!();

    let low_latency = info.placement.as_ref()
        .map(|p| if p.low_latency_mode { "enabled" } else { "disabled" })
        .unwrap_or("unknown");

    println!("low-latency mode: {low_latency}");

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

fn device_model(device_type: i32) -> Option<&'static str> {
    match device_type {
        4 | 5 => Some("Pixel Buds Pro"),
        6 => Some("Pixel Buds Pro 2"),
        _ => None,
    }
}

fn battery_state_name(state: i32) -> &'static str {
    match BatteryState::try_from(state) {
        Ok(BatteryState::BatteryNotCharging) => "not charging",
        Ok(BatteryState::BatteryCharging) => "charging",
        Ok(BatteryState::BatteryChargingWireless) => "charging wirelessly",
        Ok(BatteryState::Unknown) | Err(_) => "unknown",
    }
}

fn hardware_version_name(version: Option<i32>) -> String {
    match version.map(HardwareVersion::try_from) {
        Some(Ok(HardwareVersion::HwVerUnknown)) | None => "unknown".into(),
        Some(Ok(version)) => version.as_str_name().trim_start_matches("HW_VER_").into(),
        Some(Err(err)) => format!("unknown ({})", err.0),
    }
}

/// Fetch the hardware info from the given bud. Returns `None` if the bud does
/// not respond, e.g. because it is not connected.
async fn fetch_hardware_info(handle: ClientHandle, channel: u32, bud: Peer) -> Result<Option<HardwareInfo>> {
    const TIMEOUT: Duration = Duration::from_secs(2);

    let mut service = MaestroService::new(handle, channel_for_bud(channel, bud)?);

    match tokio::time::timeout(TIMEOUT, service.get_hardware_info()).await {
        Ok(info) => Ok(Some(info?)),
        Err(_) => Ok(None),
    }
}

/// Fill in values missing in the first config with the ones from the second.
fn merge_hardware_config(a: Option<HardwareConfig>, b: Option<HardwareConfig>) -> Option<HardwareConfig> {
    let (a, b) = match (a, b) {
        (Some(a), Some(b)) => (a, b),
        (a, b) => return a.or(b),
    };

    let merge = |a: String, b: String| if a.is_empty() { b } else { a };

    Some(HardwareConfig {
        left: merge(a.left, b.left),
        right: merge(a.right, b.right),
        case: merge(a.case, b.case),
    })
}

fn print_hardware_config(config: Option<&HardwareConfig>) {
    let config = config.cloned().unwrap_or_default();
    let value = |value: String| if value.is_empty() { "unknown".into() } else { value };

    println!("  case:      {}", value(config.case));
    println!("  left bud:  {}", value(config.left));
    println!("  right bud: {}", value(config.right));
}

fn format_build_timestamp(timestamp: &str) -> String {
    match parse_build_timestamp(timestamp) {
        Some(secs) => format!("built {}", time::format_unix(secs)),
        None => timestamp.into(),
    }
}

/// Parse the given build timestamp. Returns `None` if it does not look like a
/// unix timestamp.
fn parse_build_timestamp(timestamp: &str) -> Option<i64> {
    timestamp.parse::<u32>().ok()
        .filter(|secs| *secs >= 1_000_000_000)
        .map(Into::into)
}

fn format_timestamp_ms(timestamp: i64) -> String {
    time::format_unix(timestamp.div_euclid(1000))
}

async fn cmd_show_battery(handle: ClientHandle, channel: u32, json: bool) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    let mut call = service.subscribe_to_runtime_info()?;

    let info = call.stream().next().await
        .ok_or_else(|| anyhow::anyhow!("stream terminated without item"))??;

    if json {
        return print_line(json::battery(&info.battery_info.unwrap_or_default()));
    }

    let bat_level_case = info.battery_info.as_ref()
        .and_then(|b| b.case.as_ref())
        .map(|b| b.level);

    let bat_state_case = info.battery_info.as_ref()
        .and_then(|b| b.case.as_ref())
        .map(|b| battery_state_name(b.state))
        .unwrap_or("unknown");

    let bat_level_left = info.battery_info.as_ref()
        .and_then(|b| b.left.as_ref())
        .map(|b| b.level);

    let bat_state_left = info.battery_info.as_ref()
        .and_then(|b| b.left.as_ref())
        .map(|b| battery_state_name(b.state))
        .unwrap_or("unknown");

    let bat_level_right = info.battery_info.as_ref()
        .and_then(|b| b.right.as_ref())
        .map(|b| b.level);

    let bat_state_right = info.battery_info.as_ref()
        .and_then(|b| b.right.as_ref())
        .map(|b| battery_state_name(b.state))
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

async fn cmd_show_hearing(handle: ClientHandle, channel: u32, json: bool) -> Result<()> {
    let mut service = DosimeterService::new(handle.clone(), channel);

    let mut call = service.subscribe_to_live_db()?;
    let live = call.stream().next().await
        .ok_or_else(|| anyhow::anyhow!("stream terminated without item"))??;

    // Each bud tracks its own exposure, so we need to query them separately.
    let (left, right) = tokio::join!(
        fetch_exposure(handle.clone(), channel, Peer::LeftBtCore),
        fetch_exposure(handle, channel, Peer::RightBtCore),
    );

    let (left, right) = (left?, right?);

    if json {
        return print_line(json::hearing(&live, left.as_ref(), right.as_ref()));
    }

    if let Some(db) = live.volume_db() {
        println!("volume: {db:.0} dB");
    } else {
        println!("volume: silent");
    }

    println!();

    println!("exposure (relative to WHO recommended limit):");

    for (name, summary) in [("left", left), ("right", right)] {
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
            let percent = exposure_percent(value, limit);

            format!("{pa2h:.6} Pa²h ({percent:.1}%)")
        },
        None => "unknown".to_string(),
    }
}

fn exposure_percent(value: f32, limit: f32) -> f32 {
    value / limit * 100.0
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
async fn cmd_test_eartip_seal(handle: ClientHandle, channel: u32, play_sound: bool, json: bool) -> Result<()> {
    const MODE_DELAY: Duration = Duration::from_millis(1600);
    const END_TIMEOUT: Duration = Duration::from_secs(2);

    let mut service = MaestroService::new(handle.clone(), channel);
    let mut left = EartipFitTestService::new(handle.clone(), channel_for_bud(channel, Peer::LeftBtCore)?);
    let mut right = EartipFitTestService::new(handle, channel_for_bud(channel, Peer::RightBtCore)?);

    // Only print the result to stdout when using JSON.
    let message = |text: &str| if json { eprintln!("{text}") } else { println!("{text}") };

    message("Testing eartip seal, this can take up to 40 seconds.");

    let sound = if play_sound {
        TestSound::play()
            .inspect_err(|err| message(&format!("Could not play test sound: {err:#}.")))
            .ok()
    } else {
        None
    };

    if sound.is_some() {
        message("Make sure that the volume is at around 50% and stay still...");
    } else {
        message("Make sure that music with a lot of bass is playing at around 50% volume and stay still...");
    }
    message("");

    let test = async {
        with_timeout(service.write_setting(SettingValue::OttsMode(1))).await?;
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
        message("Test cancelled.");
        return Ok(());
    };

    if json {
        return print_line(json::eartip_seal(&left, &right));
    }

    println!("left bud:  {}", format_eartip_result(left));
    println!("right bud: {}", format_eartip_result(right));

    Ok(())
}

/// Reconnect and switch the buds back to their normal operating mode.
async fn reset_test_mode(dev: &rfcomm::Device) {
    const MAX_TRIES: u32 = 3;
    const RETRY_DELAY: Duration = Duration::from_secs(3);
    const TIMEOUT: Duration = Duration::from_secs(10);

    eprintln!("Test failed, reconnecting to end test mode...");

    let reset = async {
        for i in 1..=MAX_TRIES {
            // The buds tend to refuse new connections for a couple of seconds
            // after a connection has been reset.
            tokio::time::sleep(RETRY_DELAY).await;

            match tokio::time::timeout(TIMEOUT, try_reset_test_mode(dev)).await {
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

async fn try_reset_test_mode(dev: &rfcomm::Device) -> Result<()> {
    let stream = dev.connect(maestro::UUID).await?;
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

type SealResult = Result<EartipFitTestResult>;

enum EartipVerdict {
    Good,
    NeedsAdjustment,
    TooNoisy,
    Invalid,
}

impl From<&EartipFitTestResult> for EartipVerdict {
    fn from(result: &EartipFitTestResult) -> Self {
        // Default values used by the official app for the Pixel Buds Pro 2.
        const FIT_MIN: f32 = 80.0;
        const FIT_MAX: f32 = 200.0;
        const NOISE_MAX: f32 = 40.0;
        const INVALID: f32 = 255.0;

        let (fit, noise) = (result.fit_score, result.noise_score);

        if fit >= INVALID || noise >= INVALID {
            Self::Invalid
        } else if noise > NOISE_MAX {
            Self::TooNoisy
        } else if fit > FIT_MIN && fit <= FIT_MAX {
            Self::Good
        } else {
            Self::NeedsAdjustment
        }
    }
}

fn format_eartip_result(result: SealResult) -> String {
    let result = match result {
        Ok(result) => result,
        Err(err) => return format!("failed ({err})"),
    };

    let verdict = match EartipVerdict::from(&result) {
        EartipVerdict::Good => "good",
        EartipVerdict::NeedsAdjustment => "needs adjustment, try reseating the bud or a different eartip",
        EartipVerdict::TooNoisy => "too noisy, try reseating the bud or a quieter environment, and run the test again",
        EartipVerdict::Invalid => "no valid result",
    };

    format!("{verdict} (fit: {:.1}, noise: {:.1})", result.fit_score, result.noise_score)
}

async fn cmd_source_show(handle: ClientHandle, channel: u32, json: bool) -> Result<()> {
    let mut service = MultipointService::new(handle, channel);
    let mut call = service.subscribe_to_quiet_mode_status()?;

    let status = call.stream().next().await
        .ok_or_else(|| anyhow::anyhow!("stream terminated without item"))??;

    if json {
        print_line(json!({ "other_device_playing": status.quiet }))
    } else {
        print_line(if status.quiet { "other device" } else { "this device, or not playing" })
    }
}

async fn cmd_source_take(handle: ClientHandle, channel: u32) -> Result<()> {
    const SWITCH_TIMEOUT: Duration = Duration::from_secs(5);
    const RESET_TIMEOUT: Duration = Duration::from_secs(2);

    let mut service = MultipointService::new(handle.clone(), channel);

    let switch = async {
        let mut service = MultipointService::new(handle, channel);
        let mut events = service.clone();
        let mut call = events.subscribe_to_quiet_mode_status()?;

        // This also switches audio to this device.
        service.set_switching_allowed(false).await?;

        let mut stream = call.stream();
        while let Some(status) = stream.next().await {
            if !status?.quiet {
                return Ok(());
            }
        }

        anyhow::bail!("the buds stopped reporting changes")
    };

    let result = tokio::select! {
        res = tokio::time::timeout(SWITCH_TIMEOUT, switch) => res
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the buds did not switch to this device"))),
        sig = tokio::signal::ctrl_c() => sig.map_err(Into::into),
    };

    // Always allow switching again, but prefer reporting any previous error.
    let reset = tokio::time::timeout(RESET_TIMEOUT, service.set_switching_allowed(true)).await
        .map_err(|_| anyhow::anyhow!("timed out allowing other devices to take over again"))
        .and_then(|res| res.map_err(Into::into));

    result.and(reset)
}

/// Connection to a device, transmitting RPC packets.
trait MaestroStream:
    Sink<RpcPacket, Error = std::io::Error> + Stream<Item = std::io::Result<RpcPacket>> + Unpin {}

impl<T> MaestroStream for T
where
    T: Sink<RpcPacket, Error = std::io::Error> + Stream<Item = std::io::Result<RpcPacket>> + Unpin {}

/// Reconnect to the device after the connection has been lost.
///
/// Returns the new client and its channel.
async fn reconnect(dev: &rfcomm::Device) -> Result<(Client<impl MaestroStream>, u32)> {
    const MAX_TRIES: u32 = 20;
    const RETRY_DELAY: Duration = Duration::from_secs(3);
    const TIMEOUT: Duration = Duration::from_secs(10);

    for i in 1..=MAX_TRIES {
        // The buds tend to refuse new connections for a couple of seconds after
        // a connection has been reset.
        tokio::time::sleep(RETRY_DELAY).await;

        let connect = async {
            let stream = dev.connect(maestro::UUID).await?;
            let mut client = Client::new(Codec::new().wrap(stream));
            let channel = utils::resolve_channel(&mut client).await?;
            anyhow::Ok((client, channel))
        };

        match tokio::time::timeout(TIMEOUT, connect).await {
            Ok(Ok(connection)) => return Ok(connection),
            Ok(Err(err)) => tracing::debug!("failed to reconnect ({i}/{MAX_TRIES}): {err:#}"),
            Err(_) => tracing::debug!("failed to reconnect ({i}/{MAX_TRIES}): timed out"),
        }
    }

    anyhow::bail!("failed to reconnect")
}

/// Print runtime information whenever it changes.
async fn cmd_monitor_runtime<S, E>(
    dev: &rfcomm::Device,
    client: Client<S>,
    channel: u32,
    json: bool,
) -> Result<()>
where
    S: Sink<RpcPacket>,
    S: Stream<Item = Result<RpcPacket, E>> + Unpin,
    maestro::pwrpc::Error: From<E>,
    maestro::pwrpc::Error: From<S::Error>,
{
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    // Last known state, kept across reconnects.
    let mut state = RuntimeState::new(json);

    eprintln!("Waiting for changes, press Ctrl-C to stop...");

    let task = monitor_runtime(client.handle(), channel, &mut state, ctrl_c.as_mut());
    let mut result = run_to_completion(client, task).await;

    // The buds can reset the connection at any time, e.g., when putting one of
    // them into the case.
    loop {
        match result {
            Err(err) if is_connection_error(&err) => {
                tracing::debug!("connection lost: {err:#}");
                eprintln!("Connection lost, reconnecting...");
            },
            result => return result,
        }

        let (client, channel) = tokio::select! {
            res = reconnect(dev) => res?,
            sig = ctrl_c.as_mut() => return sig.map_err(Into::into),
        };

        eprintln!("Reconnected.");

        let task = monitor_runtime(client.handle(), channel, &mut state, ctrl_c.as_mut());
        result = run_to_completion(client, task).await;
    }
}

async fn monitor_runtime(
    handle: ClientHandle,
    channel: u32,
    state: &mut RuntimeState,
    ctrl_c: Pin<&mut impl Future<Output = std::io::Result<()>>>,
) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);
    let mut settings_service = service.clone();

    let mut runtime_call = service.subscribe_to_runtime_info()?;
    let mut settings_call = settings_service.subscribe_to_settings_changes()?;

    let monitor = async {
        // Not all devices support this, so ignore any errors. If the connection
        // has been lost, we will get another error below.
        match service.read_setting(settings::id::CurrentAncrState).await {
            Ok(anc) => state.update_anc(anc)?,
            Err(err) => tracing::debug!("failed to read ANC state: {err}"),
        }

        let mut runtime = runtime_call.stream();
        let mut settings = settings_call.stream().fuse();

        loop {
            tokio::select! {
                info = runtime.next() => match info {
                    Some(info) => state.update_runtime(&info?)?,
                    None => break,
                },
                Some(event) = settings.next() => {
                    let Ok(event) = event.inspect_err(|err| tracing::debug!("settings changes: {err}")) else {
                        continue;
                    };

                    let Some(settings_rsp::ValueOneof::Value(event)) = event.value_oneof else {
                        continue;
                    };

                    if let Some(SettingValue::CurrentAncrState(anc)) = event.value_oneof.map(Into::into) {
                        state.update_anc(anc)?;
                    }
                },
            }
        }

        Err(maestro::pwrpc::Error::aborted("the buds stopped reporting changes").into())
    };

    tokio::select! {
        res = monitor => res,
        sig = ctrl_c => sig.map_err(Into::into),
    }
}

/// Last reported runtime information, used to only print changes.
struct RuntimeState {
    json: Option<Value>,
    values: Vec<(&'static str, String)>,
}

impl RuntimeState {
    fn new(json: bool) -> Self {
        let state = json!({ "battery": null, "in_case": null, "low_latency_mode": null, "anc": null });

        Self { json: json.then_some(state), values: Vec::new() }
    }

    // Note: When using JSON, always print the full state, so that programs do
    // not have to keep track of it.

    fn update_runtime(&mut self, info: &RuntimeInfo) -> Result<()> {
        // Keep the last values if the respective part is not included.
        if let Some(state) = &mut self.json {
            let last = state.clone();

            if let Some(battery) = &info.battery_info {
                state["battery"] = json::battery(battery);
            }

            if let Some(placement) = &info.placement {
                state["in_case"] = json::in_case(placement);
                state["low_latency_mode"] = json!(placement.low_latency_mode);
            }

            return if *state != last { print_line(state) } else { Ok(()) };
        }

        if let Some(battery) = &info.battery_info {
            self.update("case battery", format_battery(battery.case.as_ref()))?;
            self.update("left bud battery", format_battery(battery.left.as_ref()))?;
            self.update("right bud battery", format_battery(battery.right.as_ref()))?;
        }

        if let Some(placement) = &info.placement {
            let place = |in_case| if in_case { "in case" } else { "out of case" };

            self.update("left bud", place(placement.left_bud_in_case))?;
            self.update("right bud", place(placement.right_bud_in_case))?;
            self.update("low-latency mode", if placement.low_latency_mode { "enabled" } else { "disabled" })?;
        }

        Ok(())
    }

    fn update_anc(&mut self, anc: settings::AncState) -> Result<()> {
        if let Some(state) = &mut self.json {
            let anc = anc.to_json();

            if state["anc"] == anc {
                return Ok(());
            }

            state["anc"] = anc;
            return print_line(state);
        }

        self.update("anc", anc.to_string())
    }

    fn update(&mut self, name: &'static str, value: impl Into<String>) -> Result<()> {
        let value = value.into();

        if self.set(name, &value) {
            print_line(format_args!("{name}: {value}"))?;
        }

        Ok(())
    }

    /// Store the given value. Returns whether it has changed.
    fn set(&mut self, name: &'static str, value: &str) -> bool {
        match self.values.iter_mut().find(|(n, _)| *n == name) {
            Some((_, last)) if last == value => return false,
            Some((_, last)) => *last = value.into(),
            None => self.values.push((name, value.into())),
        }

        true
    }
}

fn format_battery(battery: Option<&DeviceBatteryInfo>) -> String {
    match battery {
        Some(battery) => format!("{}% ({})", battery.level, battery_state_name(battery.state)),
        None => "unknown".into(),
    }
}

/// Print a single line to stdout.
///
/// This is intended to be used with pipes. In contrast to `println!()`, this
/// returns an error if the reading end has been closed, so that we can clean up.
fn print_line(event: impl std::fmt::Display) -> Result<()> {
    writeln!(std::io::stdout(), "{event}")
        .map_err(|err| anyhow::anyhow!("failed to write output: {err}"))
}

/// Detect and print head gestures.
///
/// Note: This handles Ctrl-C by itself, as we always need to end the detection.
async fn cmd_monitor_head_gestures(handle: ClientHandle, channel: u32, json: bool) -> Result<()> {
    const END_TIMEOUT: Duration = Duration::from_secs(2);

    let mut service = HeadGestureService::new(handle, channel);

    let detect = async {
        with_timeout(service.start_detection()).await?;
        let mut call = service.subscribe_to_results()?;

        // Only print events to stdout when using JSON.
        if json {
            eprintln!("Nod or shake your head, press Ctrl-C to stop...");
        } else {
            println!("Nod or shake your head, press Ctrl-C to stop...");
            println!();
        }

        let mut stream = call.stream();
        while let Some(result) = stream.next().await {
            let result = result?;
            tracing::debug!(?result, "received head gesture result");

            if json {
                print_line(json::head_gesture(&result))?;
            } else {
                print_line(format_head_gesture(&result))?;
            }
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

async fn cmd_monitor_mic_mute<S, E>(
    dev: &rfcomm::Device,
    client: Client<S>,
    channel: u32,
    json: bool,
) -> Result<()>
where
    S: Sink<RpcPacket>,
    S: Stream<Item = Result<RpcPacket, E>> + Unpin,
    maestro::pwrpc::Error: From<E>,
    maestro::pwrpc::Error: From<S::Error>,
{
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    // Last known state, kept across reconnects.
    let mut muted = None;

    let task = monitor_mic_mute(client.handle(), channel, json, &mut muted, ctrl_c.as_mut());
    let mut result = run_to_completion(client, task).await;

    // The buds can reset the connection at any time, e.g., when handing off
    // processing between each other. Missing a tap due to that could leave the
    // microphone unmuted unexpectedly, so try to reconnect.
    loop {
        match result {
            Err(err) if is_connection_error(&err) => {
                tracing::debug!("connection lost: {err:#}");
                eprintln!("Connection lost, taps are not reported until reconnected...");
            },
            result => return result,
        }

        let (client, channel) = tokio::select! {
            res = reconnect(dev) => res.context("taps are no longer reported")?,
            sig = ctrl_c.as_mut() => return sig.map_err(Into::into),
        };

        eprintln!("Reconnected.");

        let task = monitor_mic_mute(client.handle(), channel, json, &mut muted, ctrl_c.as_mut());
        result = run_to_completion(client, task).await;
    }
}

async fn monitor_mic_mute(
    handle: ClientHandle,
    channel: u32,
    json: bool,
    muted: &mut Option<bool>,
    ctrl_c: Pin<&mut impl Future<Output = std::io::Result<()>>>,
) -> Result<()> {
    const END_TIMEOUT: Duration = Duration::from_secs(2);

    let state = |call_controllable, muted| {
        StateValue::MicMute(MicMuteState { call_controllable, muted, reason: MicMuteReason::App })
    };

    let mut service = MaestroService::new(handle.clone(), channel);

    let monitor = async {
        let mut service = MaestroService::new(handle, channel);
        let mut events = service.clone();
        let mut call = events.subscribe_to_settings_changes()?;

        if let Some(last) = *muted {
            // The buds keep their state when the connection is lost. If so,
            // use that, as there may have been taps while disconnected.
            let current = service.read_state(state::id::MicMute).await?;

            if current.call_controllable {
                report_mic_mute(json, muted, current.muted)?;
            } else {
                service.write_state(state(true, last)).await?;
            }
        } else {
            let enabled = service.read_setting(settings::id::TapToMute).await
                .map_err(describe_setting_error)?;

            if !enabled {
                eprintln!("Tap to mute is disabled, use 'pbpctrl set tap-to-mute true' to enable it.");
            }

            // The buds only report taps if they know that the call can be
            // muted.
            service.write_state(state(true, false)).await?;
            *muted = Some(false);

            eprintln!("Tap a bud to mute or unmute, press Ctrl-C to stop...");
        }

        let mut stream = call.stream();
        while let Some(event) = stream.next().await {
            let Some(settings_rsp::ValueOneof::TransientState(event)) = event?.value_oneof else {
                continue;
            };

            let Some(StateValue::MicMute(event)) = event.value_oneof.map(Into::into) else {
                continue;
            };

            tracing::debug!(?event, "received microphone mute state");

            if event.call_controllable {
                report_mic_mute(json, muted, event.muted)?;
            } else {
                // Changed by another device, e.g., because a call on a
                // connected phone has ended.
                service.write_state(state(true, muted.unwrap_or(false))).await?;
            }
        }

        Err(maestro::pwrpc::Error::aborted("the buds stopped reporting changes").into())
    };

    let result = tokio::select! {
        res = monitor => res,
        sig = ctrl_c => sig.map_err(Into::into),
    };

    // Always clean up, but prefer reporting any previous error.
    let end = tokio::time::timeout(END_TIMEOUT, service.write_state(state(false, false))).await
        .map_err(|_| anyhow::anyhow!("timed out resetting the microphone mute state"))
        .and_then(|res| res.map_err(Into::into));

    result.and(end)
}

/// Print the microphone mute state if it has changed.
fn report_mic_mute(json: bool, last: &mut Option<bool>, muted: bool) -> Result<()> {
    if *last != Some(muted) {
        if json {
            print_line(json!({ "muted": muted }))?;
        } else {
            print_line(if muted { "muted" } else { "unmuted" })?;
        }
        *last = Some(muted);
    }

    Ok(())
}

fn is_connection_error(err: &anyhow::Error) -> bool {
    use maestro::pwrpc::Error;

    err.chain().any(|cause| cause.is::<std::io::Error>())
        || err.downcast_ref::<Error>()
            .is_some_and(|err| matches!(err.code(), Status::Aborted | Status::Unavailable))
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

async fn cmd_get_setting<T>(handle: ClientHandle, channel: u32, json: bool, name: &str, setting: T) -> Result<()>
where
    T: Setting,
    T::Type: std::fmt::Display + ToJson,
{
    let mut service = MaestroService::new(handle, channel);

    let value = service.read_setting(setting).await.map_err(describe_setting_error)?;

    if json {
        print_line(json!({ name: value.to_json() }))
    } else {
        print_line(value)
    }
}

async fn cmd_set_setting(handle: ClientHandle, channel: u32, setting: SettingValue) -> Result<()> {
    let mut service = MaestroService::new(handle, channel);

    service.write_setting(setting).await.map_err(describe_setting_error)?;
    Ok(())
}

async fn cmd_get_state<T>(handle: ClientHandle, channel: u32, json: bool, name: &str, state: T) -> Result<()>
where
    T: State,
    T::Type: std::fmt::Display + ToJson,
{
    let mut service = MaestroService::new(handle, channel);

    let value = service.read_state(state).await.map_err(describe_setting_error)?;

    if json {
        print_line(json!({ name: value.to_json() }))
    } else {
        print_line(value)
    }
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
    let unsupported = err.code() == Status::Unknown;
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

/// Fail if the given task does not complete in time.
async fn with_timeout<E>(task: impl Future<Output = Result<(), E>>) -> Result<()>
where
    anyhow::Error: From<E>,
{
    tokio::time::timeout(RESPONSE_TIMEOUT, task).await
        .map_err(|_| anyhow::anyhow!("the buds did not respond, try reconnecting them"))??;

    Ok(())
}

/// Run a task that is expected to complete quickly. The task is aborted on
/// Ctrl-C or if the buds do not respond in time.
pub async fn run<S, E, F>(client: Client<S>, task: F) -> Result<()>
where
    S: Sink<RpcPacket>,
    S: Stream<Item = Result<RpcPacket, E>> + Unpin,
    maestro::pwrpc::Error: From<E>,
    maestro::pwrpc::Error: From<S::Error>,
    F: Future<Output=Result<(), anyhow::Error>>,
{
    run_to_completion(client, async {
        tokio::select! {
            res = with_timeout(task) => res,
            sig = tokio::signal::ctrl_c() => {
                sig?;
                tracing::trace!("client termination requested");
                Ok(())
            },
        }
    }).await
}

/// Same as `run()`, but does not abort the task on Ctrl-C and does not have any
/// time limit. The task is expected to handle this by itself.
pub async fn run_to_completion<S, E, F>(mut client: Client<S>, task: F) -> Result<()>
where
    S: Sink<RpcPacket>,
    S: Stream<Item = Result<RpcPacket, E>> + Unpin,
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

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_runtime_state() {
        let mut state = RuntimeState::new(false);

        assert!(state.set("anc", "off"));
        assert!(!state.set("anc", "off"));
        assert!(state.set("left bud", "off"));
        assert!(state.set("anc", "active"));
        assert!(!state.set("anc", "active"));
        assert!(!state.set("left bud", "off"));
    }

    #[tokio::test(start_paused = true)]
    async fn test_timeout() {
        assert!(with_timeout(std::future::ready(anyhow::Ok(()))).await.is_ok());
        assert!(with_timeout(std::future::pending::<Result<()>>()).await.is_err());
    }

    #[test]
    fn test_format_build_timestamp() {
        assert_eq!(format_build_timestamp("1790032283"), "built 2026-09-21 23:11:23 UTC");
        assert_eq!(format_build_timestamp("1234"), "1234");
        assert_eq!(format_build_timestamp("abc"), "abc");
        assert_eq!(format_build_timestamp(""), "");
    }
}
