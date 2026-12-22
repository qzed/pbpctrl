use std::fmt;


/// Error when accessing a device.
#[derive(Debug)]
pub enum Error {
    /// Bluetooth error, e.g. when connecting.
    Bluetooth(rfcomm::Error),

    /// No backend supports the device.
    Unsupported,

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
            Self::Unsupported => write!(f, "the device is not supported"),
            Self::Backend(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bluetooth(err) => Some(err),
            Self::Unsupported => None,
            Self::Backend(err) => Some(err.as_ref()),
        }
    }
}

impl From<rfcomm::Error> for Error {
    fn from(err: rfcomm::Error) -> Self {
        Self::Bluetooth(err)
    }
}
