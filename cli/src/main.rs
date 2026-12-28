mod cli;
mod output;

use std::future::Future;
use std::mem::MaybeUninit;
use std::pin::pin;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use futures::StreamExt;
use serde_json::{json, Map, Value as Json};
use tokio::signal::unix::SignalKind;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use headphones::{
    known, ActionId, Battery, CancellationToken, Connection, Description, Device, Driver, Error, FieldInfo,
    Found, GroupId, Info, Model, MonitorId, Prominence, PropertyId, PropertyInfo, Record, Registry, Snapshot, Store,
    Value, ValueKind,
};

use cli::{Args, Command, SourceCommand, TestCommand};
use output::{print_line, print_note};


/// Time limit for connecting to a device.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Time limit for completing a task after the connection has been closed.
const CLOSED_TIMEOUT: Duration = Duration::from_secs(1);

/// Time limit for connecting again to restore a device.
const RECOVER_TIMEOUT: Duration = Duration::from_secs(60);

/// Time limit for completing what the device is still doing when interrupted.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);


fn main() -> ExitCode {
    // Print log messages to stderr, so that the output can be used with pipes.
    let filter = std::env::var("RUST_LOG").ok()
        .and_then(|filter| filter.parse().ok())
        .unwrap_or_else(|| Targets::new().with_default(LevelFilter::INFO));

    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr).log_internal_errors(false))
        .with(filter)
        .init();

    let args = Args::parse();
    let json = args.json;

    let Err(err) = rfcomm::run(move || run(args)) else {
        return ExitCode::SUCCESS;
    };

    // Fall back to stderr if we cannot write to stdout.
    if !json || print_line(output::error(&err)).is_err() {
        print_note(format_args!("Error: {err:#}"));
    }

    ExitCode::FAILURE
}

async fn run(args: Args) -> Result<()> {
    let stop = CancellationToken::new();
    let interrupted = async {
        tokio::select! {
            () = signalled(SignalKind::interrupt()) => {},
            () = signalled(SignalKind::terminate()) => {},
            () = signalled(SignalKind::hangup()) => {},
        }
        stop.cancel();

        // May take a moment, e.g. to restore the normal operation of the
        // device. The other signals may be sent twice when stopping this once,
        // e.g. by timeout, so they do not quit right away.
        print_note("Stopping, press Ctrl-C again to quit right away...");
        signalled(SignalKind::interrupt()).await;
    };

    // Stop properly instead of being terminated. On macOS, the latter may
    // block the connection for all programs until the device disconnects.
    tokio::select! {
        res = command(args, stop.clone()) => res,
        () = interrupted => anyhow::bail!("interrupted"),
    }
}

/// Wait for a signal. Never completes if it is ignored, e.g. for SIGHUP as this
/// has been started with nohup, or if that is not possible.
async fn signalled(kind: SignalKind) {
    if !is_ignored(kind) {
        match tokio::signal::unix::signal(kind) {
            Ok(mut signal) => if signal.recv().await.is_some() { return },
            Err(err) => tracing::debug!(?kind, "failed to listen for a signal: {err}"),
        }
    }

    std::future::pending().await
}

/// Whether this process has been set up to ignore a signal.
fn is_ignored(kind: SignalKind) -> bool {
    let mut action = MaybeUninit::<libc::sigaction>::zeroed();

    // SAFETY: Only reads the current action, which has been initialized if this
    // succeeds.
    unsafe {
        libc::sigaction(kind.as_raw_value(), std::ptr::null(), action.as_mut_ptr()) == 0
            && action.assume_init().sa_sigaction == libc::SIG_IGN
    }
}

async fn command(args: Args, stop: CancellationToken) -> Result<()> {
    let json = args.json;
    let registry = Registry::with_builtin();

    let found = unless_stopped(&stop, async {
        let session = rfcomm::Session::new().await?;

        if let Command::Devices = args.command {
            cmd_devices(&session, &registry, json).await?;
            return Ok(None);
        }
        find_device(&session, &registry, args.device).await.map(Some)
    });

    let Some(found) = found.await? else { return Ok(()) };
    let ctx = Ctx { found, json, stop };

    match args.command {
        Command::Monitor { id, params, all } => match Watch::new(&id, params.clone(), all)? {
            Some(watch) => cmd_monitor_changes(&ctx, watch).await,
            None => {
                anyhow::ensure!(!all, "--all is only for settings, status, and changes");
                cmd_monitor(&ctx, &id, &params).await
            },
        },
        command => {
            let mut recovery = None;
            let result = execute(&ctx, &mut recovery, command).await;

            if let (Err(err), Some(recovery)) = (&result, recovery) && is_unreachable(err) {
                recover(&ctx, &recovery).await;
            }
            result
        },
    }
}

/// Run a task until it has completed or is interrupted.
async fn unless_stopped<T>(stop: &CancellationToken, task: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::select! {
        res = task => res,
        () = stop.cancelled() => anyhow::bail!("interrupted"),
    }
}

/// Connect to the device and run a command. Sets `recovery` to the action that
/// restores the normal operation of the device while it is changed.
async fn execute(ctx: &Ctx, recovery: &mut Option<ActionId>, command: Command) -> Result<()> {
    let (device, mut driver) = connect(ctx).await?;

    // Actions take care of being interrupted.
    let is_action = matches!(
        command,
        Command::Run { .. } | Command::Test { .. } | Command::Source { command: SourceCommand::Take },
    );
    let command = execute_on(ctx, &device, recovery, command);

    let task = async {
        if is_action { command.await } else { unless_stopped(&ctx.stop, command).await }
    };

    drive(&mut driver, finish(&device, task)).await
}

/// Run a task using the device, and then wait until the device has completed
/// what it is still doing, also if the task has failed or been interrupted:
/// Settings are changed completely, and the normal operation of the device is
/// restored after monitoring.
async fn finish<T>(device: &Device, task: impl Future<Output = Result<T>>) -> Result<T> {
    let result = task.await;
    let _ = tokio::time::timeout(STOP_TIMEOUT, device.shut_down()).await;
    result
}

