use std::fmt::{Debug, Display};
use std::str::FromStr;


/// Address of a Bluetooth device.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address([u8; 6]);

impl Address {
    /// Create an address from its bytes, in the order in which they are displayed.
    pub const fn new(bytes: [u8; 6]) -> Self {
        Self(bytes)
    }

    /// Get the bytes of this address, in the order in which they are displayed.
    pub const fn bytes(&self) -> [u8; 6] {
        self.0
    }
}

impl Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c, d, e, g] = self.0;
        write!(f, "{a:02X}:{b:02X}:{c:02X}:{d:02X}:{e:02X}:{g:02X}")
    }
}

impl Debug for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self, f)
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Address {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Address {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl FromStr for Address {
    type Err = ParseAddressError;

    /// Parse an address, with its bytes separated by either `:` or `-`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let separator = if s.contains('-') { '-' } else { ':' };

        let mut bytes = [0; 6];
        let mut parts = s.split(separator);

        for byte in &mut bytes {
            let part = parts.next().ok_or(ParseAddressError)?;

            // Note: from_str_radix() also accepts a leading sign.
            if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ParseAddressError);
            }

            *byte = u8::from_str_radix(part, 16).map_err(|_| ParseAddressError)?;
        }

        if parts.next().is_some() {
            return Err(ParseAddressError);
        }

        Ok(Self(bytes))
    }
}


/// Error returned when parsing an invalid [`Address`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseAddressError;

impl Display for ParseAddressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid Bluetooth address, expected format: 01:23:45:67:89:AB")
    }
}

impl std::error::Error for ParseAddressError {}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_address() {
        let address = Address::new([0x01, 0x23, 0x45, 0x67, 0x89, 0xab]);

        assert_eq!(address.to_string(), "01:23:45:67:89:AB");
        assert_eq!("01:23:45:67:89:AB".parse(), Ok(address));
        assert_eq!("01:23:45:67:89:ab".parse(), Ok(address));
        assert_eq!("01-23-45-67-89-ab".parse(), Ok(address));
    }

    #[test]
    fn test_invalid_address() {
        let invalid = [
            "", "01", "01:23:45:67:89", "01:23:45:67:89:ab:cd", "01:23:45:67:89:ag", "1:23:45:67:89:ab",
            "+1:23:45:67:89:ab", "01:23:45-67-89-ab", "0123456789ab", "01:23:45:67:89:ab:", "ä:23:45:67:89:ab",
        ];

        for address in invalid {
            assert_eq!(address.parse::<Address>(), Err(ParseAddressError), "{address}");
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn test_serde() {
        let address = Address::new([0x00, 0x11, 0x22, 0xaa, 0xbb, 0xcc]);
        let json = serde_json::to_value(address).unwrap();

        assert_eq!(json, "00:11:22:AA:BB:CC");
        assert_eq!(serde_json::from_value::<Address>(json).unwrap(), address);
        assert!(serde_json::from_str::<Address>("\"00:11\"").is_err());
    }
}
