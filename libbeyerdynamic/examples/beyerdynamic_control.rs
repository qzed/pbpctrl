//! Change the name, voice prompts, or touch controls of a beyerdynamic device,
//! or control media playback.
//!
//! Usage:
//!   cargo run -p beyerdynamic --example beyerdynamic_control -- <bluetooth-device-address> <command> [args...]
//!
//! Commands:
//!   name <name>                         rename the device (restarts the AMIRON 300)
//!   voice-prompt <type> <on|off>        enable or disable a voice prompt type, e.g. anc-on
//!   touch <side> <gesture> <action>     change a touch control (AMIRON 300), e.g. right long-press volume-up
//!   media <play-pause|next|previous>    control media playback
//!   eq <band> <gain>                    set the gain of a custom EQ band in dB (AVENTHO 300)
//!   eq-preview <gain>...                apply gains for all custom EQ bands in dB without
//!                                       storing them (AMIRON 300, custom EQ must be selected)

mod common;

use anyhow::{Context, Result, bail};

use beyerdynamic::Service;
use beyerdynamic::controls::{Action, Gesture, MediaControl, Side, Slot, VoicePrompts};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        bail!("usage: beyerdynamic_control <address> <command> [args...]");
    }

    let (mut client, race) = common::connect(&args[0]).await?;
    let service = Service::new(client.handle()).with_race(race);

    tokio::select! {
        res = client.run() => {
            res?;
            bail!("client terminated unexpectedly");
        },
        res = command(&service, &args[1], &args[2..]) => res?,
    }

    client.terminate().await?;
    Ok(())
}

async fn command(service: &Service, command: &str, args: &[String]) -> Result<()> {
    match (command, args) {
        ("name", [name]) => {
            println!("Renaming to '{name}'");
            service.set_name(name).await?;
            println!("Name: {}", service.name().await?);
        },
        ("voice-prompt", [name, state]) => {
            let model = service.model().await?;

            let ty = (0..0x40)
                .find(|ty| VoicePrompts::name(model, *ty) == Some(name.as_str()))
                .with_context(|| format!("unknown voice prompt type '{name}' for {model}"))?;

            let enabled = match state.as_str() {
                "on" => true,
                "off" => false,
                _ => bail!("invalid state '{state}', expected 'on' or 'off'"),
            };

            service.set_voice_prompt(ty, enabled).await?;

            let enabled = service.voice_prompts().await?.get(ty);
            println!("{name}: {}", match enabled {
                Some(true) => "on",
                Some(false) => "off",
                None => "not available",
            });
        },
        ("touch", [side, gesture, action]) => {
            let side = parse(side, &[Side::Left, Side::Right], Side::as_str)?;
            let gesture = parse(gesture, &(0..7).map(Gesture::from).collect::<Vec<_>>(), Gesture::as_str)?;
            let action = parse(action, &Action::ALL, Action::as_str)?;
            let slot = Slot::new(side, gesture);

            let model = service.model().await?;
            if !gesture.offered_actions(model).contains(&action) {
                println!("Warning: the app does not offer {action} for {gesture} on the {model}");
            }

            let mut controls = service.touch_controls().await?;
            if !controls.set(slot, action) {
                bail!("the device does not have {slot}");
            }

            service.set_touch_controls(&controls).await?;

            let action = service.touch_controls().await?.get(slot);
            println!("{slot}: {}", action.map(|a| a.to_string()).unwrap_or_default());
        },
        ("media", [control]) => {
            let control = match control.as_str() {
                "play-pause" => MediaControl::PlayPause,
                "next" => MediaControl::NextTrack,
                "previous" => MediaControl::PreviousTrack,
                _ => bail!("invalid media control '{control}'"),
            };

            service.media_control(control).await?;
        },
        ("eq", [band, gain]) => {
            let band: u8 = band.parse().context("invalid band")?;
            let gain: f32 = gain.parse().context("invalid gain")?;

            service.set_custom_eq_gain(band, gain).await?;

            let bands = service.custom_eq().await?;
            let band = bands.get(band as usize).context("no such band")?;
            println!("{band}");
        },
        ("eq-preview", gains) if !gains.is_empty() => {
            let gains = gains.iter()
                .map(|g| g.parse::<f32>().context("invalid gain"))
                .collect::<Result<Vec<_>>>()?;

            service.preview_custom_eq(&gains).await?;
            println!("Applied {gains:?}");
        },
        _ => bail!("invalid command or arguments"),
    }

    Ok(())
}

fn parse<T: Copy>(s: &str, values: &[T], name: fn(&T) -> &'static str) -> Result<T> {
    values.iter()
        .find(|v| name(v) == s)
        .copied()
        .with_context(|| format!("invalid value '{s}'"))
}
