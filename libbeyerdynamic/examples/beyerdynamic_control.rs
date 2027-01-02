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
//!   eq <gain>...                        store gains for all custom EQ bands in dB and select
//!                                       the custom EQ
//!   eq-preview <gain>...                apply gains for all custom EQ bands in dB without
//!                                       storing them (AMIRON 300, custom EQ must be selected)
//!   eq-backup <file>                    save the stored custom EQ of both buds to a file
//!                                       (AMIRON 300)
//!   eq-restore <file>                   store a custom EQ saved with eq-backup on both buds
//!                                       (AMIRON 300)

mod common;

use std::pin::pin;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use airoha::peq::Stored;
use airoha::race::Target;
use beyerdynamic::Service;
use beyerdynamic::controls::{Action, Gesture, MediaControl, Side, Slot, VoicePrompts};


/// Time limit for completing a command after the connection has been closed.
const CLOSED_TIMEOUT: Duration = Duration::from_secs(1);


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
    let service = Service::new(client.handle()).with_race(race.clone());

    let mut command = pin!(command(&service, &race, &args[1], &args[2..]));

    tokio::select! {
        res = client.run() => {
            // The AMIRON 300 closes the connection after renaming it, which the
            // command is told right away.
            if let Ok(Ok(())) = tokio::time::timeout(CLOSED_TIMEOUT, command).await {
                return Ok(());
            }

            res?;
            bail!("client terminated unexpectedly");
        },
        res = &mut command => res?,
    }

    client.terminate().await?;
    Ok(())
}

async fn command(service: &Service, race: &airoha::race::Handle, command: &str, args: &[String]) -> Result<()> {
    match (command, args) {
        ("name", [name]) => {
            println!("Renaming to '{name}'");
            service.set_name(name).await?;

            if service.name_disconnects().await? {
                println!("The device restarts, connect it again to read its name");
            } else {
                println!("Name: {}", service.name().await?);
            }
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

            service.set_touch_control(slot, action).await?;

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
        ("eq", gains) if !gains.is_empty() => {
            let gains = gains.iter()
                .map(|g| g.parse::<f32>().context("invalid gain"))
                .collect::<Result<Vec<_>>>()?;

            service.set_custom_eq(&gains).await?;

            for band in service.custom_eq().await? {
                println!("{band}");
            }
        },
        ("eq-preview", gains) if !gains.is_empty() => {
            let gains = gains.iter()
                .map(|g| g.parse::<f32>().context("invalid gain"))
                .collect::<Result<Vec<_>>>()?;

            service.preview_custom_eq(&gains).await?;
            println!("Applied {gains:?}");
        },
        ("eq-backup", [file]) => {
            let partner = race.partner().await?.context("partner bud not connected")?;

            let mut out = String::new();
            for (name, target) in [("agent", Target::Agent), ("partner", Target::Relay(partner))] {
                let stored = Stored::read(race, target).await?;
                for (key, data) in stored_entries(&stored) {
                    out.push_str(&format!("{name} {key} {}\n", hex(data)));
                }
            }

            std::fs::write(file, &out)?;
            print!("{out}");
        },
        ("eq-restore", [file]) => {
            let text = std::fs::read_to_string(file)?;

            let mut entries = std::collections::HashMap::new();
            for line in text.lines() {
                let [name, key, data] = line.split(' ').collect::<Vec<_>>()[..] else {
                    bail!("invalid line '{line}'");
                };
                entries.insert((name.to_string(), key.to_string()), unhex(data)?);
            }

            let get = |name: &str, key: &str| {
                entries.get(&(name.to_string(), key.to_string()))
                    .cloned()
                    .with_context(|| format!("missing {name} {key}"))
            };
            let stored = |name: &str| -> Result<Stored> {
                Ok(Stored {
                    ui_data: get(name, "ui_data")?.into(),
                    ui_ext: get(name, "ui_ext")?.into(),
                    rescale: get(name, "rescale")?.into(),
                    coefficients: get(name, "coefficients")?.into(),
                })
            };

            let stored_agent = stored("agent")?;
            if stored_agent != stored("partner")? {
                bail!("backup holds different curves for both buds");
            }

            service.set(beyerdynamic::settings::SettingValue::EqPreset(beyerdynamic::types::EqPreset::Custom)).await?;
            let group = stored_agent.save(race).await?;
            println!("Restored, group {group}");
        },
        _ => bail!("invalid command or arguments"),
    }

    Ok(())
}

fn stored_entries(stored: &Stored) -> [(&'static str, &[u8]); 4] {
    [
        ("ui_data", &stored.ui_data),
        ("ui_ext", &stored.ui_ext),
        ("rescale", &stored.rescale),
        ("coefficients", &stored.coefficients),
    ]
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Result<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        bail!("invalid hex data");
    }

    (0..s.len()).step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).context("invalid hex data"))
        .collect()
}

fn parse<T: Copy>(s: &str, values: &[T], name: fn(&T) -> &'static str) -> Result<T> {
    values.iter()
        .find(|v| name(v) == s)
        .copied()
        .with_context(|| format!("invalid value '{s}'"))
}
