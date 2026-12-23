//! GAIA frame codec.
//!
//! Frames have the following layout (multi-byte values in big-endian):
//!
//! ```text
//! SOF (0xff) | version | flags | length | vendor (u16) | command word (u16) | payload | [checksum]
//! ```
//!
//! The length is a single byte and counts only the payload. If the
//! [`FLAG_LENGTH_16`] flag is set (protocol version 4 and above), it is a
//! 16-bit value instead. If the [`FLAG_CHECKSUM`] flag is set, the frame ends
//! with a checksum byte, which is the XOR of all preceding frame bytes.

use bytes::{Buf, BufMut, BytesMut};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Decoder, Encoder, Framed};

use crate::packet::{CommandId, Packet, VendorId};


/// Start-of-frame marker.
pub const SOF: u8 = 0xff;

/// Flag indicating that the frame ends with a checksum byte.
pub const FLAG_CHECKSUM: u8 = 0x01;

/// Flag indicating that the length field is 16 bits wide. Only valid for
/// protocol version 4 and above.
pub const FLAG_LENGTH_16: u8 = 0x02;


/// Codec for GAIA frames.
///
/// Encodes frames with the configured protocol version. Devices may drop
/// frames with a version that does not match the one they expect. Decoding
/// accepts frames of any version, with or without checksum, and with either
/// length format.
#[derive(Debug, Clone)]
pub struct Codec {
    version: u8,
    checksum: bool,
}

impl Codec {
    /// Create a new codec, encoding frames with the given protocol version.
    pub fn new(version: u8) -> Self {
        Self {
            version,
            checksum: false,
        }
    }

    /// Set whether to append a checksum to encoded frames.
    pub fn with_checksum(mut self, checksum: bool) -> Self {
        self.checksum = checksum;
        self
    }

    /// The protocol version used for encoding frames.
    pub fn version(&self) -> u8 {
        self.version
    }

    /// Whether a checksum is appended to encoded frames.
    pub fn checksum(&self) -> bool {
        self.checksum
    }

    pub fn wrap<T>(self, io: T) -> Framed<T, Codec>
    where
        T: AsyncRead + AsyncWrite,
    {
        Framed::with_capacity(io, self, 4096)
    }
}

impl Decoder for Codec {
    type Item = Packet;
    type Error = std::io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        loop {
            // Skip anything before the start-of-frame marker.
            match src.iter().position(|b| *b == SOF) {
                Some(0) => {},
                Some(n) => {
                    tracing::warn!(bytes = ?&src[..n], "dropping {n} bytes before start of frame");
                    src.advance(n);
                },
                None => {
                    if !src.is_empty() {
                        tracing::warn!(bytes = ?&src[..], "dropping {} bytes without start of frame", src.len());
                        src.clear();
                    }
                    return Ok(None);
                },
            }

            if src.len() < 3 {
                return Ok(None);
            }

            let version = src[1];
            let flags = src[2];

            if flags & !(FLAG_CHECKSUM | FLAG_LENGTH_16) != 0 {
                tracing::debug!("unknown frame flags: 0x{flags:02x}");
            }

            let (header_len, payload_len) = if flags & FLAG_LENGTH_16 != 0 {
                if src.len() < 5 {
                    return Ok(None);
                }
                (5, u16::from_be_bytes([src[3], src[4]]) as usize)
            } else {
                if src.len() < 4 {
                    return Ok(None);
                }
                (4, src[3] as usize)
            };

            let checksum_len = if flags & FLAG_CHECKSUM != 0 { 1 } else { 0 };
            let frame_len = header_len + 4 + payload_len + checksum_len;

            if src.len() < frame_len {
                src.reserve(frame_len - src.len());
                return Ok(None);
            }

            if checksum_len != 0 {
                let expected = src[frame_len - 1];
                let actual = xor(&src[..frame_len - 1]);

                if actual != expected {
                    // Skip the start-of-frame marker and try to find the next
                    // frame, as we cannot trust anything in this one.
                    tracing::warn!("dropping frame with invalid checksum: expected 0x{expected:02x}, got 0x{actual:02x}");
                    src.advance(1);
                    continue;
                }
            }

            if version != self.version {
                tracing::debug!("received frame with version {version}, expected {}", self.version);
            }

            let mut frame = src.split_to(frame_len);
            frame.advance(header_len);

            let vendor = VendorId(frame.get_u16());
            let (command, kind) = CommandId::from_word(frame.get_u16());
            frame.truncate(payload_len);

            return Ok(Some(Packet {
                vendor,
                command,
                kind,
                payload: frame.freeze(),
            }));
        }
    }
}

