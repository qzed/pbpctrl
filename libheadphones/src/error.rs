use std::fmt;


/// Error when accessing a device.
#[derive(Debug)]
pub enum Error {
    /// Bluetooth error, e.g. when connecting.
    Bluetooth(rfcomm::Error),

    /// The device does not support the device or operation, or no backend
    /// supports the device.
    Unsupported,

    /// The device does not have a setting with the given ID.
    UnknownSetting(String),

    /// The setting with the given ID is a state, which can only be read.
    ReadOnly(String),

    /// The value does not have the right type, is not offered, or cannot be
    /// sent to the device.
    InvalidValue,

    /// Error of the vendor crate.
    Backend(Box<dyn std::error::Error + Send + Sync>),
}

impl Error {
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
            Self::UnknownSetting(id) => write!(f, "the device has no setting '{id}'"),
            Self::ReadOnly(id) => write!(f, "'{id}' is reported by the device and cannot be changed"),
            Self::InvalidValue => write!(f, "invalid value"),
            Self::Backend(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bluetooth(err) => Some(err),
            Self::Unsupported | Self::UnknownSetting(_) | Self::ReadOnly(_) | Self::InvalidValue => None,
            Self::Backend(err) => Some(err.as_ref()),
        }
    }
}

impl From<rfcomm::Error> for Error {
    fn from(err: rfcomm::Error) -> Self {
        Self::Bluetooth(err)
    }
}
