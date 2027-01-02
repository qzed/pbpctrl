//! Bands of an EQ, see [`ValueKind::Gains`](crate::ValueKind::Gains).


/// Description of a band of an EQ.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EqBandInfo {
    /// Short human-readable name, e.g. `Bass` or `100 Hz`.
    pub label: String,

    /// Center or corner frequency in Hz, if known.
    pub frequency: Option<f32>,
}

impl EqBandInfo {
    /// Band named by its frequency, e.g. `100 Hz`.
    pub fn with_frequency(frequency: f32) -> Self {
        Self { label: frequency_label(frequency), frequency: Some(frequency) }
    }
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
    fn test_frequency_label() {
        assert_eq!(frequency_label(100.0), "100 Hz");
        assert_eq!(frequency_label(1500.0), "1.5 kHz");
        assert_eq!(frequency_label(8000.0), "8 kHz");
    }
}
