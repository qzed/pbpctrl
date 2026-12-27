//! Bluetooth Classic RFCOMM connections for Linux (via BlueZ) and macOS (via
//! IOBluetooth).
//!
//! The API is the same on all supported platforms. Connections are provided as
//! [`Stream`], implementing Tokio's [`AsyncRead`] and [`AsyncWrite`]. Devices
//! need to be paired via the system settings first.
//!
//! # Runtime
//!
//! Programs need to be started via [`run`] instead of `#[tokio::main]`:
//!
//! ```no_run
//! use rfcomm::{Session, Uuid};
//!
//! const SERIAL_PORT: Uuid = Uuid::from_u128(0x00001101_0000_1000_8000_00805f9b34fb);
//!
//! async fn app() -> rfcomm::Result<()> {
//!     let session = Session::new().await?;
//!
//!     for device in session.paired_devices().await? {
//!         if device.info().await?.services.contains(&SERIAL_PORT) {
//!             let stream = device.connect(SERIAL_PORT).await?;
//!             // ...
//!         }
//!     }
//!
//!     Ok(())
//! }
//!
//! fn main() -> rfcomm::Result<()> {
//!     rfcomm::run(app)
//! }
//! ```

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub use uuid::Uuid;

mod address;
pub use address::{Address, ParseAddressError};

mod error;
pub use error::{Error, Result};

// Only used on macOS, but not specific to it. So make sure that we can test it
// anywhere.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod pipe;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("only Linux and macOS are supported");


/// Run an async function to completion on a new single-threaded Tokio runtime.
///
/// This replaces `#[tokio::main]`. It is required because macOS only delivers
/// Bluetooth events while the event loop of the main thread is running, meaning
/// that this thread cannot be used for Tokio. Therefore, the runtime is started
/// on a separate thread there. On Linux, it is started on the current thread.
///
/// On macOS, this also waits for all connections to close before returning. Exiting
/// the program in any other way while connecting may block the respective service
/// for all programs until the device disconnects.
///
/// GUI applications do not need this, as their toolkit already runs the event loop
/// of the main thread. Use this crate from a Tokio runtime on another thread there,
/// and wait for [`wait_closed()`] before exiting. Connections continue to work while
/// a menu is open or a control is being dragged. On macOS, however, they stall while
/// anything run via the main dispatch queue blocks, including menus and modal dialogs
/// opened from there. Open these from an event handler or timer instead.
///
/// # Panics
///
/// Panics if the runtime cannot be started, if the given function panics, or, on
/// macOS, if this is not called from the main thread.
pub fn run<F, Fut, T>(f: F) -> T
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = T>,
    T: Send + 'static,
{
    platform::run(f)
}

/// Wait until all connections that are not used any more have been closed.
///
/// Connections are closed in the background after dropping their [`Stream`], or the
/// future returned by [`Device::connect()`]. GUI applications on macOS should drop
/// these and then wait for this before exiting, see [`run()`] for the reason. Takes a
/// few seconds at most. Does not wait for connections that are still in use.
///
/// The event loop of the main thread has to keep running in the meantime. Do not
/// block that thread to wait for this. For example, return `terminateLater` from
/// `applicationShouldTerminate`.
///
/// Not needed when using [`run()`], and does nothing on Linux.
pub async fn wait_closed() -> Result<()> {
    platform::wait_closed().await
}

/// Run an async function to completion on the current thread.
fn block_on<F, Fut, T>(f: F) -> T
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to start runtime")
        .block_on(async { f().await })
}


/// Wait until Bluetooth is turned on. Returns immediately if it already is.
///
/// Use this if [`Session::new()`] fails with [`Error::PoweredOff`], or once
/// [`Session::events()`] has ended, and create a new session after that. On macOS, this
/// also asks the user for permission, if they have not decided yet.
pub async fn wait_powered_on() -> Result<()> {
    platform::wait_powered_on().await
}


/// Access to the default Bluetooth adapter of the system. Can be used until Bluetooth is
/// turned off.
#[derive(Debug, Clone)]
pub struct Session(platform::Session);

impl Session {
    /// Connect to the Bluetooth service of the system.
    pub async fn new() -> Result<Self> {
        platform::Session::new().await.map(Self)
    }

    /// Get all devices paired with this system. Fails if Bluetooth has been turned off in
    /// the meantime, as the system may not know them then.
    pub async fn paired_devices(&self) -> Result<Vec<Device>> {
        let devices = self.0.paired_devices().await?;
        Ok(devices.into_iter().map(Device).collect())
    }

    /// Get a device by its address. Does not check whether the device exists.
    pub fn device(&self, address: Address) -> Result<Device> {
        self.0.device(address).map(Device)
    }