/// Run a command on a connected device, see [`execute`].
async fn execute_on(ctx: &Ctx, device: &Device, recovery: &mut Option<ActionId>, command: Command) -> Result<()> {
    match command {
        Command::Info => cmd_info(ctx, device).await,
        Command::Battery => cmd_battery(ctx, device).await,
        Command::Settings { group, all } => cmd_properties(ctx, device, Kind::Settings, group, all).await,
        Command::Status { group, all } => cmd_properties(ctx, device, Kind::States, group, all).await,
        Command::Hearing => {
            let description = device.describe().await?;
            anyhow::ensure!(description.group(&known::group::HEARING).is_some(), Error::Unsupported);
            cmd_properties(ctx, device, Kind::States, Some(known::group::HEARING.to_string()), true).await
        },
        Command::Describe { id } => cmd_describe(ctx, device, &id).await,
        Command::Get { ids } => cmd_get(ctx, device, &ids).await,
        Command::Set { id, value, force } => cmd_set(device, &id, &value, force).await,
        Command::Cycle { id, reverse } => cmd_cycle(ctx, device, &id, reverse).await,
        Command::Eq { presets: true, .. } => cmd_eq_presets(ctx, device).await,
        Command::Eq { gains, preview, .. } => cmd_eq(ctx, device, &gains, preview).await,
        Command::Actions { all } => cmd_actions(ctx, device, all).await,
        Command::Run { id, params } => cmd_run(ctx, device, recovery, id.parse()?, &params).await,
        Command::Source { command: SourceCommand::Show } => cmd_source_show(ctx, device).await,
        Command::Source { command: SourceCommand::Take } => {
            cmd_run(ctx, device, recovery, known::action::TAKE_AUDIO, &[]).await
        },
        Command::Test { command: TestCommand::EartipFit { no_sound } } => {
            let sound = format!("{}={}", known::param::SOUND, if no_sound { "off" } else { "on" });
            cmd_run(ctx, device, recovery, known::action::EARTIP_FIT_TEST, &[sound]).await
        },
        Command::Devices | Command::Monitor { .. } => unreachable!("handled before connecting"),
    }
}


/// What every command needs.
struct Ctx {
    found: Found,
    json: bool,

    /// Cancelled on Ctrl-C, or if asked to stop otherwise, see [`signalled`].
    stop: CancellationToken,
}

/// Run a task using a device while keeping its connection running. Fails
/// with [`Error::ConnectionLost`] if the connection is closed first, unless the
/// task succeeds nevertheless, e.g. as the device restarts after renaming it.
/// Can be called again, also after the connection has been closed.
async fn drive<T>(driver: &mut Driver, task: impl Future<Output = Result<T>>) -> Result<T> {
    let mut task = pin!(task);

    let err = tokio::select! {
        res = &mut *driver => match res {
            Ok(()) => Error::ConnectionLost(None),
            Err(err) if err.is_connection_lost() => err,
            Err(err) => Error::connection_lost(err),
        },
        res = &mut task => return res,
    };

    // It has completed, and must not be polled any more.
    *driver = Box::pin(std::future::ready(Ok(())));

    // It is told right away that the connection has been lost.
    match tokio::time::timeout(CLOSED_TIMEOUT, task).await {
        Ok(Ok(value)) => Ok(value),
        _ => Err(err.into()),
    }
}

/// Whether the error means that the connection has been lost.
fn is_connection_lost(err: &anyhow::Error) -> bool {
    errors(err).any(Error::is_connection_lost)
}

/// Whether the error means that the device could not be reached.
fn is_unreachable(err: &anyhow::Error) -> bool {
    errors(err).any(Error::is_unreachable)
}

fn errors(err: &anyhow::Error) -> impl Iterator<Item = &Error> {
    err.chain().filter_map(|e| e.downcast_ref())
}

/// The supported device with the given address, or the first connected one.
async fn find_device(session: &rfcomm::Session, registry: &Registry, address: Option<rfcomm::Address>) -> Result<Found> {
    match address {
        Some(address) => {
            tracing::debug!("using provided address: {address}");
            Ok(registry.find(session.device(address)?).await?)
        },
        None => {
            tracing::debug!("no device specified, searching for a supported one");
            registry.discover(session).await?
                .into_iter()
                .find(|found| found.info.connected)
                .context("no connected supported device found, pair and connect it first")
        },
    }
}

async fn connect(ctx: &Ctx) -> Result<Connection> {
    let connect = async {
        tokio::time::timeout(CONNECT_TIMEOUT, ctx.found.connect()).await
            .unwrap_or_else(|_| Err(match ctx.found.info.connected {
                true => Error::not_accepted(rfcomm::Error::Timeout),
                false => Error::bluetooth(rfcomm::Error::Timeout),
            }))
            .context("failed to connect to the device")
    };

    unless_stopped(&ctx.stop, connect).await
}

/// Restore the normal operation of the device with the given action if it could
/// not be reached for that before, e.g. as the connection has been lost during
/// a test.
async fn recover(ctx: &Ctx, action: &ActionId) {
    print_note("The device could not be reached, reconnecting to restore it...");

    let task = async {
        let (device, mut driver) = tokio::time::timeout(RECOVER_TIMEOUT, ctx.found.reconnect()).await
            .map_err(|_| anyhow::anyhow!("timed out reconnecting to the device"))??;

        let task = async { Ok(device.run(action, Record::new(), CancellationToken::new()).await?) };
        drive(&mut driver, task).await
    };

    match task.await {
        Ok(_) => print_note("Restored the device."),
        Err(err) => print_note(format_args!("Failed to restore the device: {err:#}")),
    }
}


async fn cmd_devices(session: &rfcomm::Session, registry: &Registry, json: bool) -> Result<()> {
    let found = registry.discover(session).await?;

    if json {
        let devices: Vec<_> = found.iter()
            .map(|f| json!({
                "address": f.address().to_string(),
                "name": f.name(),
                "backend": f.backend.id(),
                "connected": f.info.connected,
            }))
            .collect();

        return print_line(Json::Array(devices));
    }

    if found.is_empty() {
        print_note("No supported devices paired.");
    }

    for f in &found {
        let state = if f.info.connected { "connected" } else { "paired" };
        print_line(format!("{}  {:<12}  {state:<9}  {}", f.address(), f.backend.id(), f.name().unwrap_or("")))?;
    }

    Ok(())
}

