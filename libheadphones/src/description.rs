//! Description of a connected device: what it is and which settings it has.

use crate::settings::SettingInfo;


/// Description of a connected device, see
/// [`Device::describe`](crate::Device::describe).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description {
    /// Vendor, e.g. `Google`.
    pub vendor: String,

    /// Model, e.g. `Pixel Buds Pro 2`.
    pub model: String,

    /// Whether the model is known to the vendor crate. Settings and offered
    /// values of unknown models are best guesses.
    pub model_known: bool,

    /// Earbuds or headphones, if known.
    pub form_factor: Option<FormFactor>,

    /// Settings supported by the device.
    pub settings: Vec<SettingInfo>,
}

impl Description {
    /// The setting with the given ID.
    pub fn setting(&self, id: &str) -> Option<&SettingInfo> {
        self.settings.iter().find(|s| s.id == id)
    }
}


/// Type of device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormFactor {
    /// Earbuds with a charging case.
    Earbuds,

    /// Headphones.
    Headphones,
}
