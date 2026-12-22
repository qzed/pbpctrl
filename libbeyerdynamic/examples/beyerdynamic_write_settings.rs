//! Change a setting on a beyerdynamic device and read it back.
//!
//! Usage:
//!   cargo                   run -p beyerdynamic --example beyerdynamic_write_settings -- <bluetooth-device-address> <setting> <value>
//!
//! Settings and values:
//!   anc-mode                off, transparency, anc
//!   anc-level               0 to 5
//!   transparency-level      0 to 5
//!   wind-noise-reduction    on, off
//!   adaptive-anc            on, off
//!   eq-preset               off, custom, bass, smooth, loudness, neutral, speech
//!   auto-off                never, or minutes
//!   voice-assistant         on, off
//!   voice-prompts           on, off
//!   voice-prompt-language   english, german (restarts the AVENTHO 300)
//!   wearing-play-pause      on, off
//!   wearing-calls           on, off
//!   wearing-touch-controls  on, off
//!   low-latency             on, off
//!   led-brightness          dark, moderate, bright
//!   sidetone                on, off
//!   sidetone-level          1 to 5
//!   dolby-atmos             on, off
//!   head-tracking           on, off
//!   ldac                    on, off (restarts the device)

mod common;

use anyhow::{Context, Result, bail};

use beyerdynamic::Service;
use beyerdynamic::settings::{AutoOff, Language, LedBrightness, SettingId, SettingValue};
use beyerdynamic::types::Model;
use beyerdynamic::types::{AncMode, EqPreset};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        bail!("usage: beyerdynamic_write_settings <address> <setting> <value>");
    }

    let id: SettingId = args[1].parse().ok().context("unknown setting")?;
    let value = parse_value(id, &args[2])?;

    let (mut client, race) = common::connect(&args[0]).await?;
    let service = Service::new(client.handle()).with_race(race);

    tokio::select! {
        res = client.run() => {
            res?;
            bail!("client terminated unexpectedly");
        },
        res = write(&service, value) => res?,
    }

    client.terminate().await?;
    Ok(())
}

async fn write(service: &Service, value: SettingValue) -> Result<()> {
    let id = value.id();

    println!("Changing {id} to {value}");
    service.set(value).await?;

    let restarts = id == SettingId::Ldac
        || (id == SettingId::VoicePromptLanguage && service.model().await? == Model::Aventho300);

    if restarts {
        println!("The device restarts now");
        return Ok(());
    }

    // Changes take a moment to apply, and reading the value right away
    // returns the previous one. The service already waits for the ANC mode.
    if id != SettingId::AncMode {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }

    let value = service.get(id).await?;
    println!("Read back: {value}");

    Ok(())
}

fn parse_value(id: SettingId, s: &str) -> Result<SettingValue> {
    let value = match id {
        SettingId::AncMode => SettingValue::AncMode(parse_enum(s, &[AncMode::Off, AncMode::Transparency, AncMode::Anc], AncMode::as_str)?),
        SettingId::AncLevel => SettingValue::AncLevel(s.parse()?),
        SettingId::TransparencyLevel => SettingValue::TransparencyLevel(s.parse()?),
        SettingId::WindNoiseReduction => SettingValue::WindNoiseReduction(parse_bool(s)?),
        SettingId::AdaptiveAnc => SettingValue::AdaptiveAnc(parse_bool(s)?),
        SettingId::EqPreset => {
            let presets = [
                EqPreset::Off, EqPreset::Custom, EqPreset::Bass, EqPreset::Smooth,
                EqPreset::Loudness, EqPreset::Neutral, EqPreset::Speech,
            ];
            SettingValue::EqPreset(parse_enum(s, &presets, EqPreset::as_str)?)
        },
        SettingId::AutoOff => match s {
            "never" => SettingValue::AutoOff(AutoOff::Never),
            s => SettingValue::AutoOff(AutoOff::from_minutes(s.trim_end_matches("min").parse()?)),
        },
        SettingId::VoiceAssistant => SettingValue::VoiceAssistant(parse_bool(s)?),
        SettingId::VoicePrompts => SettingValue::VoicePrompts(parse_bool(s)?),
        SettingId::VoicePromptLanguage => {
            let values = [Language::English, Language::German];
            SettingValue::VoicePromptLanguage(parse_enum(s, &values, Language::as_str)?)
        },
        SettingId::WearingPlayPause => SettingValue::WearingPlayPause(parse_bool(s)?),
        SettingId::WearingCalls => SettingValue::WearingCalls(parse_bool(s)?),
        SettingId::WearingTouchControls => SettingValue::WearingTouchControls(parse_bool(s)?),
        SettingId::LowLatency => SettingValue::LowLatency(parse_bool(s)?),
        SettingId::LedBrightness => {
            let values = [LedBrightness::Dark, LedBrightness::Moderate, LedBrightness::Bright];
            SettingValue::LedBrightness(parse_enum(s, &values, LedBrightness::as_str)?)
        },
        SettingId::Sidetone => SettingValue::Sidetone(parse_bool(s)?),
        SettingId::SidetoneLevel => SettingValue::SidetoneLevel(s.parse()?),
        SettingId::DolbyAtmos => SettingValue::DolbyAtmos(parse_bool(s)?),
        SettingId::HeadTracking => SettingValue::HeadTracking(parse_bool(s)?),
        SettingId::Ldac => SettingValue::Ldac(parse_bool(s)?),
    };

    Ok(value)
}

fn parse_bool(s: &str) -> Result<bool> {
    match s {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => bail!("invalid value '{s}', expected 'on' or 'off'"),
    }
}

fn parse_enum<T: Copy>(s: &str, values: &[T], name: fn(&T) -> &'static str) -> Result<T> {
    values.iter()
        .find(|v| name(v) == s)
        .copied()
        .with_context(|| format!("invalid value '{s}'"))
}
