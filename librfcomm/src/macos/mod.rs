//! macOS implementation, based on IOBluetooth.
//!
//! IOBluetooth is not thread-safe and delivers its events via the event loop of
//! the main thread. Therefore, it is only ever accessed from the main thread,
//! see [`on_main()`]. Its objects never leave that thread.

mod link;
mod sdp;

pub use link::Stream;

use std::fmt::Display;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchTime};

use objc2::MainThreadMarker;
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2_core_bluetooth::{CBManager, CBManagerAuthorization};
use objc2_core_foundation::{CFRunLoop, kCFRunLoopDefaultMode};
use objc2_foundation::NSString;
use objc2_io_bluetooth::{BluetoothDeviceAddress, IOBluetoothDevice, IOBluetoothHostController};

use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::{Address, DeviceInfo, Error, Result, Target};


/// Status code used by IOBluetooth.
type IOReturn = i32;


pub fn run<F, Fut, T>(f: F) -> T
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = T>,
    T: Send + 'static,
{
    assert!(MainThreadMarker::new().is_some(), "rfcomm::run() has to be called from the main thread");

    let done = Arc::new(AtomicBool::new(false));
    let guard = DoneGuard(done.clone());

    let thread = std::thread::Builder::new()
        .name("rfcomm-run".into())
        .spawn(move || {
            // Dropped last, also when panicking.
            let _guard = guard;

            let result = catch_unwind(AssertUnwindSafe(|| crate::block_on(f)));

            // The runtime is gone by now, and with it all tasks that may have used a
            // connection. Wait until these are closed, including those that are still
            // being opened. If the program exits before that, the system may keep them
            // open indefinitely, blocking any further connections, even from other
            // programs.
            let _ = crate::block_on(link::wait_unused);

            result
        })
        .expect("failed to start thread");

    while !done.load(Ordering::Acquire) {
        // Sleeps until there is an event and returns after it has been handled.
        // The latter allows us to clean up any temporary objects.
        autoreleasepool(|_| {
            const FOREVER: f64 = 1.0e10;

            // SAFETY: This is a constant provided by the system.
            let mode = unsafe { kCFRunLoopDefaultMode };
            CFRunLoop::run_in_mode(mode, FOREVER, true);
        });
    }

    thread.join().flatten().unwrap_or_else(|panic| resume_unwind(panic))
}

pub async fn wait_closed() -> Result<()> {
    check_running().await?;
    link::wait_unused().await
}

/// Stops the event loop in [`run()`] on drop.
struct DoneGuard(Arc<AtomicBool>);

impl Drop for DoneGuard {
    fn drop(&mut self) {
        let done = self.0.clone();

        // Do this via the event loop, to wake it up.
        dispatch(move || done.store(true, Ordering::Release));
    }
}

/// Check whether the main thread runs an event loop. We cannot do this directly, as
/// the one of a GUI application is not considered to be running while it is handling
/// an event. So check whether it responds in time.
async fn check_running() -> Result<()> {
    const TIMEOUT: Duration = Duration::from_secs(3);

    timeout(TIMEOUT, on_main(|| ())).await
        .map_err(|_| Error::NotRunning)?
}

/// Run a function on the main thread. This waits for as long as that is busy, and
/// forever if it does not run an event loop, see [`check_running()`].
async fn on_main<F, T>(f: F) -> Result<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = oneshot::channel();

    dispatch(move || {
        let _ = tx.send(f());
    });

    rx.await.map_err(|_| Error::NotRunning)
}

/// Run a function on the main thread, without waiting for it. Functions are run in
/// the order in which this has been called.
fn dispatch(f: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(move || autoreleasepool(|_| f()));
}

/// Run a function on the main thread after some time.
fn dispatch_after(delay: Duration, f: impl FnOnce() + Send + 'static) {
    let time = DispatchTime::try_from(delay).expect("invalid delay");

    // This never fails.
    let _ = DispatchQueue::main().after(time, move || autoreleasepool(|_| f()));
}


#[derive(Debug, Clone)]
pub struct Session;

impl Session {
    pub async fn new() -> Result<Self> {
        // Everything else requires a session, so it is sufficient to do this once.
        check_running().await?;

        let authorization = authorization();

        if authorization == CBManagerAuthorization::Denied || authorization == CBManagerAuthorization::Restricted {
            return Err(Error::PermissionDenied);
        }

        let is_powered_off = on_main(|| {
            const POWERED_OFF: i32 = 0;

            // SAFETY: We are on the main thread. The bindings use the wrong type for
            // the state, causing a panic if debug assertions are enabled.
            unsafe {
                IOBluetoothHostController::defaultController().is_some_and(|controller| {
                    let state: i32 = msg_send![&controller, powerState];
                    state == POWERED_OFF
                })
            }
        }).await?;

        // The state is not reliable if the user has not been asked for permission
        // yet. This is done by the system, once we access any devices.
        if authorization == CBManagerAuthorization::AllowedAlways && is_powered_off {
            return Err(Error::PoweredOff);
        }

        Ok(Self)
    }