async fn cmd_info(ctx: &Ctx, device: &Device) -> Result<()> {
    let description = device.describe().await?;

    let name = match description.property(&known::property::NAME) {
        Some(property) if property.access.read => Some(device.get(&property.id).await?),
        _ => None,
    };

    let details = if description.details.is_empty() {
        Record::new()
    } else {
        device.details().await?
    };

    let (model, known) = match &description.model {
        Model::Known(model) => (model, true),
        Model::Unknown(model) => (model, false),
    };

    if ctx.json {
        return print_line(json!({
            "address": ctx.found.address().to_string(),
            "backend": device.backend(),
            "vendor": description.vendor,
            "model": model,
            "known_model": known,
            "form_factor": description.form_factor,
            "name": name.map(|name| name.to_string()),
            "details": output::record(&description.details, &details),
        }));
    }

    let model = if known { model.clone() } else { format!("unknown ({model})") };
    let mut lines = vec![
        ("Vendor".to_string(), description.vendor.clone()),
        ("Model".to_string(), model),
        ("Address".to_string(), ctx.found.address().to_string()),
    ];

    if let Some(name) = name {
        lines.push(("Name".into(), name.to_string()));
    }

    print_labelled(&lines)?;

    // Details by group, in the order of the description, then those without
    // one.
    let groups = description.groups.iter()
        .map(|g| (Some(&g.id), g.label.as_str()))
        .chain([(None, "Other")]);

    for (id, label) in groups {
        let lines: Vec<_> = description.details.iter()
            .filter(|field| field.info.group.as_ref() == id)
            .filter_map(|field| Some((field.info.title(), field.kind.label(details.get(&field.id)?))))
            .collect();

        if !lines.is_empty() {
            print_line("")?;
            print_line(label)?;
            print_labelled_indented(&lines, "  ")?;
        }
    }

    Ok(())
}

async fn cmd_battery(ctx: &Ctx, device: &Device) -> Result<()> {
    let battery = device.battery().await?;

    if ctx.json {
        return print_line(output::battery(&battery));
    }

    let lines: Vec<_> = battery.levels.iter()
        .map(|level| (level.part.label().to_string(), output::battery_level(level)))
        .collect();

    print_labelled(&lines)
}


/// Which properties to list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Settings,
    States,
}

/// The group with the given ID, if the device has it.
fn parse_group(description: &Description, group: Option<&str>) -> Result<Option<GroupId>> {
    let Some(group) = group else {
        return Ok(None);
    };

    let id: GroupId = group.parse()?;
    if description.group(&id).is_none() {
        let groups: Vec<_> = description.groups.iter().map(|g| g.id.as_str()).collect();
        anyhow::bail!("unknown group {id}, the device has: {}", groups.join(", "));
    }

    Ok(Some(id))
}

async fn cmd_properties(ctx: &Ctx, device: &Device, kind: Kind, group: Option<String>, all: bool) -> Result<()> {
    let description = device.describe().await?;

    let group = parse_group(&description, group.as_deref())?;

    let properties: Vec<_> = description.properties.iter()
        .filter(|p| p.is_setting() == (kind == Kind::Settings))
        .filter(|p| all || p.info.prominence < Prominence::Internal)
        .filter(|p| group.is_none() || p.info.group == group)
        .collect();

    let readable: Vec<_> = properties.iter().filter(|p| p.access.read).map(|p| p.id.clone()).collect();
    let mut values = device.get_many(&readable).await?.into_iter();

    let values: Vec<_> = properties.iter()
        .map(|p| p.access.read.then(|| values.next().unwrap_or(Err(Error::Unavailable))))
        .collect();

    // Battery levels are part of the state, if not asking for a group. They
    // also tell whether some settings can be changed.
    let show_battery = kind == Kind::States && group.is_none();
    let requires_battery = !ctx.json && properties.iter()
        .any(|p| p.writable_when.as_ref().is_some_and(|r| r.condition.depends_on_battery()));

    let battery = if show_battery || requires_battery {
        Error::if_known(device.battery().await)?
    } else {
        None
    };

    if ctx.json {
        let values = properties.iter().zip(&values)
            .map(|(p, v)| {
                let v = match v {
                    Some(Ok(v)) => output::value(&p.kind, v),
                    _ => Json::Null,
                };
                (p.id.to_string(), v)
            })
            .collect::<Map<_, _>>();

        let out = match kind {
            Kind::Settings => Json::Object(values),
            Kind::States => json!({
                "battery": battery.as_ref().map(output::battery),
                "values": values,
            }),
        };

        return print_line(out);
    }

    let mut sections = Vec::new();

    if show_battery && let Some(battery) = &battery {
        let rows = battery.levels.iter()
            .map(|level| (level.part.label().to_string(), output::battery_level(level), String::new()))
            .collect();

        sections.push(("Battery", rows));
    }

    // Groups in the order of the description, then properties without one.
    let groups = description.groups.iter()
        .map(|g| (Some(&g.id), g.label.as_str()))
        .chain([(None, "Other")]);

    for (id, label) in groups {
        let rows: Vec<_> = properties.iter().zip(&values)
            .filter(|(p, _)| p.info.group.as_ref() == id)
            .map(|(property, value)| {
                let value = match value {
                    Some(Ok(value)) => output::show(&property.kind, value),
                    Some(Err(Error::Unsupported | Error::Unavailable)) => "unavailable".into(),
                    Some(Err(err)) => format!("error: {err}"),
                    None => "reported only".into(),
                };

                let mut offered = if property.access.write { output::offered(&property.kind) } else { String::new() };

                // Whether it can be changed right now, if the value it
                // depends on has been read.
                let current = |id: &PropertyId| {
                    properties.iter().zip(&values)
                        .find(|(p, _)| p.id == *id)
                        .and_then(|(_, v)| v.as_ref()?.as_ref().ok().cloned())
                };

                if let Some(reason) = property.blocked_by(&current, battery.as_ref()) {
                    offered = format!("{offered} (blocked: {reason})");
                }

                (property.id.to_string(), value, offered)
            })
            .collect();

        if !rows.is_empty() {
            sections.push((label, rows));
        }
    }

    // Same columns in all sections, wide enough for all IDs and short
    // values. Long values, e.g. names, overflow.
    const MAX_VALUE_WIDTH: usize = 24;

    let rows = sections.iter().flat_map(|(_, rows)| rows);
    let id_width = rows.clone().map(|(id, _, _)| id.chars().count()).max().unwrap_or(0).max(28);
    let value_width = rows
        .map(|(_, value, _)| value.chars().count())
        .filter(|width| *width <= MAX_VALUE_WIDTH)
        .max().unwrap_or(0).max(16);

    for (i, (label, rows)) in sections.iter().enumerate() {
        if i > 0 {
            print_line("")?;
        }

        print_line(label)?;
        for (id, value, offered) in rows {
            print_line(format!("  {id:<id_width$} {value:<value_width$} {offered}").trim_end())?;
        }
    }

    Ok(())
}

