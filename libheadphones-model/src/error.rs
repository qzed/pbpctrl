use std::fmt;

use crate::{ActionId, FieldId, MonitorId, PropertyId};


/// Underlying error, e.g. of a vendor crate.
pub type Source = Box<dyn std::error::Error + Send + Sync>;


/// Error when accessing a device.
///
/// Vendor crates classify their errors, so that frontends can react to
/// them without knowing the vendor, e.g. connect again after
/// [`Error::ConnectionLost`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Bluetooth error, e.g. when connecting.
    Bluetooth(Source),

    /// The device is connected to this system, but does not accept a
    /// connection for accessing it. It may be in use by another app, also on
    /// another system, as some devices only accept a single connection.
    /// Systems do not always tell why it failed, so this is not certain.
    NotAccepted(Source),

    /// No backend supports the device.
    NoBackend,

    /// The device does not support the operation.
    Unsupported,

    /// The device does not have a property with the given ID.
    UnknownProperty(PropertyId),

    /// The property with the given ID cannot be changed.
    ReadOnly(PropertyId),

    /// The property with the given ID cannot be read, its changes are only
    /// reported.
    NotReadable(PropertyId),

    /// The setting with the given ID cannot be changed right now, for the
    /// given reason, see [`PropertyInfo::writable_when`](crate::PropertyInfo::writable_when).
    Blocked { id: PropertyId, reason: String },

    /// The device does not have an action with the given ID.
    UnknownAction(ActionId),

    /// The device does not have a monitor with the given ID.
    UnknownMonitor(MonitorId),

    /// The parameter with the given ID is unknown, missing, or its value is
    /// not offered.
    InvalidParam(FieldId),

    /// The action has been stopped before it completed.
    Cancelled,

    /// The value does not have the right type, is not offered, or cannot be
    /// sent to the device.
    InvalidValue,

    /// The value is not available right now, e.g. because a bud is in the
    /// closed case.
    Unavailable,

    /// The connection to the device has been lost, e.g. because it has been
    /// turned off or restarts. The device needs to be connected again.
    ConnectionLost(Option<Source>),

    /// The device did not respond in time. The connection may still work.
    NoResponse,

    /// The device rejected the request.
    Rejected(Option<Source>),

    /// Other error of the vendor crate, e.g. an unexpected response.
    Backend(Source),
}

impl Error {
    /// Wrap a Bluetooth error, e.g. when connecting.
    pub fn bluetooth(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Bluetooth(Box::new(err))
    }

    /// Wrap a Bluetooth error that a connected device does not accept a
    /// connection.
    pub fn not_accepted(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::NotAccepted(Box::new(err))
    }

    /// Wrap an error of a vendor crate that the connection has been lost.
    pub fn connection_lost(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::ConnectionLost(Some(Box::new(err)))
    }

    /// Wrap an error of a vendor crate that the device rejected the request.
    pub fn rejected(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Rejected(Some(Box::new(err)))
    }

    /// Wrap another error of a vendor crate.
    pub fn backend(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Backend(Box::new(err))
    }

    /// Whether the connection has been lost, after which the device needs to
    /// be connected again.
    pub fn is_connection_lost(&self) -> bool {
        matches!(self, Self::ConnectionLost(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bluetooth(err) => write!(f, "{err}"),
            Self::NotAccepted(err) => write!(f, "{err}, it may be in use by another app"),
            Self::NoBackend => write!(f, "the device is not supported"),
            Self::Unsupported => write!(f, "not supported by the device"),
            Self::UnknownProperty(id) => write!(f, "the device has no setting or state '{id}'"),
            Self::ReadOnly(id) => write!(f, "'{id}' is reported by the device and cannot be changed"),
            Self::NotReadable(id) => write!(f, "'{id}' cannot be read, its changes are only reported"),
            Self::Blocked { id, reason } => write!(f, "'{id}' cannot be changed right now: {reason}"),
            Self::UnknownAction(id) => write!(f, "the device has no action '{id}'"),
            Self::UnknownMonitor(id) => write!(f, "the device has nothing to monitor named '{id}'"),
            Self::InvalidParam(id) => write!(f, "parameter '{id}' is unknown, missing, or has an invalid value"),
            Self::Cancelled => write!(f, "cancelled"),
            Self::InvalidValue => write!(f, "invalid value"),
            Self::Unavailable => write!(f, "not available right now"),
            Self::ConnectionLost(_) => write!(f, "the connection to the device has been lost"),
            Self::NoResponse => write!(f, "the device did not respond in time"),
            Self::Rejected(Some(err)) => write!(f, "{err}"),
            Self::Rejected(None) => write!(f, "the device rejected the request"),
            Self::Backend(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            // Shown as this error, see above.
            Self::Bluetooth(err) | Self::NotAccepted(err) | Self::Backend(err) | Self::Rejected(Some(err)) => {
                err.source()
            },
            Self::ConnectionLost(Some(err)) => Some(err.as_ref()),
            _ => None,
        }
    }
}