impl Encoder<&Packet> for Codec {
    type Error = std::io::Error;

    fn encode(&mut self, packet: &Packet, dst: &mut BytesMut) -> Result<(), Self::Error> {
        let payload_len = packet.payload.len();

        let mut flags = 0;
        if self.checksum {
            flags |= FLAG_CHECKSUM;
        }

        if payload_len > u8::MAX as usize {
            if self.version < 4 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("payload of length {payload_len} too large for protocol version {}", self.version),
                ));
            }

            if payload_len > u16::MAX as usize {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("payload of length {payload_len} too large"),
                ));
            }

            flags |= FLAG_LENGTH_16;
        }

        let start = dst.len();
        dst.reserve(5 + 4 + payload_len + 1);

        dst.put_u8(SOF);
        dst.put_u8(self.version);
        dst.put_u8(flags);

        if flags & FLAG_LENGTH_16 != 0 {
            dst.put_u16(payload_len as u16);
        } else {
            dst.put_u8(payload_len as u8);
        }

        dst.put_u16(packet.vendor.0);
        dst.put_u16(packet.word());
        dst.put_slice(&packet.payload);

        if self.checksum {
            let checksum = xor(&dst[start..]);
            dst.put_u8(checksum);
        }

        Ok(())
    }
}

impl Encoder<Packet> for Codec {
    type Error = std::io::Error;

    fn encode(&mut self, packet: Packet, dst: &mut BytesMut) -> Result<(), Self::Error> {
        self.encode(&packet, dst)
    }
}

fn xor(data: &[u8]) -> u8 {
    data.iter().fold(0, |acc, b| acc ^ b)
}


#[cfg(test)]
mod test {
    use super::*;
    use crate::packet::PacketKind;

    use bytes::Bytes;

    fn decode_all(codec: &mut Codec, raw: &[u8]) -> Vec<Packet> {
        let mut buf = BytesMut::from(raw);
        let mut packets = Vec::new();

        while let Some(packet) = codec.decode(&mut buf).unwrap() {
            packets.push(packet);
        }

        packets
    }

    #[test]
    fn test_encode() {
        let mut codec = Codec::new(4);
        let mut buf = BytesMut::new();

        let packet = Packet::command(VendorId(0x2e50), CommandId::new(0x11, 0x00), Bytes::new());
        codec.encode(&packet, &mut buf).unwrap();
        assert_eq!(&buf[..], &[0xff, 0x04, 0x00, 0x00, 0x2e, 0x50, 0x22, 0x00]);

        buf.clear();
        let packet = Packet::command(VendorId(0x2e50), CommandId::new(0x11, 0x61), vec![0x01]);
        codec.encode(&packet, &mut buf).unwrap();
        assert_eq!(&buf[..], &[0xff, 0x04, 0x00, 0x01, 0x2e, 0x50, 0x22, 0x61, 0x01]);

        let mut codec = Codec::new(3);
        buf.clear();
        let packet = Packet::command(VendorId(0x001d), CommandId::new(0x00, 0x01), Bytes::new());
        codec.encode(&packet, &mut buf).unwrap();
        assert_eq!(&buf[..], &[0xff, 0x03, 0x00, 0x00, 0x00, 0x1d, 0x00, 0x01]);
    }