async fn cmd_describe(ctx: &Ctx, device: &Device, id: &str) -> Result<()> {
    let description = device.describe().await?;

    let property = id.parse::<PropertyId>().ok().and_then(|id| description.property(&id).cloned());
    let action = id.parse::<ActionId>().ok().and_then(|id| description.action(&id).cloned());
    let monitor = id.parse::<MonitorId>().ok().and_then(|id| description.monitor(&id).cloned());

    if property.is_none() && action.is_none() && monitor.is_none()
        && let Some(monitor) = cli_monitors(&description).find(|m| m.id == id)
    {
        return describe_cli_monitor(ctx, monitor);
    }

    if ctx.json {
        let (kind, mut out) = if let Some(property) = &property {
            ("property", serde_json::to_value(property)?)
        } else if let Some(action) = &action {
            ("action", serde_json::to_value(action)?)
        } else if let Some(monitor) = &monitor {
            ("monitor", serde_json::to_value(monitor)?)
        } else {
            anyhow::bail!("unknown setting, value, action, or monitor: {id}");
        };

        out["type"] = json!(kind);
        return print_line(out);
    }

    // Where and when to show it.
    let shown = |info: &Info| {
        let group = info.group.as_ref().map(|id| {
            description.group(id).map(|g| g.label.clone()).unwrap_or_else(|| id.to_string())
        });

        let relevant = info.relevant_when.as_ref().map(|c| output::condition(&description, c));
        let internal = (info.prominence == Prominence::Internal).then(|| "advanced, e.g. for debugging".into());

        [("Group", group), ("Relevant", relevant), ("Note", internal)].into_iter()
            .filter_map(|(label, value)| Some((label.to_string(), value?)))
            .collect::<Vec<_>>()
    };

    let mut lines = Vec::new();

    let info = if let Some(property) = &property {
        let kind = if property.is_setting() { "setting" } else { "value" };
        lines.push(("Type".to_string(), kind.to_string()));
        lines.extend(shown(&property.info));
        lines.push(("Access".into(), output::access(property)));
        lines.push(("Values".into(), output::offered(&property.kind)));

        if let Some(required) = &property.writable_when {
            let when = output::condition(&description, &required.condition);
            lines.push(("Writable".into(), format!("{when}. {}", required.reason)));
        }

        if let Some(interruption) = property.interruption {
            lines.push(("Note".into(), output::interruption(interruption).into()));
        }
        if !property.affects.is_empty() {
            let ids: Vec<_> = property.affects.iter().map(|id| id.as_str()).collect();
            lines.push(("Note".into(), format!("changing it may also change {}", ids.join(", "))));
        }

        &property.info
    } else if let Some(action) = &action {
        lines.push(("Type".into(), "action".into()));
        lines.extend(shown(&action.info));
        lines.extend(fields("Parameter", &action.params));
        lines.extend(fields("Result", &action.result));

        if action.duration.is_some() {
            lines.push(("Note".into(), "runs until done or stopped via Ctrl-C".into()));
        }

        &action.info
    } else if let Some(monitor) = &monitor {
        lines.push(("Type".into(), "monitor".into()));
        lines.extend(shown(&monitor.info));
        lines.extend(fields("Parameter", &monitor.params));
        lines.extend(fields("Field", &monitor.fields));

        &monitor.info
    } else {
        anyhow::bail!("unknown setting, value, action, or monitor: {id}");
    };

    print_line(format!("{id}: {}", info.title()))?;
    if let Some(text) = &info.description {
        print_line(format!("  {text}"))?;
    }
    print_line("")?;
    print_labelled(&lines)?;

    // Choices with their labels and descriptions.
    if let Some(ValueKind::Choice(choices) | ValueKind::Flags { choices, .. }) = property.as_ref().map(|p| &p.kind) {
        print_line("")?;
        let width = choices.iter().map(|c| c.name.as_str().len()).max().unwrap_or(0);
        for choice in choices {
            let text = choice.description.as_ref().map(|d| format!(": {d}")).unwrap_or_default();
            let read_only = if choice.read_only { " (reported only, cannot be set)" } else { "" };
            print_line(format!("  {:<width$}  {}{text}{read_only}", choice.name.as_str(), choice.label))?;
        }
    }

    Ok(())
}

/// Lines describing fields, e.g. the parameters of an action.
fn fields(kind: &str, fields: &[FieldInfo]) -> Vec<(String, String)> {
    fields.iter()
        .map(|field| {
            let default = field.default.as_ref()
                .map(|v| format!(", default: {}", field.kind.format(v)))
                .unwrap_or_default();

            let offered = output::offered(&field.kind);
            (kind.to_string(), format!("{} ({}): {offered}{default}", field.id, field.info.label))
        })
        .collect()
}

async fn cmd_get(ctx: &Ctx, device: &Device, ids: &[String]) -> Result<()> {
    let description = device.describe().await?;

    let ids = ids.iter().map(|id| id.parse()).collect::<Result<Vec<PropertyId>, _>>()?;
    let values = device.get_many(&ids).await?;

    let mut out = Map::new();
    let mut lines = Vec::new();

    for (id, value) in ids.iter().zip(values) {
        // With several values, show the ones not available right now as such
        // instead of failing, e.g. the volume while nothing is played.
        let value = match value {
            Err(Error::Unavailable) if ids.len() > 1 => None,
            value => Some(value.with_context(|| format!("failed to read {id}"))?),
        };

        let property = description.property(id).expect("value was read");

        match value {
            Some(value) => {
                out.insert(id.to_string(), output::value(&property.kind, &value));
                lines.push((id.to_string(), output::show(&property.kind, &value)));
            },
            None => {
                out.insert(id.to_string(), Json::Null);
                lines.push((id.to_string(), "unavailable".into()));
            },
        }
    }

    if ctx.json {
        return print_line(Json::Object(out));
    }

    match lines.as_slice() {
        [(_, value)] => print_line(value),
        lines => {
            for (id, value) in lines {
                print_line(format!("{id}: {value}"))?;
            }
            Ok(())
        },
    }
}

