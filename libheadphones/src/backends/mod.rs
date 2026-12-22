//! Backends for the supported vendors, each enabled by the feature of the
//! same name.

#[cfg(feature = "beyerdynamic")]
pub mod beyerdynamic;

#[cfg(feature = "googlepixel")]
pub mod googlepixel;

use std::sync::Arc;

use futures::{Stream, StreamExt};

use crate::Backend;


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

    #[tokio::test]
    async fn test_until_error() {
        let items = futures::stream::iter([Ok(1), Err("lost"), Ok(2)]);
        let items: Vec<_> = super::until_error(items).collect().await;
        assert_eq!(items, [Ok(1), Err("lost")]);
    }
}
