//! Changes reported by a device.

use crate::info::Battery;
use crate::settings::Value;
use crate::SettingId;


/// Change reported by a device, see [`Device::events`](crate::Device::events).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum Event {
    /// A setting has changed, e.g. via the controls of the device or another
    /// connected app. Also reported for changes made via this connection.
    Setting { id: SettingId, value: Value },

    /// Battery levels have changed.
    Battery(Battery),

    /// Buds have been put into or taken out of the case.
    Placement { left_in_case: bool, right_in_case: bool },

    /// Other information provided by the vendor crate, e.g. the playback
    /// state, as a human-readable label and value.
    Other { label: String, value: String },
}