    #[test]
    fn test_encode_checksum() {
        let mut codec = Codec::new(3).with_checksum(true);
        let mut buf = BytesMut::new();

        let packet = Packet::command(VendorId(0x001d), CommandId::new(0x00, 0x01), vec![0x12]);
        codec.encode(&packet, &mut buf).unwrap();

        let checksum = 0xf2;    // XOR of all preceding bytes
        assert_eq!(&buf[..], &[0xff, 0x03, 0x01, 0x01, 0x00, 0x1d, 0x00, 0x01, 0x12, checksum]);

        // round trip
        let packets = decode_all(&mut codec, &buf);
        assert_eq!(packets, vec![packet]);
    }

    #[test]
    fn test_encode_length_16() {
        let payload = vec![0xab; 300];
        let packet = Packet::command(VendorId(0x2e50), CommandId::new(0x11, 0x4b), payload.clone());

        // not supported before version 4
        let mut buf = BytesMut::new();
        assert!(Codec::new(3).encode(&packet, &mut buf).is_err());

        let mut codec = Codec::new(4);
        let mut buf = BytesMut::new();
        codec.encode(&packet, &mut buf).unwrap();

        assert_eq!(&buf[..9], &[0xff, 0x04, 0x02, 0x01, 0x2c, 0x2e, 0x50, 0x22, 0x4b]);
        assert_eq!(&buf[9..], &payload[..]);

        // round trip
        let packets = decode_all(&mut codec, &buf);
        assert_eq!(packets, vec![packet]);
    }

    #[test]
    fn test_decode() {
        let mut codec = Codec::new(4);

        let raw = [0xff, 0x04, 0x00, 0x01, 0x2e, 0x50, 0x23, 0x00, 0x02];
        let packets = decode_all(&mut codec, &raw);

        assert_eq!(packets, vec![Packet {
            vendor: VendorId(0x2e50),
            command: CommandId::new(0x11, 0x00),
            kind: PacketKind::Response,
            payload: Bytes::from_static(&[0x02]),
        }]);
    }

    #[test]
    fn test_decode_multiple() {
        let mut codec = Codec::new(3);

        let raw = [
            0xff, 0x03, 0x00, 0x00, 0x00, 0x1d, 0x01, 0x01,
            0xff, 0x03, 0x00, 0x02, 0x2e, 0x50, 0x22, 0xe0, 0x02, 0xff,
        ];
        let packets = decode_all(&mut codec, &raw);

        assert_eq!(packets, vec![
            Packet {
                vendor: VendorId(0x001d),
                command: CommandId::new(0x00, 0x01),
                kind: PacketKind::Response,
                payload: Bytes::new(),
            },
            Packet {
                vendor: VendorId(0x2e50),
                command: CommandId::new(0x11, 0x60),
                kind: PacketKind::Notification,
                payload: Bytes::from_static(&[0x02, 0xff]),
            },
        ]);
    }

    #[test]
    fn test_decode_incomplete() {
        let mut codec = Codec::new(4);
        let raw = [0xff, 0x04, 0x00, 0x02, 0x2e, 0x50, 0x23, 0x00, 0x02, 0x03];

        // feed the frame byte by byte, it must only be decoded at the end
        let mut buf = BytesMut::new();
        for (i, b) in raw.iter().enumerate() {
            buf.put_u8(*b);
            let packet = codec.decode(&mut buf).unwrap();

            if i < raw.len() - 1 {
                assert_eq!(packet, None);
            } else {
                assert_eq!(packet.unwrap().payload, Bytes::from_static(&[0x02, 0x03]));
            }
        }

        assert!(buf.is_empty());
    }

    #[test]
    fn test_decode_resync() {
        let mut codec = Codec::new(4);

        let raw = [
            0x12, 0x34,                                                 // garbage
            0xff, 0x04, 0x01, 0x00, 0x2e, 0x50, 0x23, 0x00, 0x00,       // invalid checksum
            0xff, 0x04, 0x00, 0x01, 0x2e, 0x50, 0x23, 0x00, 0x02,       // valid frame
        ];
        let packets = decode_all(&mut codec, &raw);

        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].payload, Bytes::from_static(&[0x02]));
    }
}
