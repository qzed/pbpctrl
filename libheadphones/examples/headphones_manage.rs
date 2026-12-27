//! Stay connected to all supported devices, printing their state and changes
//! until interrupted.
//!
//! Usage:
//!   cargo run -p headphones --example headphones_manage

use anyhow::Result;
use futures::StreamExt;
use futures::stream::FuturesUnordered;

use headphones::manager::{ManagedDevice, State};
use headphones::{Manager, Registry};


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
        println!("{name}: {:?}", status.state);

        let print_changes = async {
            if let (State::Ready, Some(store)) = (status.state, status.store) {
                println!("{name}: {} values, {:?}", store.properties().count(), store.battery());

                let mut changes = store.changes();
                while let Some(change) = changes.next().await {
                    println!("{name}: {change:?}");
                }
            }

            std::future::pending::<()>().await
        };

        tokio::select! {
            res = watch.changed() => if res.is_err() { return },
            () = print_changes => {},
        }
    }
}