    pub async fn paired_devices(&self) -> Result<Vec<Device>> {
        on_main(|| {
            // SAFETY: We are on the main thread.
            let devices = unsafe { IOBluetoothDevice::pairedDevices() };

            devices.iter()
                .flat_map(|devices| devices.iter())
                .filter_map(|device| device.downcast::<IOBluetoothDevice>().ok())
                .filter_map(|device| {
                    // SAFETY: The returned pointer is either null or valid as
                    // long as the device is.
                    let address = unsafe { device.getAddress().as_ref() }?;
                    Some(Device { address: Address::new(address.data) })
                })
                .collect()
        }).await
    }

    pub fn device(&self, address: Address) -> Result<Device> {
        Ok(Device { address })
    }
}

fn authorization() -> CBManagerAuthorization {
    // SAFETY: This does not have any requirements and can be called anywhere.
    unsafe { CBManager::authorization_class() }
}


#[derive(Debug, Clone)]
pub struct Device {
    address: Address,
}

impl Device {
    pub fn address(&self) -> Address {
        self.address
    }

    pub async fn info(&self) -> Result<DeviceInfo> {
        let address = self.address;

        on_main(move || {
            let device = find_device(address)?;

            // SAFETY: We are on the main thread. In contrast to what the bindings
            // claim, the name can be null.
            let name: Option<Retained<NSString>> = unsafe { msg_send![&device, name] };
            let class = unsafe { device.classOfDevice() };
            let connected = unsafe { device.isConnected() };

            let mut services: Vec<_> = sdp::records(&device).into_iter()
                .flat_map(|record| record.services)
                .collect();

            services.sort_unstable();
            services.dedup();

            Ok(DeviceInfo {
                name: name.map(|name| name.to_string()),
                class: Some(class).filter(|class| *class != 0),
                connected,
                services,
            })
        }).await?
    }

    pub async fn connect(&self, target: Target) -> Result<Stream> {
        let result = self.try_connect(target).await;

        // Depending on the state, connecting may just time out if we are not
        // allowed to do so.
        if result.is_err() && authorization() != CBManagerAuthorization::AllowedAlways {
            return Err(Error::PermissionDenied);
        }

        result
    }

    async fn try_connect(&self, target: Target) -> Result<Stream> {
        const RETRY_DELAY: Duration = Duration::from_secs(1);
        const MAX_TRIES: u32 = 3;

        // Opening a channel should not take long once we are connected.
        sdp::connect(self.address).await?;

        let channel = match target {
            Target::Service(uuid) => sdp::find_channel(self.address, uuid).await?,
            Target::Channel(channel) => channel,
        };

        // Devices may refuse to open a channel, for example for a couple of
        // seconds after another one has been closed. The system does not tell us
        // about this, so we cannot distinguish it from any other timeout. Try
        // again a couple of times, similar to what BlueZ does.
        for i in 1.. {
            match link::open(self.address, channel).await {
                Err(Error::Timeout) if i < MAX_TRIES => {
                    tracing::debug!("opening channel timed out, trying again ({i}/{MAX_TRIES})");
                    tokio::time::sleep(RETRY_DELAY).await;
                }
                result => return result,
            }
        }

        unreachable!()
    }
}

/// Get the device for an address. Has to be called on the main thread.
fn find_device(address: Address) -> Result<Retained<IOBluetoothDevice>> {
    let address = BluetoothDeviceAddress { data: address.bytes() };

    // SAFETY: We are on the main thread and the pointer is valid during the call.
    let device = unsafe { IOBluetoothDevice::deviceWithAddress(&address) };

    device.ok_or_else(|| Error::Other("failed to access device".into()))
}


/// Error code returned by IOBluetooth.
#[derive(Debug)]
struct SystemError {
    message: &'static str,
    code: IOReturn,
}

impl Display for SystemError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (error {:#010x})", self.message, self.code)
    }
}

impl std::error::Error for SystemError {}

/// Convert the status of an operation to a result.
fn check(code: IOReturn, message: &'static str) -> Result<()> {
    // See IOKit/IOReturn.h.
    const SUCCESS: u32 = 0;
    const EXCLUSIVE_ACCESS: u32 = 0xe00002c5;
    const BUSY: u32 = 0xe00002d5;
    const NOT_PERMITTED: u32 = 0xe00002e2;

    match code as u32 {
        SUCCESS => Ok(()),
        EXCLUSIVE_ACCESS | BUSY => Err(Error::Busy),
        NOT_PERMITTED => Err(Error::PermissionDenied),
        _ => Err(Error::Other(SystemError { message, code }.into())),
    }
}
