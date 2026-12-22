//! Description of a connected device: what it is and which settings it has.

use std::fmt;

use crate::settings::SettingInfo;


/// Description of a connected device, see
/// [`Device::describe`](crate::Device::describe).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description {
    /// Vendor, e.g. `Google`.
    pub vendor: String,

    /// Model, e.g. `Pixel Buds Pro 2`. Settings and offered values of
    /// unknown models are best guesses.
    pub model: Model,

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


/// Model of a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Model {
    /// Name of the model, e.g. `Pixel Buds Pro 2`.
    Known(String),

    /// Model the backend does not know, with the ID the device reported,
    /// e.g. a number, to identify it in bug reports.
    Unknown(String),
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Known(name) => write!(f, "{name}"),
            Self::Unknown(id) => write!(f, "unknown ({id})"),
        }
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


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_model() {
        assert_eq!(Model::Known("AMIRON 300".into()).to_string(), "AMIRON 300");
        assert_eq!(Model::Unknown("9".into()).to_string(), "unknown (9)");
    }
}
