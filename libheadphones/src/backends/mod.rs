//! Backends for the supported vendors, each enabled by the feature of the
//! same name.

#[cfg(feature = "beyerdynamic")]
pub mod beyerdynamic;

#[cfg(feature = "googlepixel")]
pub mod googlepixel;

use std::sync::Arc;

use crate::Backend;


/// All backends included in this build.
#[allow(clippy::vec_init_then_push)]
pub fn builtin() -> Vec<Arc<dyn Backend>> {
    let mut backends: Vec<Arc<dyn Backend>> = Vec::new();

    #[cfg(feature = "googlepixel")]
    backends.push(Arc::new(googlepixel::GooglePixel));

    #[cfg(feature = "beyerdynamic")]
    backends.push(Arc::new(beyerdynamic::Beyerdynamic));

    backends
}
