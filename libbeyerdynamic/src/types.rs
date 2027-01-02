//! Types of the information provided by the device.

use std::fmt;
use std::time::Duration;

use num_enum::{FromPrimitive, IntoPrimitive};

use crate::controls::Side;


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

    /// Whether the custom EQ can be read and stored on this model, see
    /// [`Service::custom_eq`](crate::Service::custom_eq).
    pub fn has_custom_eq(&self) -> bool {
        matches!(self, Self::Amiron300 | Self::Aventho300)
    }

    /// Center or corner frequencies of the bands of the custom EQ, in Hz,
    /// from low to high, or `None` if the model has no custom EQ. The device
    /// reports the same bands, see [`Service::custom_eq`].
    ///
    /// [`Service::custom_eq`]: crate::Service::custom_eq
    pub fn custom_eq_frequencies(&self) -> Option<&'static [f32]> {
        self.has_custom_eq().then_some(&crate::eq::FREQUENCIES[..])
    }

    /// Gains of an EQ preset in dB, one for each band of the custom EQ, see
    /// [`Self::custom_eq_frequencies`]. `None` if they are not known, or for
    /// the custom EQ. Only known for the AMIRON 300.
    pub fn eq_preset_gains(&self, preset: EqPreset) -> Option<&'static [f32]> {
        match self {
            Self::Amiron300 => crate::eq::amiron_preset_gains(preset),
            _ => None,
        }
    }

    /// Whether a custom EQ curve can be applied without storing it on this
    /// model, see [`Service::preview_custom_eq`](crate::Service::preview_custom_eq).
    pub fn can_preview_custom_eq(&self) -> bool {
        matches!(self, Self::Amiron300)
    }

    /// Whether this model are earbuds with a charging case, or headphones.
    /// `None` for unknown models.
    pub fn is_earbuds(&self) -> Option<bool> {
        match self {
            Self::Amiron300 => Some(true),
            Self::Aventho300 => Some(false),
            Self::Unknown(_) => None,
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


/// Value sent for buds that are not available, e.g. while restarting.
const UNAVAILABLE: u8 = 0xff;

/// Battery levels in percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Battery {
    /// Headphones with a single battery.
    Headset { level: u8 },

    /// Earbuds with charging case. `None` if not available, e.g. while the
    /// bud is restarting.
    Earbuds { left: Option<u8>, right: Option<u8>, case: Option<u8> },
}

impl Battery {
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        let level = |l: u8| Some(l).filter(|l| *l != UNAVAILABLE);

        match *payload {
            [level] => Ok(Self::Headset { level }),
            [l, r, c] => Ok(Self::Earbuds { left: level(l), right: level(r), case: level(c) }),
            _ => Err(InvalidPayload),
        }
    }

    /// Whether the bud on the given side can be reached, i.e. its level is
    /// known. Always the case for headphones.
    pub fn is_reachable(&self, side: Side) -> bool {
        match (self, side) {
            (Self::Earbuds { left, .. }, Side::Left) => left.is_some(),
            (Self::Earbuds { right, .. }, Side::Right) => right.is_some(),
            (Self::Earbuds { .. }, Side::Unknown(_)) => false,
            (Self::Headset { .. }, _) => true,
        }
    }
}


/// Remaining battery time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemainingTime {
    /// Headphones with a single battery.
    Headset { time: Duration },

    /// Earbuds. `None` if not available, e.g. while the bud is restarting.
    Earbuds { left: Option<Duration>, right: Option<Duration> },
}

impl RemainingTime {
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        // Each value is encoded as hours and minutes.
        fn time(hours: u8, minutes: u8) -> Option<Duration> {
            if hours == UNAVAILABLE && minutes == UNAVAILABLE {
                return None;
            }

            Some(Duration::from_secs(hours as u64 * 3600 + minutes as u64 * 60))
        }

        match *payload {
            [h, m] => Ok(Self::Headset { time: time(h, m).ok_or(InvalidPayload)? }),
            [lh, lm, rh, rm] => Ok(Self::Earbuds { left: time(lh, lm), right: time(rh, rm) }),
            _ => Err(InvalidPayload),
        }
    }
}