async fn cmd_set(device: &Device, id: &str, value: &str, force: bool) -> Result<()> {
    let id: PropertyId = id.parse()?;
    let property = device.property(&id).await?;

    let invalid = || anyhow::anyhow!(
        "invalid value '{value}' for {id}, expected {}", output::offered(&property.kind),
    );

    let value = property.kind.parse(value).map_err(|_| invalid())?;

    let result = if force {
        device.set_unchecked(&id, value).await
    } else {
        device.set(&id, value).await
    };

    match result {
        Err(Error::InvalidValue) => return Err(invalid()),
        result => result?,
    }

    print_interruption(&property);
    Ok(())
}

/// Tell what happens after changing a setting, if there is anything.
fn print_interruption(property: &PropertyInfo) {
    if let Some(interruption) = property.interruption {
        print_note(output::interruption(interruption));
    }
}

async fn cmd_cycle(ctx: &Ctx, device: &Device, id: &str, reverse: bool) -> Result<()> {
    let id: PropertyId = id.parse()?;
    let property = device.property(&id).await?;
    let current = device.get(&id).await?;

    let next = match (&property.kind, &current) {
        (ValueKind::Switch | ValueKind::Bool, Value::Bool(on)) => Value::Bool(!on),
        (ValueKind::Choice(choices), Value::Choice(number)) => {
            // Some may only be reported by the device.
            let choices: Vec<_> = choices.iter().filter(|c| !c.read_only).collect();
            let n = choices.len();
            anyhow::ensure!(n > 0, "{id} has no choices");

            let next = match choices.iter().position(|c| c.number == *number) {
                Some(i) if reverse => (i + n - 1) % n,
                Some(i) => (i + 1) % n,
                None => 0,
            };
            Value::Choice(choices[next].number)
        },
        _ => anyhow::bail!("{id} is no switch or choice, use \"set\" instead"),
    };

    device.set(&id, next.clone()).await?;
    print_interruption(&property);

    if ctx.json {
        print_line(json!({ id.to_string(): output::value(&property.kind, &next) }))
    } else {
        print_line(output::show(&property.kind, &next))
    }
}

async fn cmd_eq(ctx: &Ctx, device: &Device, gains: &[f32], preview: bool) -> Result<()> {
    let description = device.describe().await?;
    let property = description.property(&known::property::CUSTOM_EQ).context("the device has no custom EQ")?;

    let ValueKind::Gains { bands, min, max, step, .. } = &property.kind else {
        anyhow::bail!("unexpected type of {}", property.id);
    };

    if !gains.is_empty() {
        let value = Value::Gains(gains.to_vec());

        if !property.kind.accepts(&value) {
            let step = step.map(|s| format!(" in steps of {s}")).unwrap_or_default();
            anyhow::bail!("expected {} gains from {min} to {max} dB{step}", bands.len());
        }

        if preview {
            anyhow::ensure!(property.access.preview, "the device cannot apply gains without storing them");
            device.preview(&property.id, value).await?;
        } else {
            device.set(&property.id, value).await?;
        }

        return Ok(());
    }

    let Value::Gains(current) = device.get(&property.id).await? else {
        anyhow::bail!("unexpected value of {}", property.id);
    };

    // The preset, and whether it is the custom EQ, if it can be read.
    let preset = match description.property(&known::property::EQ_PRESET) {
        Some(preset) if preset.access.read => {
            let value = device.get(&preset.id).await?;
            let custom = preset.kind.choice_named(&known::choice::CUSTOM).map(|c| Value::Choice(c.number));
            Some((preset, preset.format(&value), custom == Some(value)))
        },
        _ => None,
    };

    if ctx.json {
        let bands: Vec<_> = bands.iter().zip(&current)
            .map(|(band, gain)| json!({ "label": band.label, "frequency": band.frequency, "gain": gain }))
            .collect();

        return print_line(json!({
            "bands": bands,
            "min": min,
            "max": max,
            "step": step,
            "preset": preset.map(|(_, name, _)| name),
        }));
    }

    for (band, gain) in bands.iter().zip(&current) {
        print_line(format!("{:<14} {gain:+.1} dB", band.label))?;
    }

    // On some devices, presets replace the custom EQ, and are what it shows.
    if let Some((preset, name, false)) = preset {
        if preset.affects.contains(&property.id) {
            print_note(format_args!("These are the gains of the preset {name}."));
        } else {
            print_note(format_args!("Note: the custom EQ only applies while {} is {}.", preset.id, known::choice::CUSTOM));
        }
    }

    Ok(())
}

async fn cmd_eq_presets(ctx: &Ctx, device: &Device) -> Result<()> {
    let description = device.describe().await?;
    let property = description.property(&known::property::CUSTOM_EQ).context("the device has no custom EQ")?;

    let ValueKind::Gains { bands, presets, .. } = &property.kind else {
        anyhow::bail!("unexpected type of {}", property.id);
    };

    if ctx.json {
        let bands: Vec<_> = bands.iter()
            .map(|band| json!({ "label": band.label, "frequency": band.frequency }))
            .collect();
        let presets: serde_json::Map<_, _> = presets.iter()
            .map(|curve| (curve.preset.to_string(), json!(curve.gains)))
            .collect();

        return print_line(json!({ "bands": bands, "presets": presets }));
    }

    anyhow::ensure!(!presets.is_empty(), "the gains of the presets of this device are not known");

    print_line(output::eq_presets(bands, presets))
}

async fn cmd_actions(ctx: &Ctx, device: &Device, all: bool) -> Result<()> {
    let description = device.describe().await?;

    let is_shown = |info: &Info| all || info.prominence < Prominence::Internal;
    let actions: Vec<_> = description.actions.iter().filter(|a| is_shown(&a.info)).collect();
    let monitors: Vec<_> = description.monitors.iter().filter(|m| is_shown(&m.info)).collect();

    if ctx.json {
        return print_line(json!({
            "actions": actions,
            "monitors": monitors,
        }));
    }

    if actions.is_empty() && monitors.is_empty() && cli_monitors(&description).next().is_none() {
        print_note("The device has no actions or monitors.");
        return Ok(());
    }

    let actions: Vec<_> = actions.iter().map(|a| (a.id.as_str(), a.info.label.as_str())).collect();
    let monitors: Vec<_> = cli_monitors(&description).map(|m| (m.id, m.label))
        .chain(monitors.iter().map(|m| (m.id.as_str(), m.info.label.as_str())))
        .collect();

    let sections = [("Actions", actions), ("Monitors", monitors)];
    let sections: Vec<_> = sections.iter().filter(|(_, entries)| !entries.is_empty()).collect();

    for (i, (title, entries)) in sections.iter().enumerate() {
        if i > 0 {
            print_line("")?;
        }

        print_line(title)?;
        for (id, label) in entries {
            print_line(format!("  {id:<28} {label}"))?;
        }
    }

    Ok(())
}

