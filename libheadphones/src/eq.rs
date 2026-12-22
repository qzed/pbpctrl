//! Custom EQ.


/// What the custom EQ of a device offers, see
/// [`Features::equalizer`](crate::Features::equalizer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqualizerInfo {
    /// Lowest gain offered, in dB.
    pub min: f32,

    /// Highest gain offered, in dB.
    pub max: f32,

    /// Steps of the gains offered, in dB, if the vendor uses any.
    pub step: Option<f32>,

    /// Whether gains can be applied without storing them, see
    /// [`Device::preview_equalizer`](crate::Device::preview_equalizer).
    pub preview: bool,
}

impl EqualizerInfo {
    /// Whether the given gain is offered.
    pub fn contains(&self, gain: f32) -> bool {
        if !(self.min..=self.max).contains(&gain) {
            return false;
        }

        match self.step {
            Some(step) => {
                let steps = (gain - self.min) / step;
                (steps - steps.round()).abs() < 1e-3
            },
            None => true,
        }
    }
}


/// Band of the custom EQ.
#[derive(Debug, Clone, PartialEq)]
pub struct EqBand {
    /// Short human-readable name, e.g. `Bass` or `100 Hz`.
    pub label: String,

    /// Center or corner frequency in Hz, if known.
    pub frequency: Option<f32>,

    /// Gain in dB.
    pub gain: f32,
}

/// Name of a band by its frequency, e.g. `100 Hz` or `1.5 kHz`.
pub fn frequency_label(frequency: f32) -> String {
    if frequency >= 1000.0 {
        let khz = format!("{:.1}", frequency / 1000.0);
        format!("{} kHz", khz.trim_end_matches(".0"))
    } else {
        format!("{} Hz", frequency.round())
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_contains() {
        let info = EqualizerInfo { min: -6.0, max: 6.0, step: Some(0.5), preview: false };
        assert!(info.contains(-6.0));
        assert!(info.contains(2.5));
        assert!(!info.contains(2.4));
        assert!(!info.contains(6.5));

        let info = EqualizerInfo { step: None, ..info };
        assert!(info.contains(2.4));
    }

    #[test]
    fn test_frequency_label() {
        assert_eq!(frequency_label(100.0), "100 Hz");
        assert_eq!(frequency_label(1500.0), "1.5 kHz");
        assert_eq!(frequency_label(8000.0), "8 kHz");
    }
}
