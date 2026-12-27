//! Stay connected to all supported devices, printing their state and changes
//! until interrupted.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_manage

use std::time::Duration;

use anyhow::Result;
use futures::StreamExt;
use futures::stream::FuturesUnordered;

use headphones::manager::{ManagedDevice, State};
use headphones::{Manager, Registry};


/// Interval for reading values that devices do not report changes of.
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
    let mut count = 0;

    loop {
        // Devices are only ever added.
        for device in &devices.borrow_and_update()[count..] {
            tasks.push(print_device(device.clone()));
            count += 1;
        }

        tokio::select! {
            res = devices.changed() => if res.is_err() { return },
            Some(()) = tasks.next() => {},
        }
    }
}

async fn print_device(device: ManagedDevice) {
    let mut watch = device.watch();

    loop {
        let status = watch.borrow_and_update().clone();
        let name = status.name.unwrap_or_else(|| device.address().to_string());
        let state = status.state;
        println!("{name}: {state:?}");
        if let Some(err) = &status.error {
            println!("{name}: failed to connect: {err}");
        }

        let print_changes = async {
            if let (State::Ready, Some(store)) = (state, status.store) {
                println!("{name}: {} values, {:?}", store.properties().count(), store.battery());

                let mut changes = store.changes();
                while let Some(change) = changes.next().await {
                    println!("{name}: {change:?}");
                }
            }

            std::future::pending::<()>().await
        };

        // Settings changed via another app may not be reported. A user
        // interface would rather do this when it is opened.
        let refresh = async {
            loop {
                tokio::time::sleep(REFRESH_INTERVAL).await;
                if let Err(err) = device.refresh().await {
                    println!("{name}: failed to refresh: {err}");
                }
            }
        };

        tokio::select! {
            res = watch.changed() => if res.is_err() { return },
            () = print_changes => {},
            () = refresh, if state == State::Ready => {},
        }
    }
}