/// Color of the device, and which buds are connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorInfo {
    pub color: Color,

    /// Connected buds. Always both on headphones.
    pub connected: ConnectedBuds,
}

impl ColorInfo {
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        match *payload {
            [color, connected, ..] => Ok(Self {
                color: Color::from_primitive(color),
                connected: ConnectedBuds::from_primitive(connected),
            }),
            _ => Err(InvalidPayload),
        }
    }
}

/// Color of the device, which is black or a light one on all known models, see
/// [`Color::name`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum Color {
    Black = 0,

    /// Called white in the app.
    Light = 1,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl Color {
    /// Name of this color, as the given model is sold. `None` if not known.
    pub fn name(&self, model: Model) -> Option<&'static str> {
        match (self, model) {
            (Self::Black, _) => Some("Black"),
            (Self::Light, Model::Amiron300) => Some("Cream"),
            (Self::Light, Model::Aventho300) => Some("Nordic Grey"),
            (Self::Light, Model::Unknown(_)) => Some("White"),
            (Self::Unknown(_), _) => None,
        }
    }
}

/// Buds that are connected.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum ConnectedBuds {
    Left = 1,
    Right = 2,
    Both = 3,

    #[num_enum(catch_all)]
    Unknown(u8),
}


/// Firmware version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FirmwareVersion {
    pub major: u8,
    pub minor: u8,
    pub patch: u8,
}

impl FirmwareVersion {
    /// Decode the raw list of firmware versions, see [`Firmware`].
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

/// Firmware versions of the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Firmware {
    /// Headphones (AVENTHO 300), which report their version followed by two
    /// unused entries (0.0.0).
    Headset { version: FirmwareVersion },

    /// Earbuds (AMIRON 300), which report the versions of the left bud, the
    /// right bud, and the case. `None` if not known, reported as 0.0.0, e.g.
    /// for the case before the buds have been in it, or as 208.208.208 for a
    /// bud that cannot be reached, e.g. while in the closed case.
    Earbuds {
        left: Option<FirmwareVersion>,
        right: Option<FirmwareVersion>,
        case: Option<FirmwareVersion>,
    },
}

impl Firmware {
    pub fn decode(model: Model, payload: &[u8]) -> Result<Self, InvalidPayload> {
        let versions = FirmwareVersion::decode_list(payload)?;
        let known = |v: &FirmwareVersion| {
            Some(*v).filter(|v| *v != FirmwareVersion::UNKNOWN && *v != FirmwareVersion::UNREACHABLE)
        };

        match (model, &versions[..]) {
            (Model::Amiron300, [left, right, case, ..]) => Ok(Self::Earbuds {
                left: known(left),
                right: known(right),
                case: known(case),
            }),
            (_, [version, ..]) => Ok(Self::Headset { version: *version }),
            (_, []) => Err(InvalidPayload),
        }
    }
}

impl fmt::Display for Firmware {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let version = |v: &Option<FirmwareVersion>| v.map(|v| v.to_string()).unwrap_or_else(|| "-".into());

        match self {
            Self::Headset { version } => write!(f, "{version}"),
            Self::Earbuds { left, right, case } => {
                write!(f, "{} (left), {} (right), {} (case)", version(left), version(right), version(case))
            },
        }
    }
}

impl FirmwareVersion {
    /// Version reported for unknown or unused entries.
    pub const UNKNOWN: Self = Self { major: 0, minor: 0, patch: 0 };

    /// Version reported for a bud that cannot be reached, e.g. while in the
    /// closed case.
    pub const UNREACHABLE: Self = Self { major: 0xd0, minor: 0xd0, patch: 0xd0 };
}

impl fmt::Display for FirmwareVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}


/// Serial numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SerialNumbers {
    /// Headphones with a single serial number.
    Headset { serial: String },

    /// Earbuds with one serial number per bud. `None` for a bud that cannot
    /// be reached, e.g. while in the closed case.
    Earbuds { left: Option<String>, right: Option<String> },
}

