//! Stable identifiers of settings, states, actions, monitors, fields, groups,
//! and choices.
//!
//! Each kind has its own type, e.g. [`PropertyId`] and [`ActionId`], so that
//! they cannot be mixed up. All of them follow the rules of [`Id`].

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::ops::Deref;
use std::str::FromStr;


/// Stable identifier in kebab case, e.g. `anc-mode`: lowercase ASCII letters
/// and digits, in words separated by single dashes.
///
/// Identifiers with the same name have the same meaning across vendors. They
/// are meant for use in programs, configuration files, and command lines,
/// in contrast to labels, which are meant to be shown.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(Cow<'static, str>);

impl Id {
    /// Identifier with a name fixed in code, e.g. by a vendor crate. Can be
    /// used for constants, see [`known`](crate::known).
    ///
    /// # Panics
    ///
    /// Panics if the name is not valid, see [`Id`], which fails the build
    /// for constants.
    pub const fn from_static(name: &'static str) -> Self {
        if !is_valid(name) {
            panic!("invalid identifier: expected lowercase words separated by dashes");
        }

        Self(Cow::Borrowed(name))
    }

    /// Identifier with the given name. Fails if it is not valid, see [`Id`].
    pub fn new(name: impl Into<String>) -> Result<Self, InvalidId> {
        let name = name.into();
        Self::check(&name)?;
        Ok(Self(Cow::Owned(name)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn check(name: &str) -> Result<(), InvalidId> {
        if is_valid(name) {
            Ok(())
        } else {
            Err(InvalidId(name.into()))
        }
    }
}

/// Whether the name consists of words of lowercase letters and digits,
/// separated by single dashes.
const fn is_valid(name: &str) -> bool {
    let bytes = name.as_bytes();

    // Whether the previous byte is a dash, or the start.
    let mut dash = true;
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];

        if b == b'-' {
            if dash {
                return false;
            }
            dash = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            dash = false;
        } else {
            return false;
        }

        i += 1;
    }

    !dash
}

impl Deref for Id {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Id {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for Id {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for Id {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for Id {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<Id> for str {
    fn eq(&self, other: &Id) -> bool {
        self == other.0
    }
}

impl PartialEq<Id> for &str {
    fn eq(&self, other: &Id) -> bool {
        *self == other.0
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Id {
    type Err = InvalidId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl TryFrom<String> for Id {
    type Error = InvalidId;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(name)
    }
}

impl From<Id> for String {
    fn from(id: Id) -> Self {
        id.0.into_owned()
    }
}


#[cfg(feature = "serde")]
impl serde::Serialize for Id {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Id {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Id::new(name).map_err(serde::de::Error::custom)
    }
}


/// Define an identifier type for one kind of thing, based on [`Id`].
macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Id);

        impl $name {
            /// Identifier with a name fixed in code, e.g. by a vendor crate.
            ///
            /// # Panics
            ///
            /// Panics if the name is not valid, see [`Id`].
            pub const fn from_static(name: &'static str) -> Self {
                Self(Id::from_static(name))
            }

            /// Identifier with the given name. Fails if it is not valid, see
            /// [`Id`].
            pub fn new(name: impl Into<String>) -> Result<Self, InvalidId> {
                Id::new(name).map(Self)
            }

            pub fn as_str(&self) -> &str {
                self.0.as_str()
            }

            /// The identifier without its kind.
            pub fn as_id(&self) -> &Id {
                &self.0
            }
        }

        impl Deref for $name {
            type Target = str;

            fn deref(&self) -> &str {
                self.0.as_str()
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.0.as_str()
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                self.0.as_str()
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }

        impl FromStr for $name {
            type Err = InvalidId;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(s)
            }
        }

        impl From<$name> for Id {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0.into()
            }
        }

        #[cfg(feature = "serde")]
        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                self.0.serialize(serializer)
            }
        }

        #[cfg(feature = "serde")]
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                Id::deserialize(deserializer).map(Self)
            }
        }
    };
}

id_type! {
    /// Identifier of a property, i.e. a setting or state, e.g. `anc-mode`,
    /// see [`PropertyInfo`](crate::PropertyInfo).
    PropertyId
}

id_type! {
    /// Identifier of an action, e.g. `next-track`, see
    /// [`ActionInfo`](crate::ActionInfo).
    ActionId
}

id_type! {
    /// Identifier of a monitor, e.g. `head-gestures`, see
    /// [`MonitorInfo`](crate::MonitorInfo).
    MonitorId
}

id_type! {
    /// Identifier of a parameter of an action or monitor, or of a field of
    /// their records, e.g. `left-fit`, see [`FieldInfo`](crate::FieldInfo).
    FieldId
}

id_type! {
    /// Identifier of a group, e.g. `noise-control`, see
    /// [`GroupInfo`](crate::GroupInfo).
    GroupId
}

id_type! {
    /// Name of a choice, e.g. `transparency`, see [`Choice`](crate::Choice).
    ChoiceName
}


/// Error for names that are not valid identifiers, see [`Id`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidId(pub String);

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid identifier '{}': expected lowercase words separated by dashes", self.0)
    }
}

impl std::error::Error for InvalidId {}


#[cfg(test)]
mod test {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn test_valid() {
        for name in ["anc-mode", "volume", "left-in-case", "eq-5-band", "4k"] {
            assert_eq!(name.parse::<Id>().unwrap(), name);
        }

        for name in ["", "-", "anc-", "-anc", "anc--mode", "Anc", "anc_mode", "anc mode", "ä"] {
            assert!(name.parse::<Id>().is_err(), "{name}");
        }
    }

    #[test]
    fn test_kinds() {
        let setting = PropertyId::from_static("mono");
        assert_eq!(setting, "mono");
        assert_eq!(setting.to_string(), "mono");
        assert_eq!(Id::from(setting), Id::from_static("mono"));
        assert!("Mono".parse::<ActionId>().is_err());
    }

    #[test]
    #[should_panic]
    fn test_invalid_static() {
        Id::from_static("ANC");
    }

    #[test]
    fn test_lookup() {
        let mut map = HashMap::new();
        map.insert(Id::from_static("anc-mode"), 1);
        map.insert(Id::new(String::from("mono")).unwrap(), 2);

        // Owned and borrowed names are the same, and can be looked up as str.
        assert_eq!(map.get("anc-mode"), Some(&1));
        assert_eq!(map.get(&Id::from_static("mono")), Some(&2));
        assert_eq!(Id::from_static("mono"), Id::new("mono").unwrap());
    }
}
