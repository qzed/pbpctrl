//! Custom EQ of the AVENTHO 300.
//!
//! The AVENTHO 300 uses Qualcomm's Music Processing feature (vendor `0x001d`,
//! feature 5) for the bands of the custom EQ, while the EQ preset, including
//! selecting the custom EQ, is set via [`SettingValue::EqPreset`].
//!
//! The device stores a single custom curve. Presets saved in the beyerdynamic
//! app only exist in the app: When the app connects and finds a curve that
//! does not match any of its presets, it creates a new one for it.
//!
//! [`SettingValue::EqPreset`]: crate::settings::SettingValue::EqPreset

use std::fmt;

use gaia::VendorId;
use num_enum::{FromPrimitive, IntoPrimitive};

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

/// Gain range offered by the app, in dB. The app uses steps of 0.5 dB.
pub const GAIN_RANGE: std::ops::RangeInclusive<f32> = -6.0..=6.0;

/// Units of gain and Q values per dB and per 1, respectively.
const GAIN_SCALE: f32 = 60.0;
const Q_SCALE: f32 = 4096.0;


/// Filter type of a band. Names inferred from the band layout (low shelf,
/// peaking, ..., high shelf).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum FilterType {
    LowShelf = 0x0a,
    HighShelf = 0x0b,
    Peaking = 0x0d,

    #[num_enum(catch_all)]
    Unknown(u8),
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Band {
    /// Center or corner frequency in Hz.
    pub frequency: u16,

    /// Q in units of 1/4096.
    pub q_raw: u16,

    pub filter: FilterType,

    /// Gain in units of 1/60 dB.
    pub gain_raw: i16,
}

impl Band {
    pub fn q(&self) -> f32 {
        self.q_raw as f32 / Q_SCALE
    }

    /// Gain in dB.
    pub fn gain(&self) -> f32 {
        self.gain_raw as f32 / GAIN_SCALE
    }

    /// Decode a list of bands, as returned when reading bands
    /// `<first> <last>`.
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
                frequency: u16::from_be_bytes([f0, f1]),
                q_raw: u16::from_be_bytes([q0, q1]),
                filter: FilterType::from_primitive(ty),
                gain_raw: i16::from_be_bytes([g0, g1]),
            })
            .collect();

        Ok(bands)
    }
}

impl fmt::Display for Band {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} Hz, {}, Q {:.3}: {:+.1} dB", self.frequency, self.filter, self.q(), self.gain())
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

        assert_eq!(frequencies, [150, 250, 1000, 4000, 8000]);
        assert_eq!(bands[0].filter, FilterType::LowShelf);
        assert_eq!(bands[2].filter, FilterType::Peaking);
        assert_eq!(bands[4].filter, FilterType::HighShelf);
        assert_eq!(bands[0].gain(), 6.0);
        assert_eq!(bands[4].gain(), -1.5);
        assert!((bands[1].q() - 0.707).abs() < 0.001);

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
