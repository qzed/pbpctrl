//! Custom EQ.
//!
//! The EQ preset, including selecting the custom EQ, is set via
//! [`SettingValue::EqPreset`], while the bands of the custom EQ are accessed
//! via the protocols of the chip vendors:
//!
//! - The AVENTHO 300 uses Qualcomm's Music Processing feature (vendor
//!   `0x001d`, feature 5). Gains are written band by band and stored right
//!   away.
//! - The AMIRON 300 uses Airoha's PEQ via RACE (see the `airoha` crate),
//!   where the client calculates the filter coefficients. Curves are either
//!   applied without storing them, or stored, which requires writing them to
//!   both buds.
//!
//! Devices store a single custom curve. Presets saved in the beyerdynamic
//! app only exist in the app: When the app connects and finds a curve that
//! does not match any of its presets, it creates a new one for it.
//!
//! [`SettingValue::EqPreset`]: crate::settings::SettingValue::EqPreset

use std::fmt;

use gaia::VendorId;

use crate::types::InvalidPayload;


/// Qualcomm's GAIA vendor ID.
pub const VENDOR: VendorId = VendorId(0x001d);

/// Qualcomm's Music Processing feature.
pub const FEATURE: u8 = 0x05;

pub(crate) mod cmd {
    pub const BAND_COUNT: u8 = 0x04;
    pub const BANDS: u8 = 0x05;
    pub const SET_GAINS: u8 = 0x06;
}

/// Gain range offered by the app, in dB, see [`GAIN_STEP`].
pub const GAIN_RANGE: std::ops::RangeInclusive<f32> = -6.0..=6.0;

/// Steps of the gains offered by the app, in dB.
pub const GAIN_STEP: f32 = 0.5;

/// Center or corner frequencies of the bands of the custom EQ of the AMIRON
/// 300 and AVENTHO 300, in Hz: a low shelf, three peaking filters, and a
/// high shelf. See [`Model::custom_eq_frequencies`].
///
/// [`Model::custom_eq_frequencies`]: crate::types::Model::custom_eq_frequencies
pub const FREQUENCIES: [f32; 5] = [150.0, 250.0, 1000.0, 4000.0, 8000.0];

/// Units of gain and Q values per dB and per 1, respectively, on the AVENTHO
/// 300.
const GAIN_SCALE: f32 = 60.0;
const Q_SCALE: f32 = 4096.0;


/// Filter type of a band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterType {
    LowShelf,
    Peaking,
    HighShelf,

    /// Other type, with the value used by the device.
    Unknown(u8),
}

impl FilterType {
    /// Type values used by Qualcomm's Music Processing. Names inferred from
    /// the band layout (low shelf, peaking, ..., high shelf).
    fn from_qualcomm(value: u8) -> Self {
        match value {
            0x0a => Self::LowShelf,
            0x0b => Self::HighShelf,
            0x0d => Self::Peaking,
            v => Self::Unknown(v),
        }
    }

    pub(crate) fn from_airoha(value: airoha::peq::FilterType) -> Self {
        match value {
            airoha::peq::FilterType::LowShelf => Self::LowShelf,
            airoha::peq::FilterType::Peaking => Self::Peaking,
            airoha::peq::FilterType::HighShelf => Self::HighShelf,
            airoha::peq::FilterType::Unknown(v) => Self::Unknown(v),
        }
    }
}

impl fmt::Display for FilterType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LowShelf => write!(f, "low shelf"),
            Self::HighShelf => write!(f, "high shelf"),
            Self::Peaking => write!(f, "peaking"),
            Self::Unknown(value) => write!(f, "unknown (0x{value:02x})"),
        }
    }
}


/// Band of the custom EQ.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    /// Center or corner frequency in Hz.
    pub frequency: f32,

    pub q: f32,

    pub filter: FilterType,

    /// Gain in dB.
    pub gain: f32,
}

