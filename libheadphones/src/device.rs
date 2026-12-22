//! Access to a connected device.

use std::any::Any;


/// A connected device.
pub trait Device: Send + Sync {
    /// ID of the backend used for this device, see
    /// [`Backend::id`](crate::Backend::id).
    fn backend(&self) -> &'static str;

    /// The service of the vendor crate, for features not covered here.
    /// Downcast it to the service type of the backend, e.g.
    /// `googlepixel::Service`.
    fn vendor(&self) -> &dyn Any;
}
