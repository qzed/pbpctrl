use std::fmt;

use crate::{ActionId, FieldId, MonitorId, PropertyId};


/// Error when accessing a device.
#[derive(Debug)]
pub enum Error {
    /// Bluetooth error, e.g. when connecting.
    Bluetooth(Box<dyn std::error::Error + Send + Sync>),

    /// The device does not support the device or operation, or no backend
    /// supports the device.
    Unsupported,

    /// The device does not have a property with the given ID.
    UnknownProperty(PropertyId),

    /// The property with the given ID cannot be changed.
    ReadOnly(PropertyId),

    /// The property with the given ID cannot be read, its changes are only
    /// reported.
    NotReadable(PropertyId),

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

    /// Error of the vendor crate.
    Backend(Box<dyn std::error::Error + Send + Sync>),
}

impl Error {
    /// Wrap a Bluetooth error, e.g. when connecting.
    pub fn bluetooth(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Bluetooth(Box::new(err))
    }

    /// Wrap an error of a vendor crate.
    pub fn backend(err: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Backend(Box::new(err))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bluetooth(err) => write!(f, "{err}"),
            Self::Unsupported => write!(f, "not supported by the device"),
            Self::UnknownProperty(id) => write!(f, "the device has no setting or state '{id}'"),
            Self::ReadOnly(id) => write!(f, "'{id}' is reported by the device and cannot be changed"),
            Self::NotReadable(id) => write!(f, "'{id}' cannot be read, its changes are only reported"),
            Self::UnknownAction(id) => write!(f, "the device has no action '{id}'"),
            Self::UnknownMonitor(id) => write!(f, "the device has nothing to monitor named '{id}'"),
            Self::InvalidParam(id) => write!(f, "parameter '{id}' is unknown, missing, or has an invalid value"),
            Self::Cancelled => write!(f, "cancelled"),
            Self::InvalidValue => write!(f, "invalid value"),
            Self::Unavailable => write!(f, "not available right now"),
            Self::Backend(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bluetooth(err) => Some(err.as_ref()),
            Self::Unsupported
            | Self::UnknownProperty(_)
            | Self::ReadOnly(_)
            | Self::NotReadable(_)
            | Self::UnknownAction(_)
            | Self::UnknownMonitor(_)
            | Self::InvalidParam(_)
            | Self::Cancelled
            | Self::InvalidValue
            | Self::Unavailable => None,
            Self::Backend(err) => Some(err.as_ref()),
        }
    }
}