/// Monitor of hpctl itself, printing changes of the values, see [`Watch`].
struct CliMonitor {
    id: &'static str,
    label: &'static str,
    description: &'static str,
    group_example: &'static str,
}

const CLI_MONITORS: [CliMonitor; 3] = [
    CliMonitor {
        id: "settings",
        label: "Changes of settings",
        description: "Print the current settings, like \"settings\", followed by one line for each change.",
        group_example: "noise-control",
    },
    CliMonitor {
        id: "status",
        label: "Changes of the status",
        description: "Print the battery levels and the current status, like \"status\", followed by one line \
            for each change.",
        group_example: "hearing",
    },
    CliMonitor {
        id: "changes",
        label: "Changes of settings and status",
        description: "Print the battery levels, the current settings, and the current status, followed by one \
            line for each change.",
        group_example: "noise-control",
    },
];

/// The monitors of hpctl itself, if the device reports changes.
fn cli_monitors(description: &Description) -> impl Iterator<Item = &'static CliMonitor> {
    CLI_MONITORS.iter().filter(|_| reports_changes(description))
}

fn reports_changes(description: &Description) -> bool {
    description.properties.iter().any(|p| p.access.notify)
}

/// Describe a monitor of hpctl itself.
fn describe_cli_monitor(ctx: &Ctx, monitor: &CliMonitor) -> Result<()> {
    if ctx.json {
        return print_line(json!({
            "id": monitor.id,
            "label": monitor.label,
            "description": monitor.description,
            "type": "cli-monitor",
        }));
    }

    print_line(format!("{}: {}", monitor.id, monitor.label))?;
    print_line(format!("  {}", monitor.description))?;
    print_line("")?;
    print_labelled(&[
        ("Type".into(), "monitor of hpctl".into()),
        ("Parameter".into(), format!("a group to watch, optional, e.g. {}", monitor.group_example)),
        ("Note".into(), "runs until stopped via Ctrl-C, --all includes advanced values".into()),
    ])
}

/// Parse `<param>=<value>` arguments.
fn parse_params(params: &[FieldInfo], args: &[String]) -> Result<Record> {
    let mut record = Record::new();

    for arg in args {
        let (id, value) = arg.split_once('=').context("expected parameters as <param>=<value>")?;

        let Some(param) = params.iter().find(|p| p.id == id) else {
            let ids: Vec<_> = params.iter().map(|p| p.id.as_str()).collect();
            match ids.as_slice() {
                [] => anyhow::bail!("unknown parameter {id}, there are none"),
                ids => anyhow::bail!("unknown parameter {id}, expected one of: {}", ids.join(", ")),
            }
        };

        let value = param.kind.parse(value).map_err(|_| anyhow::anyhow!(
            "invalid value '{value}' for {id}, expected {}", output::offered(&param.kind),
        ))?;

        record.set(param.id.clone(), value);
    }

    Ok(record)
}

async fn cmd_run(ctx: &Ctx, device: &Device, recovery: &mut Option<ActionId>, id: ActionId, params: &[String]) -> Result<()> {
    let description = device.describe().await?;

    let Some(action) = description.action(&id) else {
        if description.monitors.iter().any(|m| m.id == id.as_str()) {
            anyhow::bail!("{id} is a monitor, use \"monitor {id}\" instead");
        }
        anyhow::bail!("{id} is not supported by this device, see \"actions\"");
    };

    let params = parse_params(&action.params, params)?;

    if action.duration.is_some() {
        print_note("Running, press Ctrl-C to stop...");
    }

    recovery.clone_from(&action.recovery);
    let result = device.run(&id, params, ctx.stop.clone()).await?;
    *recovery = None;

    if ctx.json {
        if !action.result.is_empty() {
            print_line(output::record(&action.result, &result))?;
        }
        return Ok(());
    }

    print_lines(&output::record_lines(&action.result, &result), "")
}

/// Print the text form of a record, with records in the record as indented
/// sections.
fn print_lines(lines: &[output::Line], indent: &str) -> Result<()> {
    let mut values = Vec::new();

    for line in lines {
        match line {
            output::Line::Value(label, value) => values.push((label.clone(), value.clone())),
            output::Line::Record(label, lines) => {
                print_labelled_indented(&std::mem::take(&mut values), indent)?;
                print_line(format!("{indent}{label}"))?;
                print_lines(lines, &format!("{indent}  "))?;
            },
        }
    }

    print_labelled_indented(&values, indent)
}

async fn cmd_source_show(ctx: &Ctx, device: &Device) -> Result<()> {
    let id = known::property::OTHER_DEVICE_PLAYING;

    let description = device.describe().await?;
    anyhow::ensure!(description.property(&id).is_some(), Error::Unsupported);

    let Value::Bool(other) = device.get(&id).await? else {
        anyhow::bail!("unexpected value for {id}");
    };

    if ctx.json {
        print_line(json!({ id.to_string(): other }))
    } else {
        print_line(if other { "other device" } else { "this device, or not playing" })
    }
}


/// Which values "monitor settings", "monitor status", and "monitor changes"
/// print.
struct Watch {
    /// Settings or states, or both if not set.
    kind: Option<Kind>,
    group: Option<String>,
    all: bool,
}

impl Watch {
    /// The values to watch for a monitor ID, if it is not that of a monitor
    /// of the device.
    fn new(id: &str, mut params: Vec<String>, all: bool) -> Result<Option<Self>> {
        let kind = match id {
            "settings" => Some(Kind::Settings),
            "status" => Some(Kind::States),
            "changes" => None,
            _ => return Ok(None),
        };

        anyhow::ensure!(params.len() <= 1, "{id} takes at most one group");
        Ok(Some(Self { kind, group: params.pop(), all }))
    }

    fn includes(&self, property: &PropertyInfo, group: &Option<GroupId>) -> bool {
        let kind = if property.is_setting() { Kind::Settings } else { Kind::States };

        property.access.notify
            && self.kind.is_none_or(|k| k == kind)
            && (self.all || property.info.prominence < Prominence::Internal)
            && (group.is_none() || property.info.group == *group)
    }

