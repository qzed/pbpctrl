//! Backends for the supported vendors, each enabled by the feature of the
//! same name.

#[cfg(feature = "beyerdynamic")]
pub mod beyerdynamic;

#[cfg(feature = "googlepixel")]
pub mod googlepixel;

use std::sync::Arc;

use futures::{Stream, StreamExt};

use crate::{Backend, Error};


/// All backends included in this build.
#[allow(clippy::vec_init_then_push, unused_mut)]
pub fn builtin() -> Vec<Arc<dyn Backend>> {
    let mut backends: Vec<Arc<dyn Backend>> = Vec::new();

    #[cfg(feature = "googlepixel")]
    backends.push(Arc::new(googlepixel::GooglePixel));

    #[cfg(feature = "beyerdynamic")]
    backends.push(Arc::new(beyerdynamic::Beyerdynamic));

    backends
}


/// The error for a failed attempt to open a connection to the device.
#[allow(dead_code)]
fn connect_error(info: &rfcomm::DeviceInfo, err: rfcomm::Error) -> Error {
    use rfcomm::Error as E;

    match err {
        E::NotRunning | E::PermissionDenied | E::PoweredOff | E::ServiceNotFound(_) => Error::bluetooth(err),
        err if info.connected => Error::not_accepted(err),
        err => Error::bluetooth(err),
    }
}

/// Items of the stream up to and including the first error.
#[allow(dead_code)]
fn until_error<T, E>(stream: impl Stream<Item = Result<T, E>>) -> impl Stream<Item = Result<T, E>> {
    stream.scan(false, |failed, item| {
        if *failed {
            return std::future::ready(None);
        }

        *failed = item.is_err();
        std::future::ready(Some(item))
    })
}


#[cfg(test)]
mod test {
    use futures::StreamExt;

    use super::*;

    #[test]
    fn test_connect_error() {
        let mut info = rfcomm::DeviceInfo::default();

        // The device may just be turned off or out of range.
        assert!(matches!(connect_error(&info, rfcomm::Error::Timeout), Error::Bluetooth(_)));

        info.connected = true;
        let err = connect_error(&info, rfcomm::Error::Timeout);
        assert!(matches!(err, Error::NotAccepted(_)));
        assert_eq!(err.to_string(), "the device did not respond in time, it may be in use by another app");

        // Not caused by the device.
        assert!(matches!(connect_error(&info, rfcomm::Error::PermissionDenied), Error::Bluetooth(_)));
    }

    #[tokio::test]
    async fn test_until_error() {
        let items = futures::stream::iter([Ok(1), Err("lost"), Ok(2)]);
        let items: Vec<_> = super::until_error(items).collect().await;
        assert_eq!(items, [Ok(1), Err("lost")]);
    }
}
