use std::fmt::Display;

use uuid::Uuid;


pub type Result<T> = std::result::Result<T, Error>;

/// Error returned when accessing a device or connecting to it.
///
/// Once connected, [`Stream`][crate::Stream] uses [`std::io::Error`] instead.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// There is no event loop running on the main thread, see [`run()`][crate::run].
    /// Only returned on macOS.
    NotRunning,

    /// The program is not allowed to use Bluetooth.
    PermissionDenied,

    /// Bluetooth is turned off, or there is no Bluetooth adapter.
    PoweredOff,

    /// The device does not provide the requested service.
    ServiceNotFound(Uuid),

    /// The requested service, or on macOS the device, is already in use.
    ///
    /// This is not always reported by the system, especially if used by another
    /// program. Other errors are returned in that case, e.g., [`Error::Timeout`].
    Busy,

    /// The device did not respond in time.
    Timeout,

    /// Any other error reported by the system.
    Other(Box<dyn std::error::Error + Send + Sync>),
}

impl Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => write!(f, "Bluetooth requires an event loop on the main thread, see rfcomm::run()"),
            Self::PermissionDenied => write!(f, "not allowed to use Bluetooth, check the system settings"),
            Self::PoweredOff => write!(f, "Bluetooth is turned off"),
            Self::ServiceNotFound(uuid) => write!(f, "the device does not provide the service {uuid}"),
            Self::Busy => write!(f, "the device or service is already in use"),
            Self::Timeout => write!(f, "the device did not respond in time"),
            Self::Other(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Other(err) => err.source(),
            _ => None,
        }
    }
}