    /// Whether to watch the battery levels, which are part of the status if
    /// not asking for a group.
    fn battery(&self) -> bool {
        self.kind != Some(Kind::Settings) && self.group.is_none()
    }
}

/// Print the values that the device reports changes of, followed by the
/// changes, reconnecting when the connection is lost.
async fn cmd_monitor_changes(ctx: &Ctx, watch: Watch) -> Result<()> {
    let (device, mut driver) = connect(ctx).await?;
    let description = drive(&mut driver, async { Ok(device.describe().await?) }).await?;
    anyhow::ensure!(reports_changes(&description), "the device does not report changes");
    let store = Store::new(description.clone());

    let group = parse_group(&description, watch.group.as_deref())?;
    let mut printed = Printed {
        values: description.properties.iter()
            .filter(|p| watch.includes(p, &group))
            .map(|p| (p.clone(), None))
            .collect(),
        battery: watch.battery().then_some(None),
        first: true,
    };
    anyhow::ensure!(!printed.values.is_empty() || printed.battery.is_some(), "the device reports no changes of these");

    print_note("Waiting for changes, press Ctrl-C to stop...");

    tokio::select! {
        res = print_changes(ctx, &store, &mut printed) => res,
        res = sync(ctx, &store, (device, driver)) => res,
        _ = ctx.stop.cancelled() => Ok(()),
    }
}

/// Keep the store in sync with the device, reconnecting when the connection
/// is lost or the device does not respond any more.
async fn sync(ctx: &Ctx, store: &Store, connection: Connection) -> Result<()> {
    let mut connection = Some(connection);

    loop {
        let (device, mut driver) = match connection.take() {
            Some(connection) => connection,
            None => {
                let connection = ctx.found.reconnect().await?;
                print_note("Reconnected.");
                connection
            },
        };

        match drive(&mut driver, async { Err::<(), _>(store.sync(&device).await.into()) }).await {
            Err(err) if is_unreachable(&err) => print_unreachable(&err),
            result => return result,
        }
    }
}

/// Tell why the device is connected again.
fn print_unreachable(err: &anyhow::Error) {
    tracing::debug!("device not reachable: {err:#}");

    if is_connection_lost(err) {
        print_note("Connection lost, reconnecting...");
    } else {
        print_note("The device does not respond, reconnecting...");
    }
}

/// Print the values of the store once connected, and then their changes.
async fn print_changes(ctx: &Ctx, store: &Store, printed: &mut Printed) -> Result<()> {
    let mut watch = store.watch();

    loop {
        // Values read while connecting are printed once all are known.
        let snapshot = watch.borrow_and_update().clone();
        if snapshot.is_current() {
            printed.update(ctx, &snapshot)?;
        }

        watch.changed().await?;
    }
}

/// Values printed last, to only print what has changed.
struct Printed {
    values: Vec<(PropertyInfo, Option<Value>)>,

    /// Battery levels, if watched.
    battery: Option<Option<Battery>>,

    /// Whether nothing has been printed yet.
    first: bool,
}

impl Printed {
    /// Print what has changed.
    fn update(&mut self, ctx: &Ctx, snapshot: &Snapshot) -> Result<()> {
        let first = std::mem::replace(&mut self.first, false);

        let battery = match &mut self.battery {
            Some(old) if old.as_ref() != snapshot.battery() || first => {
                *old = snapshot.battery().cloned();
                old.clone()
            },
            _ => None,
        };

        let mut changed = Vec::new();
        for (property, old) in &mut self.values {
            let value = snapshot.value(&property.id).cloned();
            if *old != value || first {
                old.clone_from(&value);
                changed.push((&*property, value));
            }
        }

        if battery.is_none() && changed.is_empty() && !first {
            return Ok(());
        }

        if ctx.json {
            return print_line(self.json());
        }

        if let Some(battery) = battery {
            print_line(format!("battery: {}", output::battery_line(&battery)))?;
        }
        for (property, value) in changed {
            let value = value.map(|v| output::show(&property.kind, &v)).unwrap_or_else(|| "unknown".into());
            print_line(format!("{}: {value}", property.id))?;
        }

        Ok(())
    }

    fn json(&self) -> Json {
        let values = self.values.iter()
            .map(|(p, v)| (p.id.to_string(), v.as_ref().map(|v| output::value(&p.kind, v)).unwrap_or(Json::Null)))
            .collect::<Map<_, _>>();

        let mut json = Map::new();
        if let Some(battery) = &self.battery {
            json.insert("battery".into(), battery.as_ref().map(output::battery).unwrap_or(Json::Null));
        }
        json.insert("values".into(), Json::Object(values));
        Json::Object(json)
    }
}


/// Print the records of a monitor, reconnecting when the connection is lost.
async fn cmd_monitor(ctx: &Ctx, id: &str, params: &[String]) -> Result<()> {
    let id: MonitorId = id.parse()?;
    let mut connection = Some(connect(ctx).await?);

    // Last reported record, to start with its state after reconnecting.
    let mut last: Option<Record> = None;

    // Action restoring the normal operation of the device, and whether this is
    // needed, as it may still be in the state for monitoring.
    let mut recovery: Option<ActionId> = None;
    let mut unclear = false;

    loop {
        let reconnected = connection.is_none();
        let (device, mut driver) = match connection.take() {
            Some(connection) => connection,
            None => tokio::select! {
                res = ctx.found.reconnect() => res?,
                _ = ctx.stop.cancelled() => {
                    if let Some(recovery) = &recovery {
                        recover(ctx, recovery).await;
                    }
                    return Ok(());
                },
            },
        };

        if reconnected {
            print_note("Reconnected.");
        }

        let task = async {
            let description = device.describe().await?;

            let Some(monitor) = description.monitor(&id) else {
                if description.actions.iter().any(|a| a.id == id.as_str()) {
                    anyhow::bail!("{id} is an action, use \"run {id}\" instead");
                }
                anyhow::bail!("{id} is not supported by this device, see \"actions\"");
            };

            let mut params = parse_params(&monitor.params, params)?;
            if let Some(last) = &last {
                params = monitor.resume(params, last);
            }

            recovery.clone_from(&monitor.recovery);
            let mut records = device.monitor(&id, params, ctx.stop.clone()).await?;
            unclear = false;

            if !reconnected {
                print_note("Monitoring, press Ctrl-C to stop...");
            }

            while let Some(record) = records.next().await {
                let record = record?;

                if ctx.json {
                    print_line(output::record(&monitor.fields, &record))?;
                } else {
                    print_line(output::record_pairs(&monitor.fields, &record))?;
                }

                last = Some(record);
            }

            anyhow::Ok(())
        };

        let result = drive(&mut driver, finish(&device, task)).await;

        // Connected again, but not monitoring again.
        let is_restarting = unclear;
        unclear |= result.as_ref().is_err_and(is_unreachable);

        // Close the connection, so that the device can be connected again.
        drop((device, driver));

        match result {
            Err(err) if !ctx.stop.is_cancelled()
                && (is_connection_lost(&err) || (is_restarting && is_unreachable(&err))) =>
            {
                print_unreachable(&err);
            },
            result => {
                if unclear && let Some(recovery) = &recovery {
                    recover(ctx, recovery).await;
                }

                // Same as when stopped while connecting again.
                return if is_restarting && ctx.stop.is_cancelled() { Ok(()) } else { result };
            },
        }
    }
}