impl Band {
    /// Decode a list of bands, as returned by the AVENTHO 300 when reading
    /// bands `<first> <last>`.
    pub fn decode_list(payload: &[u8]) -> Result<Vec<Band>, InvalidPayload> {
        let [first, last, data @ ..] = payload else {
            return Err(InvalidPayload);
        };

        let (bands, rest) = data.as_chunks::<7>();
        if last < first || bands.len() != (last - first) as usize + 1 || !rest.is_empty() {
            return Err(InvalidPayload);
        }

        let bands = bands.iter()
            .map(|&[f0, f1, q0, q1, ty, g0, g1]| Band {
                frequency: u16::from_be_bytes([f0, f1]) as f32,
                q: u16::from_be_bytes([q0, q1]) as f32 / Q_SCALE,
                filter: FilterType::from_qualcomm(ty),
                gain: i16::from_be_bytes([g0, g1]) as f32 / GAIN_SCALE,
            })
            .collect();

        Ok(bands)
    }
}

impl fmt::Display for Band {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} Hz, {}, Q {:.3}: {:+.1} dB", self.frequency, self.filter, self.q, self.gain)
    }
}


/// Encode the payload for setting the gain of a single band, in dB. Fails for
/// gains outside of [`GAIN_RANGE`].
pub fn encode_gain(band: u8, gain: f32) -> Option<Vec<u8>> {
    if !GAIN_RANGE.contains(&gain) {
        return None;
    }

    let gain = (gain * GAIN_SCALE).round() as i16;

    let mut payload = vec![band, band];
    payload.extend_from_slice(&gain.to_be_bytes());
    Some(payload)
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_decode() {
        // As read from an AVENTHO 300, with the first band at +6 dB.
        let payload = [
            0x00, 0x04,
            0x00, 0x96, 0x0b, 0x4f, 0x0a, 0x01, 0x68,
            0x00, 0xfa, 0x0b, 0x4f, 0x0d, 0x00, 0x00,
            0x03, 0xe8, 0x0b, 0x4f, 0x0d, 0x00, 0x00,
            0x0f, 0xa0, 0x0b, 0x4f, 0x0d, 0x00, 0x00,
            0x1f, 0x40, 0x0b, 0x4f, 0x0b, 0xff, 0xa6,
        ];

        let bands = Band::decode_list(&payload).unwrap();
        let frequencies: Vec<_> = bands.iter().map(|b| b.frequency).collect();

        assert_eq!(frequencies, [150.0, 250.0, 1000.0, 4000.0, 8000.0]);
        assert_eq!(bands[0].filter, FilterType::LowShelf);
        assert_eq!(bands[2].filter, FilterType::Peaking);
        assert_eq!(bands[4].filter, FilterType::HighShelf);
        assert_eq!(bands[0].gain, 6.0);
        assert_eq!(bands[4].gain, -1.5);
        assert!((bands[1].q - 0.707).abs() < 0.001);

        // Single band, as read with `00 00`.
        let single = [0x00, 0x00, 0x00, 0x96, 0x0b, 0x4f, 0x0a, 0x00, 0x00];
        assert_eq!(Band::decode_list(&single).unwrap().len(), 1);

        // Band count does not match the range.
        assert_eq!(Band::decode_list(&payload[..9]), Err(InvalidPayload));
        assert_eq!(Band::decode_list(&payload[..10]), Err(InvalidPayload));
        assert_eq!(Band::decode_list(&[0x00, 0x01, 0x00]), Err(InvalidPayload));
        assert_eq!(Band::decode_list(&[]), Err(InvalidPayload));
    }

    #[test]
    fn test_encode() {
        // Example from PairFree: band 2 at -1.5 dB.
        assert_eq!(encode_gain(2, -1.5), Some(vec![0x02, 0x02, 0xff, 0xa6]));
        assert_eq!(encode_gain(0, 6.0), Some(vec![0x00, 0x00, 0x01, 0x68]));
        assert_eq!(encode_gain(0, 6.5), None);
        assert_eq!(encode_gain(0, f32::NAN), None);
    }
}
