//! Stay connected to all supported devices, printing their state and changes
//! until interrupted.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_manage

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use futures::StreamExt;
use futures::stream::FuturesUnordered;

use headphones::manager::{ManagedDevice, State, Status};
use headphones::{Error, Manager, Registry};


/// Interval for reading the values again, as devices do not report all changes.
const REFRESH_INTERVAL: Duration = Duration::from_secs(10);


fn main() -> Result<()> {
    rfcomm::run(run)
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt::init();

    let manager = Manager::new(Registry::with_builtin(), []);

    tokio::select! {
        res = manager.run() => match res? {},
        () = print_devices(&manager) => Ok(()),
        () = print_powered(&manager) => Ok(()),
        res = tokio::signal::ctrl_c() => Ok(res?),
    }
}

async fn print_powered(manager: &Manager) {
    let mut powered = manager.watch_powered();

    while powered.changed().await.is_ok() {
        println!("Bluetooth turned on: {:?}", *powered.borrow_and_update());
    }
}

async fn print_devices(manager: &Manager) {
    let mut devices = manager.watch_devices();
    let mut tasks = FuturesUnordered::new();
    let mut shown: HashMap<_, ManagedDevice> = HashMap::new();

    loop {
        // Devices are removed when they are unpaired.
        let current = devices.borrow_and_update().clone();
        shown.retain(|address, device| {
            let listed = current.iter().any(|d| d.address() == *address);
            if !listed {
                println!("{}: removed", name(device));
            }
            listed
        });

        for device in current {
            if shown.insert(device.address(), device.clone()).is_none() {
                tasks.push(print_device(device));
            }
        }

        tokio::select! {
            res = devices.changed() => if res.is_err() { return },
            Some(()) = tasks.next() => {},
        }
    }
}

fn name(device: &ManagedDevice) -> String {
    device.status().name.unwrap_or_else(|| device.address().to_string())
}

async fn print_device(device: ManagedDevice) {
    let print = async {
        let mut watch = device.watch();
        let mut last: Option<Status> = None;

        loop {
            let status = watch.borrow_and_update().clone();
            print_status(&name(&device), &status, last.as_ref());
            last = Some(status);

            if watch.changed().await.is_err() {
                return;
            }
        }
    };

    // Settings changed via another app may not be reported. A user interface
    // would rather do this when it is opened.
    let refresh = async {
        loop {
            tokio::time::sleep(REFRESH_INTERVAL).await;
            match device.refresh().await {
                Ok(()) | Err(Error::NotConnected) => {},
                Err(err) => println!("{}: failed to refresh: {err}", name(&device)),
            }
        }
    };

    tokio::join!(print, refresh);
}

/// Print what has changed since the last status.
fn print_status(name: &str, status: &Status, last: Option<&Status>) {
    let describe = |state: &State| match state {
        State::Disconnected => "disconnected".to_string(),
        State::Connecting { error: None } => "connecting".into(),
        State::Connecting { error: Some(err) } => format!("failed to connect: {err}"),
        State::Ready => "ready".into(),
    };

    let state = describe(&status.state);
    if last.is_none_or(|last| describe(&last.state) != state) {
        println!("{name}: {state}");
    }

    let Some(snapshot) = &status.snapshot else { return };
    let last = last.and_then(|last| last.snapshot.as_ref());

    for (property, state) in snapshot.properties() {
        let old = last.and_then(|last| last.property(&property.id));

        if old.map(|old| &old.value).unwrap_or(&None) != &state.value {
            let value = state.value.as_ref().map(|v| property.format(v)).unwrap_or("unavailable".into());
            println!("{name}: {}: {value}", property.id);
        }
        if old.map(|old| &old.blocked).unwrap_or(&None) != &state.blocked {
            println!("{name}: {}: blocked: {}", property.id, state.blocked.as_deref().unwrap_or("no"));
        }
    }

    if let Some(battery) = snapshot.battery() && last.and_then(|last| last.battery()) != Some(battery) {
        println!("{name}: {battery:?}");
    }
}