/// Print `<label>: <value>` lines with aligned values.
fn print_labelled(lines: &[(String, String)]) -> Result<()> {
    print_labelled_indented(lines, "")
}

/// Print `<label>: <value>` lines with aligned values, indented.
fn print_labelled_indented(lines: &[(String, String)], indent: &str) -> Result<()> {
    let width = lines.iter().map(|(label, _)| label.chars().count()).max().unwrap_or(0) + 1;

    for (label, value) in lines {
        print_line(format!("{indent}{:<width$} {value}", format!("{label}:")))?;
    }

    Ok(())
}


#[cfg(test)]
mod test {
    use futures::future::BoxFuture;
    use headphones::{DeviceOps, MonitorInfo, RecordStream};
    use tokio::sync::{mpsc, oneshot};

    use super::*;

    /// Signals that are ignored on purpose, e.g. with nohup, do not stop this.
    #[tokio::test]
    async fn test_signalled() {
        let (used, ignored) = (SignalKind::user_defined1(), SignalKind::user_defined2());

        // SAFETY: Nothing else uses this signal, and ignoring it does not run
        // any code.
        unsafe { libc::signal(ignored.as_raw_value(), libc::SIG_IGN) };

        let raise = async |kind: SignalKind| {
            // SAFETY: The signal is either handled or ignored.
            assert_eq!(unsafe { libc::raise(kind.as_raw_value()) }, 0);
        };

        // Starts waiting before the signal is raised.
        tokio::join!(biased; signalled(used), raise(used));

        tokio::select! {
            biased;
            () = signalled(ignored) => panic!("not ignored"),
            () = async { raise(ignored).await; tokio::time::sleep(Duration::from_millis(100)).await } => {},
        }
    }

    /// Device with a monitor that reports a record and then has to be ended by
    /// a request, which the driver completes.
    struct Monitored(mpsc::UnboundedSender<oneshot::Sender<()>>);

    impl DeviceOps for Monitored {
        fn vendor(&self) -> &dyn std::any::Any {
            &()
        }

        fn describe(&self) -> BoxFuture<'_, Result<Description, Error>> {
            Box::pin(async {
                Ok(Description {
                    vendor: "test".into(),
                    model: Model::Known("test".into()),
                    form_factor: None,
                    properties: Vec::new(),
                    actions: Vec::new(),
                    monitors: vec![MonitorInfo {
                        id: MonitorId::from_static("monitor"),
                        info: Info::new("Monitor"),
                        params: Vec::new(),
                        fields: Vec::new(),
                        recovery: None,
                    }],
                    details: Vec::new(),
                    groups: Vec::new(),
                })
            })
        }

        fn get<'a>(&'a self, _: &'a PropertyInfo) -> BoxFuture<'a, Result<Value, Error>> {
            unreachable!()
        }

        fn set<'a>(&'a self, _: &'a PropertyInfo, _: Value) -> BoxFuture<'a, Result<(), Error>> {
            unreachable!()
        }

        fn monitor<'a>(
            &'a self,
            _: &'a MonitorInfo,
            _: Record,
            stop: CancellationToken,
        ) -> BoxFuture<'a, Result<RecordStream, Error>> {
            let requests = self.0.clone();

            let end = async move {
                stop.cancelled().await;

                let (done, response) = oneshot::channel();
                let _ = requests.send(done);
                response.await.err().map(|_| Err(Error::ConnectionLost(None)))
            };

            let records = futures::stream::iter([Ok(Record::new())])
                .chain(futures::stream::once(end).filter_map(std::future::ready));

            Box::pin(async { Ok(records.boxed()) })
        }
    }

    /// Monitors are ended before closing the connection, also if this fails for
    /// another reason, e.g. as the output has been closed.
    #[tokio::test(start_paused = true)]
    async fn test_finish() {
        let (requests, mut received) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
        let (ended, mut is_ended) = oneshot::channel();
        let device = Device::new("test", Monitored(requests));

        let mut driver: Driver = Box::pin(async move {
            let _ = received.recv().await.unwrap().send(());
            let _ = ended.send(());
            std::future::pending().await
        });

        let task = async {
            let id = MonitorId::from_static("monitor");
            let mut records = device.monitor(&id, Record::new(), CancellationToken::new()).await?;

            records.next().await.context("no record")??;
            anyhow::bail!("output closed")
        };

        let result: Result<()> = drive(&mut driver, finish(&device, task)).await;
        assert_eq!(result.unwrap_err().to_string(), "output closed");
        assert!(is_ended.try_recv().is_ok());
    }

    /// The result of the task counts if the connection is closed while it is
    /// running, but only if it succeeds.
    #[tokio::test(start_paused = true)]
    async fn test_drive_closed() {
        let run = async |task: fn(bool) -> Result<()>| {
            let (connection, closed) = tokio::sync::oneshot::channel::<()>();
            let mut driver: Driver = Box::pin(async move {
                drop(connection);
                Ok(())
            });
            drive(&mut driver, async { task(closed.await.is_err()) }).await
        };

        run(|closed| closed.then_some(()).context("not closed")).await.unwrap();
        assert!(is_connection_lost(&run(|_| anyhow::bail!("failed")).await.unwrap_err()));

        // It may also wait for something else, and there may be another one.
        let mut driver: Driver = Box::pin(async { Ok(()) });
        for _ in 0..2 {
            let task = std::future::pending::<Result<()>>();
            assert!(is_connection_lost(&drive(&mut driver, task).await.unwrap_err()));
        }
    }
}