    /// Get notified when devices are connected to or disconnected from this system,
    /// by this or any other program, or by the device itself, and when the paired
    /// devices change.
    ///
    /// This starts with [`Event::Connected`] for each device that is already
    /// connected. So there is no need to check for these separately.
    pub async fn events(&self) -> Result<Events> {
        self.0.events().await.map(Events)
    }
}


/// Change reported by [`Session::events()`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// The device has been connected.
    ///
    /// Not all of its services may be available yet. This also includes devices that
    /// are not paired, or that do not support RFCOMM.
    Connected(Address),

    /// The device has been disconnected.
    Disconnected(Address),

    /// Devices may have been paired with or unpaired from this system, see
    /// [`Session::paired_devices()`].
    PairedChanged,
}

/// Stream of events, see [`Session::events()`].
///
/// [`Event::Connected`] and [`Event::Disconnected`] always alternate for each device.
/// Ends once Bluetooth has been turned off, see [`wait_powered_on()`].
#[derive(Debug)]
pub struct Events(platform::Events);

impl futures_core::Stream for Events {
    type Item = Event;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        self.0.poll_next(cx)
    }
}


/// A remote Bluetooth device.
#[derive(Debug, Clone)]
pub struct Device(platform::Device);

/// Information about a [`Device`], as currently known to the system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeviceInfo {
    /// Name of the device.
    pub name: Option<String>,

    /// Bluetooth class of the device.
    pub class: Option<u32>,

    /// Whether the device is currently connected.
    pub connected: bool,

    /// Services advertised by the device. Not necessarily based on RFCOMM. May be empty
    /// if the system does not know them, see [`Device::update_services()`].
    pub services: Vec<Uuid>,
}

/// The RFCOMM service to connect to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Look up the channel for the given service UUID.
    Service(Uuid),

    /// Connect to a specific channel (1 to 30). Useful for devices that do not
    /// advertise their services. Prefer [`Target::Service`] whenever possible,
    /// as channels can change between connections.
    Channel(u8),
}

impl From<Uuid> for Target {
    fn from(uuid: Uuid) -> Self {
        Self::Service(uuid)
    }
}

impl Device {
    /// Get the address of this device.
    pub fn address(&self) -> Address {
        self.0.address()
    }

    /// Get information about this device. Does not connect to it.
    pub async fn info(&self) -> Result<DeviceInfo> {
        self.0.info().await
    }

    /// Ask the device for its services, to update the ones returned by [`Self::info()`].
    /// The device has to be connected.
    ///
    /// This is not needed for connecting to a service. Use this to find out what a device
    /// supports if the system does not know its services (yet).
    pub async fn update_services(&self) -> Result<()> {
        self.0.update_services().await
    }

    /// Open a RFCOMM connection, connecting to the device first if necessary.
    ///
    /// This can take a while if the device is not in range. The attempt can be
    /// aborted at any time by dropping the returned future, for example via
    /// `tokio::time::timeout()`.
    pub async fn connect(&self, target: impl Into<Target>) -> Result<Stream> {
        let target = target.into();

        tracing::debug!(address=%self.address(), ?target, "connecting");
        let stream = self.0.connect(target).await?;

        tracing::debug!(address=%self.address(), ?target, "connected");
        Ok(Stream(stream))
    }
}


/// An open RFCOMM connection. Closed on drop.
///
/// Reading returns end-of-file once the connection has been closed, but may also
/// fail with an error, depending on the platform and the reason. Make sure to
/// flush written data before dropping this, as it may be lost otherwise.
///
/// On macOS, a program can only have a single connection to each device, as macOS
/// does not handle multiple ones correctly. Opening another one fails with
/// [`Error::Busy`].
#[derive(Debug)]
pub struct Stream(platform::Stream);

impl AsyncRead for Stream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}


#[cfg(test)]
mod test {
    use super::*;

    /// Users should be able to move these between threads on any platform.
    #[test]
    fn test_send() {
        fn check<T: Send + Sync + Unpin>() {}
        fn check_future<T: Send>(_: impl FnOnce(Device) -> T) {}

        check::<Session>();
        check::<Device>();
        check::<Stream>();
        check::<Error>();

        fn check_events<T: Send + Unpin>() {}
        check_events::<Events>();

        check_future(|device| async move { device.info().await });
        check_future(|device| async move { device.update_services().await });
        check_future(|device| async move { device.connect(Target::Channel(1)).await });

        fn check_session<T: Send>(_: impl FnOnce(Session) -> T) {}
        check_session(|session| async move { session.events().await });
        check_session(|_| wait_closed());
        check_session(|_| wait_powered_on());
    }
}
