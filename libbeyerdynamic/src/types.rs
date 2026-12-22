//! Types of the information provided by the device.

use std::fmt;
use std::time::Duration;

use num_enum::{FromPrimitive, IntoPrimitive};


/// Error returned when a payload cannot be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPayload;

impl fmt::Display for InvalidPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid payload")
    }
}

impl std::error::Error for InvalidPayload {}


/// Model of the device, as reported by the device type command.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum Model {
    Amiron300 = 2,

    /// According to PairFree, untested.
    Aventho300 = 3,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl Model {
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        match payload {
            [id, ..] => Ok(Self::from_primitive(*id)),
            [] => Err(InvalidPayload),
        }
    }
}

impl fmt::Display for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Amiron300 => write!(f, "AMIRON 300"),
            Self::Aventho300 => write!(f, "AVENTHO 300"),
            Self::Unknown(id) => write!(f, "unknown ({id})"),
        }
    }
}


/// Battery levels in percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Battery {
    /// Headphones with a single battery. Untested.
    Headset { level: u8 },

    /// Earbuds with charging case.
    Earbuds { left: u8, right: u8, case: u8 },
}

impl Battery {
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        match *payload {
            [level] => Ok(Self::Headset { level }),
            [left, right, case] => Ok(Self::Earbuds { left, right, case }),
            _ => Err(InvalidPayload),
        }
    }
}


/// Remaining battery time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemainingTime {
    /// Headphones with a single battery. Untested.
    Headset { time: Duration },

    /// Earbuds.
    Earbuds { left: Duration, right: Duration },
}

impl RemainingTime {
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        // Each value is encoded as hours and minutes.
        fn time(hours: u8, minutes: u8) -> Duration {
            Duration::from_secs(hours as u64 * 3600 + minutes as u64 * 60)
        }

        match *payload {
            [h, m] => Ok(Self::Headset { time: time(h, m) }),
            [lh, lm, rh, rm] => Ok(Self::Earbuds { left: time(lh, lm), right: time(rh, rm) }),
            _ => Err(InvalidPayload),
        }
    }
}


/// Firmware version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FirmwareVersion {
    pub major: u8,
    pub minor: u8,
    pub patch: u8,
}

impl FirmwareVersion {
    /// Decode the list of firmware versions. On the AMIRON 300, the first two
    /// are those of the left and right bud, the meaning of the third one is
    /// unknown.
    pub fn decode_list(payload: &[u8]) -> Result<Vec<Self>, InvalidPayload> {
        let (versions, rest) = payload.as_chunks::<3>();
        if !rest.is_empty() {
            return Err(InvalidPayload);
        }

        let versions = versions.iter()
            .map(|&[major, minor, patch]| Self { major, minor, patch })
            .collect();

        Ok(versions)
    }
}

impl fmt::Display for FirmwareVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}


/// Decode the serial numbers.
///
/// Earbuds (AMIRON 300) send one serial number per bud, each prefixed by its
/// length including a NUL terminator. Headphones (AVENTHO 300) send a single
/// serial number as plain string. Distinguish both by the first byte, which
/// is a printable character only for the plain string.
pub fn decode_serial_numbers(payload: &[u8]) -> Result<Vec<String>, InvalidPayload> {
    match payload.first() {
        Some(c) if c.is_ascii_graphic() => {
            let data = payload.strip_suffix(&[0]).unwrap_or(payload);
            Ok(vec![String::from_utf8_lossy(data).into_owned()])
        },
        _ => decode_string_list(payload),
    }
}

/// Decode a list of strings, each prefixed by its length (including a NUL
/// terminator).
fn decode_string_list(payload: &[u8]) -> Result<Vec<String>, InvalidPayload> {
    let mut strings = Vec::new();
    let mut rest = payload;

    while let [len, tail @ ..] = rest {
        let len = *len as usize;
        if tail.len() < len {
            return Err(InvalidPayload);
        }

        let (data, tail) = tail.split_at(len);
        let data = data.strip_suffix(&[0]).unwrap_or(data);
        strings.push(String::from_utf8_lossy(data).into_owned());
        rest = tail;
    }

    Ok(strings)
}


/// Noise control mode.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum AncMode {
    Off = 0,
    Transparency = 1,
    Anc = 2,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl AncMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Transparency => "transparency",
            Self::Anc => "anc",
            Self::Unknown(_) => "unknown",
        }
    }
}

impl fmt::Display for AncMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(x) => write!(f, "unknown ({x})"),
            _ => write!(f, "{}", self.as_str()),
        }
    }
}


/// EQ preset. Names according to PairFree.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum EqPreset {
    Off = 0,
    Custom = 5,
    Bass = 6,
    Smooth = 7,
    Loudness = 8,
    Neutral = 9,
    Speech = 10,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl EqPreset {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Custom => "custom",
            Self::Bass => "bass",
            Self::Smooth => "smooth",
            Self::Loudness => "loudness",
            Self::Neutral => "neutral",
            Self::Speech => "speech",
            Self::Unknown(_) => "unknown",
        }
    }
}

impl fmt::Display for EqPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(x) => write!(f, "unknown ({x})"),
            _ => write!(f, "{}", self.as_str()),
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;

    // Payloads as received from an AMIRON 300.

    #[test]
    fn test_battery() {
        assert_eq!(Battery::decode(&[0x5f, 0x5a, 0x19]), Ok(Battery::Earbuds { left: 95, right: 90, case: 25 }));
        assert_eq!(Battery::decode(&[]), Err(InvalidPayload));
    }

    #[test]
    fn test_remaining_time() {
        let time = RemainingTime::decode(&[0x09, 0x1e, 0x09, 0x00]).unwrap();

        assert_eq!(time, RemainingTime::Earbuds {
            left: Duration::from_secs(9 * 3600 + 30 * 60),
            right: Duration::from_secs(9 * 3600),
        });
    }

    #[test]
    fn test_firmware() {
        let versions = FirmwareVersion::decode_list(&[3, 2, 1, 3, 2, 1, 0, 0, 0]).unwrap();
        let versions: Vec<String> = versions.iter().map(|v| v.to_string()).collect();

        assert_eq!(versions, ["3.2.1", "3.2.1", "0.0.0"]);
        assert_eq!(FirmwareVersion::decode_list(&[3, 2]), Err(InvalidPayload));
    }

    #[test]
    fn test_strings() {
        let payload = b"\x0f10009340012966\0\x0f10009340012966\0";
        let strings = decode_string_list(payload).unwrap();

        assert_eq!(strings, ["10009340012966", "10009340012966"]);
        assert_eq!(decode_string_list(b"\x05abc"), Err(InvalidPayload));
    }

    #[test]
    fn test_serial_numbers() {
        let payload = b"\x0f10009340012966\0\x0f10009340012966\0";
        assert_eq!(decode_serial_numbers(payload).unwrap(), ["10009340012966", "10009340012966"]);

        let payload = b"10009810013450";
        assert_eq!(decode_serial_numbers(payload).unwrap(), ["10009810013450"]);

        assert_eq!(decode_serial_numbers(b"").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn test_model() {
        assert_eq!(Model::decode(&[0x02]), Ok(Model::Amiron300));
        assert_eq!(Model::decode(&[0x03]), Ok(Model::Aventho300));
        assert_eq!(Model::decode(&[0x42]), Ok(Model::Unknown(0x42)));
    }
}