impl SerialNumbers {
    /// Decode the serial numbers.
    ///
    /// Earbuds (AMIRON 300) send one serial number per bud, left first, each
    /// prefixed by its length including a NUL terminator. For a bud that
    /// cannot be reached, its part is all zeros, as long as that of the
    /// other bud. Headphones (AVENTHO 300) send a single serial number as
    /// plain string. Distinguish both by the first byte, which is a printable
    /// character only for the plain string.
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        match payload.first() {
            Some(c) if c.is_ascii_graphic() => {
                let data = payload.strip_suffix(&[0]).unwrap_or(payload);
                Ok(Self::Headset { serial: String::from_utf8_lossy(data).into_owned() })
            },
            Some(_) => Self::decode_earbuds(payload),
            None => Err(InvalidPayload),
        }
    }

    fn decode_earbuds(payload: &[u8]) -> Result<Self, InvalidPayload> {
        let known = |s: String| (!s.is_empty()).then_some(s);

        if let Ok(Ok([left, right])) = decode_string_list(payload).map(<[String; 2]>::try_from) {
            return Ok(Self::Earbuds { left: known(left), right: known(right) });
        }

        // A bud that cannot be reached has a part of zeros instead.
        if !payload.len().is_multiple_of(2) {
            return Err(InvalidPayload);
        }

        let part = |data: &[u8]| {
            if data.iter().all(|b| *b == 0) {
                return Ok(None);
            }

            match <[String; 1]>::try_from(decode_string_list(data)?) {
                Ok([serial]) => Ok(known(serial)),
                Err(_) => Err(InvalidPayload),
            }
        };

        let (left, right) = payload.split_at(payload.len() / 2);
        Ok(Self::Earbuds { left: part(left)?, right: part(right)? })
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
    /// All known presets, including the custom EQ.
    pub const ALL: [Self; 7] = [
        Self::Off, Self::Bass, Self::Smooth, Self::Loudness, Self::Neutral, Self::Speech, Self::Custom,
    ];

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

    #[test]
    fn test_custom_eq_frequencies() {
        assert_eq!(Model::Amiron300.custom_eq_frequencies().map(<[f32]>::len), Some(5));
        assert_eq!(Model::Aventho300.custom_eq_frequencies().map(<[f32]>::len), Some(5));
        assert_eq!(Model::Unknown(9).custom_eq_frequencies(), None);
    }

    // Payloads as received from an AMIRON 300.

    #[test]
    fn test_battery() {
        let battery = Battery::Earbuds { left: Some(95), right: Some(90), case: Some(25) };
        assert_eq!(Battery::decode(&[0x5f, 0x5a, 0x19]), Ok(battery));
        assert_eq!(Battery::decode(&[]), Err(InvalidPayload));

        // Sent while the right bud is restarting.
        let battery = Battery::Earbuds { left: Some(95), right: None, case: Some(100) };
        assert_eq!(Battery::decode(&[0x5f, 0xff, 0x64]), Ok(battery));

        // AVENTHO 300
        assert_eq!(Battery::decode(&[0x50]), Ok(Battery::Headset { level: 80 }));
    }

    #[test]
    fn test_remaining_time() {
        let time = RemainingTime::decode(&[0x09, 0x1e, 0x09, 0x00]).unwrap();

        assert_eq!(time, RemainingTime::Earbuds {
            left: Some(Duration::from_secs(9 * 3600 + 30 * 60)),
            right: Some(Duration::from_secs(9 * 3600)),
        });

        let time = RemainingTime::decode(&[0x09, 0x1e, 0xff, 0xff]).unwrap();
        assert_eq!(time, RemainingTime::Earbuds {
            left: Some(Duration::from_secs(9 * 3600 + 30 * 60)),
            right: None,
        });

        // AVENTHO 300
        let time = RemainingTime::decode(&[0x26, 0x00]).unwrap();
        assert_eq!(time, RemainingTime::Headset { time: Duration::from_secs(38 * 3600) });
    }

    #[test]
    fn test_color() {
        let color = ColorInfo { color: Color::Black, connected: ConnectedBuds::Both };
        assert_eq!(ColorInfo::decode(&[0x00, 0x03]), Ok(color));
        assert_eq!(ColorInfo::decode(&[0x07, 0x01]).unwrap().color, Color::Unknown(7));
        assert_eq!(ColorInfo::decode(&[0x00]), Err(InvalidPayload));

        assert_eq!(Color::Black.name(Model::Amiron300), Some("Black"));
        assert_eq!(Color::Light.name(Model::Amiron300), Some("Cream"));
        assert_eq!(Color::Light.name(Model::Aventho300), Some("Nordic Grey"));
        assert_eq!(Color::Unknown(7).name(Model::Amiron300), None);
    }

    #[test]
    fn test_firmware() {
        let versions = FirmwareVersion::decode_list(&[3, 2, 1, 3, 2, 1, 0, 0, 0]).unwrap();
        let versions: Vec<String> = versions.iter().map(|v| v.to_string()).collect();

        assert_eq!(versions, ["3.2.1", "3.2.1", "0.0.0"]);
        assert_eq!(FirmwareVersion::decode_list(&[3, 2]), Err(InvalidPayload));

        let v = |major, minor, patch| FirmwareVersion { major, minor, patch };

        // AMIRON 300, with and without the case being known.
        let firmware = Firmware::decode(Model::Amiron300, &[3, 2, 1, 3, 2, 1, 2, 5, 0]).unwrap();
        assert_eq!(firmware, Firmware::Earbuds {
            left: Some(v(3, 2, 1)), right: Some(v(3, 2, 1)), case: Some(v(2, 5, 0)),
        });
        assert_eq!(firmware.to_string(), "3.2.1 (left), 3.2.1 (right), 2.5.0 (case)");

        let firmware = Firmware::decode(Model::Amiron300, &[3, 2, 1, 3, 2, 1, 0, 0, 0]).unwrap();
        assert!(matches!(firmware, Firmware::Earbuds { case: None, .. }));

        // With the left bud in the case.
        let firmware = Firmware::decode(Model::Amiron300, &[0xd0, 0xd0, 0xd0, 3, 2, 1, 0, 0, 0]).unwrap();
        assert_eq!(firmware, Firmware::Earbuds { left: None, right: Some(v(3, 2, 1)), case: None });

        // AVENTHO 300.
        let firmware = Firmware::decode(Model::Aventho300, &[1, 0, 24, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(firmware, Firmware::Headset { version: v(1, 0, 24) });
        assert_eq!(Firmware::decode(Model::Aventho300, &[]), Err(InvalidPayload));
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
        let payload = b"\x0f10009340012966\0\x0f10009340012967\0";
        let serials = SerialNumbers::Earbuds {
            left: Some("10009340012966".into()),
            right: Some("10009340012967".into()),
        };
        assert_eq!(SerialNumbers::decode(payload), Ok(serials));

        // Sent with the left bud in the case.
        let payload = b"\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x0f10009340012966\0";
        let serials = SerialNumbers::Earbuds { left: None, right: Some("10009340012966".into()) };
        assert_eq!(SerialNumbers::decode(payload), Ok(serials));

        let payload = b"\x0f10009340012966\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let serials = SerialNumbers::Earbuds { left: Some("10009340012966".into()), right: None };
        assert_eq!(SerialNumbers::decode(payload), Ok(serials));

        assert_eq!(SerialNumbers::decode(&[0; 32]), Ok(SerialNumbers::Earbuds { left: None, right: None }));
        assert_eq!(SerialNumbers::decode(b"\0\0\0\x0f10009340012966\0"), Err(InvalidPayload));

        let payload = b"10009810013450";
        let serials = SerialNumbers::Headset { serial: "10009810013450".into() };
        assert_eq!(SerialNumbers::decode(payload), Ok(serials));

        assert_eq!(SerialNumbers::decode(b""), Err(InvalidPayload));
        assert_eq!(SerialNumbers::decode(b"\x02a\0"), Err(InvalidPayload));
    }

    #[test]
    fn test_model() {
        assert_eq!(Model::decode(&[0x02]), Ok(Model::Amiron300));
        assert_eq!(Model::decode(&[0x03]), Ok(Model::Aventho300));
        assert_eq!(Model::decode(&[0x42]), Ok(Model::Unknown(0x42)));
    }
}
