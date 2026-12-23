//! GAIA packet types.

use std::fmt;

use bytes::Bytes;


/// Vendor ID, selecting the namespace of a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VendorId(pub u16);

impl fmt::Display for VendorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:04x}", self.0)
    }
}


/// Command ID, consisting of a feature ID and the ID of the command within
/// that feature. Both are 7-bit values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CommandId {
    feature: u8,
    id: u8,
}

impl CommandId {
    /// Create a new command ID.
    ///
    /// # Panics
    ///
    /// Panics if `feature` or `id` is larger than `0x7f`.
    pub const fn new(feature: u8, id: u8) -> Self {
        assert!(feature <= 0x7f, "feature ID must be a 7-bit value");
        assert!(id <= 0x7f, "command ID must be a 7-bit value");

        Self { feature, id }
    }

    /// The feature this command belongs to.
    pub const fn feature(&self) -> u8 {
        self.feature
    }

    /// The ID of this command within its feature.
    pub const fn id(&self) -> u8 {
        self.id
    }

    /// Encode this command ID and the given packet kind as 16-bit command word.
    ///
    /// The word is laid out as `feature (7 bits) | kind (2 bits) | id (7 bits)`.
    pub const fn to_word(&self, kind: PacketKind) -> u16 {
        ((self.feature as u16) << 9) | ((kind as u16) << 7) | self.id as u16
    }

    /// Decode a 16-bit command word into command ID and packet kind.
    pub const fn from_word(word: u16) -> (Self, PacketKind) {
        let feature = (word >> 9) as u8;
        let id = (word & 0x7f) as u8;

        let kind = match (word >> 7) & 0x03 {
            0 => PacketKind::Command,
            1 => PacketKind::Notification,
            2 => PacketKind::Response,
            _ => PacketKind::Error,
        };

        (Self { feature, id }, kind)
    }
}

impl fmt::Display for CommandId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:02x}/0x{:02x}", self.feature, self.id)
    }
}


/// Kind of a packet, encoded as part of the command word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PacketKind {
    /// Command, sent by the host to the device.
    Command = 0,

    /// Notification, sent by the device without prior command.
    Notification = 1,

    /// Successful response to a command.
    Response = 2,

    /// Error response to a command. The payload usually starts with a status
    /// code.
    Error = 3,
}


/// A GAIA packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub vendor: VendorId,
    pub command: CommandId,
    pub kind: PacketKind,
    pub payload: Bytes,
}

impl Packet {
    /// Create a new command packet.
    pub fn command(vendor: VendorId, command: CommandId, payload: impl Into<Bytes>) -> Self {
        Self {
            vendor,
            command,
            kind: PacketKind::Command,
            payload: payload.into(),
        }
    }

    /// The 16-bit command word of this packet.
    pub fn word(&self) -> u16 {
        self.command.to_word(self.kind)
    }
}

impl fmt::Display for Packet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} vendor={} command={} payload=[", self.kind, self.vendor, self.command)?;
        for (i, b) in self.payload.iter().enumerate() {
            if i > 0 {
                write!(f, " ")?;
            }
            write!(f, "{b:02x}")?;
        }
        write!(f, "]")
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_word() {
        let cmd = CommandId::new(0x11, 0x60);

        assert_eq!(cmd.to_word(PacketKind::Command), 0x2260);
        assert_eq!(cmd.to_word(PacketKind::Notification), 0x22e0);
        assert_eq!(cmd.to_word(PacketKind::Response), 0x2360);
        assert_eq!(cmd.to_word(PacketKind::Error), 0x23e0);

        assert_eq!(CommandId::from_word(0x2260), (cmd, PacketKind::Command));
        assert_eq!(CommandId::from_word(0x22e0), (cmd, PacketKind::Notification));
        assert_eq!(CommandId::from_word(0x2360), (cmd, PacketKind::Response));
        assert_eq!(CommandId::from_word(0x23e0), (cmd, PacketKind::Error));

        let cmd = CommandId::new(0x7f, 0x7f);
        assert_eq!(cmd.to_word(PacketKind::Error), 0xffff);
        assert_eq!(CommandId::from_word(0xffff), (cmd, PacketKind::Error));
    }

    #[test]
    #[should_panic]
    fn test_invalid_feature() {
        CommandId::new(0x80, 0x00);
    }

    #[test]
    #[should_panic]
    fn test_invalid_id() {
        CommandId::new(0x00, 0x80);
    }
}
