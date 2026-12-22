//! Changes reported by a device.

use crate::info::Battery;
use crate::value::Value;
use crate::PropertyId;


/// Change reported by a device, see `Device::changes`.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Change {
    /// A property has changed, e.g. via the controls of the device or another
    /// connected app. Only reported for properties with
    /// [`Access::notify`](crate::Access::notify), and possibly also for
    /// changes made via this connection. The value is `None` if it is not
    /// available anymore, e.g. while a bud is in the case.
    Property { id: PropertyId, value: Option<Value> },

    /// Battery levels have changed.
    Battery(Battery),

    /// Other information provided by the vendor crate, e.g. the playback
    /// state, as a human-readable label and value.
    // TODO: Replace by properties of the vendor crate.
    Other { label: String, value: String },
}
