use std::fmt;
use std::str::FromStr;

use crate::{ActionId, FieldId, Id, InvalidId, MonitorId, PropertyId};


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

    /// The device cannot be used right now: it is not connected, in use by
    /// another app, or its values are still being read.
    NotReady,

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

    /// The action has been stopped before it completed, or the change of a
    /// setting has been replaced by a newer one before it was sent. Not
    /// something to report to the user.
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

    /// What went wrong, without any details.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Bluetooth(_) => ErrorKind::Bluetooth,
            Self::NotAccepted(_) => ErrorKind::NotAccepted,
            Self::NotReady => ErrorKind::NotReady,
            Self::NoBackend => ErrorKind::NoBackend,
            Self::Unsupported => ErrorKind::Unsupported,
            Self::UnknownProperty(_) => ErrorKind::UnknownProperty,
            Self::ReadOnly(_) => ErrorKind::ReadOnly,
            Self::NotReadable(_) => ErrorKind::NotReadable,
            Self::Blocked { .. } => ErrorKind::Blocked,
            Self::UnknownAction(_) => ErrorKind::UnknownAction,
            Self::UnknownMonitor(_) => ErrorKind::UnknownMonitor,
            Self::InvalidParam(_) => ErrorKind::InvalidParam,
            Self::Cancelled => ErrorKind::Cancelled,
            Self::InvalidValue => ErrorKind::InvalidValue,
            Self::Unavailable => ErrorKind::Unavailable,
            Self::ConnectionLost(_) => ErrorKind::ConnectionLost,
            Self::NoResponse => ErrorKind::NoResponse,
            Self::Rejected(_) => ErrorKind::Rejected,
            Self::Backend(_) => ErrorKind::Backend,
        }
    }

    /// ID of the property, action, monitor, or parameter this is about, if
    /// there is one.
    pub fn id(&self) -> Option<&Id> {
        match self {
            Self::UnknownProperty(id) | Self::ReadOnly(id) | Self::NotReadable(id) | Self::Blocked { id, .. } => {
                Some(id.as_id())
            },
            Self::UnknownAction(id) => Some(id.as_id()),
            Self::UnknownMonitor(id) => Some(id.as_id()),
            Self::InvalidParam(id) => Some(id.as_id()),
            _ => None,
        }
    }

    /// Whether the connection has been lost, after which the device needs to
    /// be connected again.
    pub fn is_connection_lost(&self) -> bool {
        matches!(self, Self::ConnectionLost(_))
    }

    /// Whether the device could not be reached: the connection has been lost,
    /// or it did not respond.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::ConnectionLost(_) | Self::NoResponse)
    }

    /// Treat a value that cannot be read as not known. Only fails if the
    /// connection has been lost.
    pub fn if_known<T>(result: Result<T, Self>) -> Result<Option<T>, Self> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(err) if err.is_connection_lost() => Err(err),
            Err(_) => Ok(None),
        }
    }
}


/// An [`Error`] as plain data, for passing it to other languages or programs.
/// Errors are also serialized like this.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ErrorInfo {
    pub kind: ErrorKind,

    /// Human-readable message.
    pub message: String,

    /// See [`Error::id`].
    pub id: Option<Id>,

    /// Why a setting cannot be changed right now, see [`Error::Blocked`].
    pub reason: Option<String>,
}

impl From<&Error> for ErrorInfo {
    fn from(err: &Error) -> Self {
        Self {
            kind: err.kind(),
            message: err.to_string(),
            id: err.id().cloned(),
            reason: match err {
                Error::Blocked { reason, .. } => Some(reason.clone()),
                _ => None,
            },
        }
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Error {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ErrorInfo::from(self).serialize(serializer)
    }
}


/// What went wrong, see the variants of [`Error`] with the same names. Can be
/// copied and compared, e.g. to choose a message to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
#[non_exhaustive]
pub enum ErrorKind {
    Bluetooth,
    NotAccepted,
    NotReady,
    NoBackend,
    Unsupported,
    UnknownProperty,
    ReadOnly,
    NotReadable,
    Blocked,
    UnknownAction,
    UnknownMonitor,
    InvalidParam,
    Cancelled,
    InvalidValue,
    Unavailable,
    ConnectionLost,
    NoResponse,
    Rejected,
    Backend,
}

impl ErrorKind {
    pub const ALL: [ErrorKind; 19] = [
        Self::Bluetooth,
        Self::NotAccepted,
        Self::NotReady,
        Self::NoBackend,
        Self::Unsupported,
        Self::UnknownProperty,
        Self::ReadOnly,
        Self::NotReadable,
        Self::Blocked,
        Self::UnknownAction,
        Self::UnknownMonitor,
        Self::InvalidParam,
        Self::Cancelled,
        Self::InvalidValue,
        Self::Unavailable,
        Self::ConnectionLost,
        Self::NoResponse,
        Self::Rejected,
        Self::Backend,
    ];

    /// Stable name, e.g. `connection-lost`, for use by scripts.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Bluetooth => "bluetooth",
            Self::NotAccepted => "not-accepted",
            Self::NotReady => "not-ready",
            Self::NoBackend => "no-backend",
            Self::Unsupported => "unsupported",
            Self::UnknownProperty => "unknown-property",
            Self::ReadOnly => "read-only",
            Self::NotReadable => "not-readable",
            Self::Blocked => "blocked",
            Self::UnknownAction => "unknown-action",
            Self::UnknownMonitor => "unknown-monitor",
            Self::InvalidParam => "invalid-param",
            Self::Cancelled => "cancelled",
            Self::InvalidValue => "invalid-value",
            Self::Unavailable => "unavailable",
            Self::ConnectionLost => "connection-lost",
            Self::NoResponse => "no-response",
            Self::Rejected => "rejected",
            Self::Backend => "backend",
        }
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl FromStr for ErrorKind {
    type Err = InvalidId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL.into_iter().find(|kind| kind.name() == s).ok_or_else(|| InvalidId(s.into()))
    }
}


impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bluetooth(err) => write!(f, "{err}"),
            Self::NotAccepted(err) => write!(f, "{err}, it may be in use by another app"),
            Self::NotReady => write!(f, "the device is not ready"),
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


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_kind() {
        let err = Error::Blocked { id: PropertyId::from_static("custom-eq"), reason: "Needs both earbuds.".into() };
        assert_eq!(err.kind(), ErrorKind::Blocked);
        assert_eq!(Error::ConnectionLost(None).kind().to_string(), "connection-lost");

        for kind in ErrorKind::ALL {
            assert_eq!(kind.name().parse(), Ok(kind));
        }
        assert!("other".parse::<ErrorKind>().is_err());
    }

    #[test]
    fn test_info() {
        let err = Error::Blocked { id: PropertyId::from_static("custom-eq"), reason: "Needs both earbuds.".into() };
        let info = ErrorInfo::from(&err);

        assert_eq!(info.kind, ErrorKind::Blocked);
        assert_eq!(info.message, "'custom-eq' cannot be changed right now: Needs both earbuds.");
        assert_eq!(info.id.as_deref(), Some("custom-eq"));
        assert_eq!(info.reason.as_deref(), Some("Needs both earbuds."));
    }

    #[test]
    fn test_if_known() {
        assert_eq!(Error::if_known(Ok(1)).unwrap(), Some(1));
        assert_eq!(Error::if_known::<i32>(Err(Error::NoResponse)).unwrap(), None);
        assert!(Error::if_known::<i32>(Err(Error::ConnectionLost(None))).is_err());
    }
}
