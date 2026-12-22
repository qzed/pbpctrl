//! Frame codec.
//!
//! On Airoha-based devices, the settings channel carries Airoha RACE frames in
//! addition to the GAIA-framed beyerdynamic commands. The device may send
//! those by itself, e.g. after the codec has been changed. As RACE payloads
//! can contain the GAIA start-of-frame marker, they need to be skipped as
//! whole frames instead of being passed to the GAIA decoder.
//!
//! RACE frames have the format `<head> <type> <length:u16> <command:u16>
//! <payload>` in little endian, where the head is `0x05` (or `0x15` for
//! firmware updates), the type is `0x5a` to `0x5d`, and the length includes
//! the command ID.

use bytes::{Buf, BytesMut};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Decoder, Encoder, Framed};

use gaia::Packet;
use gaia::codec::SOF;


fn is_race_head(b: u8) -> bool {
    b == 0x05 || b == 0x15
}

fn is_race_type(b: u8) -> bool {
    (0x5a..=0x5d).contains(&b)
}


/// Codec for the settings channel: GAIA frames, skipping RACE frames.
#[derive(Debug, Clone)]
pub struct Codec {
    gaia: gaia::Codec,
}

impl Codec {
    /// Create a new codec, encoding frames with the given GAIA protocol
    /// version.
    pub fn new(version: u8) -> Self {
        Self {
            gaia: gaia::Codec::new(version),
        }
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
            let Some(&head) = src.first() else {
                return Ok(None);
            };

            if head == SOF {
                return self.gaia.decode(src);
            }

            if is_race_head(head) {
                if src.len() < 2 {
                    return Ok(None);
                }

                if is_race_type(src[1]) {
                    if src.len() < 4 {
                        return Ok(None);
                    }

                    let frame_len = 4 + u16::from_le_bytes([src[2], src[3]]) as usize;
                    if src.len() < frame_len {
                        src.reserve(frame_len - src.len());
                        return Ok(None);
                    }

                    tracing::debug!(frame=?&src[..frame_len], "skipping RACE frame");
                    src.advance(frame_len);
                    continue;
                }
            }

            // Neither GAIA nor RACE: skip to the next potential start of a
            // frame.
            let n = src.iter()
                .skip(1)
                .position(|b| *b == SOF || is_race_head(*b))
                .map(|n| n + 1)
                .unwrap_or(src.len());

            tracing::warn!("dropping {n} bytes before start of frame");
            src.advance(n);
        }
    }
}

impl Encoder<&Packet> for Codec {
    type Error = std::io::Error;

    fn encode(&mut self, packet: &Packet, dst: &mut BytesMut) -> Result<(), Self::Error> {
        self.gaia.encode(packet, dst)
    }
}

impl Encoder<Packet> for Codec {
    type Error = std::io::Error;

    fn encode(&mut self, packet: Packet, dst: &mut BytesMut) -> Result<(), Self::Error> {
        self.gaia.encode(&packet, dst)
    }
}


#[cfg(test)]
mod test {
    use super::*;

    use bytes::{BufMut, Bytes};
    use gaia::{CommandId, PacketKind, VendorId};

    fn decode_all(raw: &[u8]) -> Vec<Packet> {
        let mut codec = Codec::new(4);
        let mut buf = BytesMut::from(raw);
        let mut packets = Vec::new();

        while let Some(packet) = codec.decode(&mut buf).unwrap() {
            packets.push(packet);
        }

        packets
    }

    fn response(id: u8, payload: &'static [u8]) -> Packet {
        Packet {
            vendor: VendorId(0x2e50),
            command: CommandId::new(0x11, id),
            kind: PacketKind::Response,
            payload: Bytes::from_static(payload),
        }
    }

    #[test]
    fn test_skip_race() {
        // GAIA frames with a RACE response containing a complete GAIA frame
        // in its payload, and a RACE indication as sent by the AMIRON 300.
        let raw = [
            0xff, 0x04, 0x00, 0x01, 0x2e, 0x50, 0x23, 0x60, 0x02,
            0x05, 0x5b, 0x0a, 0x00, 0x00, 0x0a, 0xff, 0x04, 0x00, 0x01, 0x2e, 0x50, 0x23, 0x60,
            0x05, 0x5d, 0x04, 0x00, 0x00, 0x0d, 0x00, 0x00,
            0xff, 0x04, 0x00, 0x03, 0x2e, 0x50, 0x23, 0x06, 0x5a, 0x55, 0x19,
        ];

        assert_eq!(decode_all(&raw), vec![
            response(0x60, &[0x02]),
            response(0x06, &[0x5a, 0x55, 0x19]),
        ]);
    }

    #[test]
    fn test_skip_garbage() {
        let raw = [
            0x12, 0x05, 0x34,
            0xff, 0x04, 0x00, 0x01, 0x2e, 0x50, 0x23, 0x60, 0x02,
        ];

        assert_eq!(decode_all(&raw), vec![response(0x60, &[0x02])]);
    }

    #[test]
    fn test_incomplete_race() {
        let raw = [
            0x05, 0x5b, 0x03, 0x00, 0x03, 0x0e, 0x00,
            0xff, 0x04, 0x00, 0x01, 0x2e, 0x50, 0x23, 0x60, 0x02,
        ];

        // feed byte by byte, the GAIA frame must be decoded exactly once at the end
        let mut codec = Codec::new(4);
        let mut buf = BytesMut::new();
        let mut packets = Vec::new();

        for b in raw {
            buf.put_u8(b);
            while let Some(packet) = codec.decode(&mut buf).unwrap() {
                packets.push(packet);
            }
        }

        assert_eq!(packets, vec![response(0x60, &[0x02])]);
        assert!(buf.is_empty());
    }
}
