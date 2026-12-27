//! List, run, or monitor the actions and monitors of the first connected
//! supported device.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_run
//!   cargo run -p headphones --example headphones_run -- <action> [<param>=<value>...]
//!   cargo run -p headphones --example headphones_run -- --monitor <monitor> [<param>=<value>...]
//!
//! Ctrl-C stops the action or monitor, which then restores the normal
//! operation of the device.

use std::time::Duration;

use anyhow::{Context, Result};
use futures::StreamExt;

use headphones::{ActionId, CancellationToken, Device, FieldInfo, MonitorId, Record, Registry};


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args: Vec<String> = std::env::args().skip(1).collect();

    let session = rfcomm::Session::new().await?;
    let found = Registry::with_builtin().discover(&session).await?;
    let found = found.into_iter()
        .find(|f| f.info.connected)
        .context("no connected supported device")?;

    let (device, mut driver) = tokio::time::timeout(Duration::from_secs(30), found.connect()).await??;

    // Stop on Ctrl-C, but keep running until the device has been restored.
    let stop = CancellationToken::new();
    let ctrl_c = {
        let stop = stop.clone();
        async move {
            let _ = tokio::signal::ctrl_c().await;
            eprintln!("stopping");
            stop.cancel();
            std::future::pending::<()>().await;
        }
    };

    tokio::select! {
        res = &mut driver => res.map_err(Into::into),
        res = command(&device, &args, stop) => res,
        _ = ctrl_c => unreachable!(),
    }
}

async fn command(device: &Device, args: &[String], stop: CancellationToken) -> Result<()> {
    let description = device.describe().await?;

    match args {
        [] => {
            for action in &description.actions {
                let info = &action.info;
                println!("action {} ({}): {}", action.id, info.label, info.description.as_deref().unwrap_or("-"));
                print_fields("param", &action.params);
                print_fields("result", &action.result);
                if let Some(recovery) = &action.recovery {
                    println!("    recovery: {recovery}");
                }
            }
            for monitor in &description.monitors {
                let info = &monitor.info;
                println!("monitor {} ({}): {}", monitor.id, info.label, info.description.as_deref().unwrap_or("-"));
                print_fields("param", &monitor.params);
                print_fields("field", &monitor.fields);
            }
        },
        [flag, id, params @ ..] if flag == "--monitor" => {
            let id: &MonitorId = &id.parse()?;
            let monitor = description.monitor(id).context("unknown monitor")?;
            let params = parse_params(&monitor.params, params)?;

            let mut records = device.monitor(id, params, stop).await?;
            while let Some(record) = records.next().await {
                print_record(&monitor.fields, &record?);
            }

            println!("stopped");
        },
        [id, params @ ..] => {
            let id: &ActionId = &id.parse()?;
            let action = description.action(id).context("unknown action")?;
            let params = parse_params(&action.params, params)?;

            let result = device.run(id, params, stop).await?;
            print_record(&action.result, &result);
            println!("done");
        },
    }

    Ok(())
}

fn parse_params(params: &[FieldInfo], args: &[String]) -> Result<Record> {
    let mut record = Record::new();

    for arg in args {
        let (id, value) = arg.split_once('=').context("expected <param>=<value>")?;
        let param = params.iter().find(|p| p.id == id).context("unknown parameter")?;
        record.push(param.id.clone(), param.kind.parse(value)?);
    }

    Ok(record)
}

fn print_fields(kind: &str, fields: &[FieldInfo]) {
    for field in fields {
        let default = field.default.as_ref().map(|v| format!(" (default: {})", field.kind.format(v))).unwrap_or_default();
        println!("    {kind} {}: {}{default}", field.id, field.info.title());
    }
}

fn print_record(fields: &[FieldInfo], record: &Record) {
    let values: Vec<_> = record.values.iter()
        .map(|(id, value)| match fields.iter().find(|f| f.id == *id) {
            Some(field) => format!("{}: {}", field.info.title(), field.kind.label(value)),
            None => format!("{id}: {value}"),
        })
        .collect();

    if !values.is_empty() {
        println!("{}", values.join(", "));
    }
}
