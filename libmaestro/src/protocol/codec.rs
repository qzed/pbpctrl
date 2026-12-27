use bytes::BytesMut;

use prost::Message;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Decoder, Framed, Encoder};

use crate::pwrpc::types::RpcPacket;
use crate::hdlc;

use super::addr;


pub struct Codec {
    hdlc: hdlc::Codec,
}

impl Codec {
    pub fn new() -> Self {
        Self {
            hdlc: hdlc::Codec::new(),
        }
    }

    pub fn wrap<T>(self, io: T) -> Framed<T, Codec>
    where
        T: AsyncRead + AsyncWrite,
    {
        Framed::with_capacity(io, self, 4096 as _)
    }
}

impl Default for Codec {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder for Codec {
    type Item = RpcPacket;
    type Error = std::io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        while let Some(frame) = self.hdlc.decode(src)? {
            if frame.control != 0x03 {
                tracing::warn!("unexpected control type: {}", frame.control);
                continue;
            }

            let packet = RpcPacket::decode(&frame.data[..])?;

            // There cannot be any calls on these, and no way to respond.
            if addr::address_for_channel(packet.channel_id).is_none() {
                tracing::warn!("unexpected channel: {}", packet.channel_id);
                continue;
            }

            return Ok(Some(packet));
        }

        Ok(None)
    }
}

impl Encoder<&RpcPacket> for Codec {
    type Error = std::io::Error;

    fn encode(&mut self, packet: &RpcPacket, dst: &mut BytesMut) -> Result<(), Self::Error> {
        let address = addr::address_for_channel(packet.channel_id).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("unknown channel: {}", packet.channel_id))
        })?;

        let frame = hdlc::Frame {
            address: address.value(),
            control: 0x03,
            data: packet.encode_to_vec().into(),    // TODO: can we avoid these allocations?
        };

        self.hdlc.encode(&frame, dst)
    }
}

impl Encoder<RpcPacket> for Codec {
    type Error = std::io::Error;

    fn encode(&mut self, packet: RpcPacket, dst: &mut BytesMut) -> Result<(), Self::Error> {
        self.encode(&packet, dst)
    }
}


#[cfg(test)]
mod test {
    use super::*;

    fn frame(control: u8, channel_id: u32) -> BytesMut {
        let packet = RpcPacket { channel_id, ..Default::default() };
        let frame = hdlc::Frame { address: 0, control, data: packet.encode_to_vec().into() };

        let mut buf = BytesMut::new();
        hdlc::Codec::new().encode(&frame, &mut buf).unwrap();
        buf
    }

    /// A packet is received right away, also if it directly follows frames that
    /// are invalid or not supported.
    #[test]
    fn test_decode_after_invalid() {
        let valid = frame(0x03, 19);
        let mut corrupt = valid.clone();
        *corrupt.iter_mut().nth_back(2).unwrap() ^= 0x01;

        for invalid in [corrupt, frame(0x13, 19), frame(0x03, 1)] {
            let mut buf = BytesMut::from(&[&invalid[..], &valid[..]].concat()[..]);
            let mut codec = Codec::new();

            assert_eq!(codec.decode(&mut buf).unwrap().unwrap().channel_id, 19);
            assert!(codec.decode(&mut buf).unwrap().is_none());
        }
    }

    #[test]
    fn test_encode_unknown_channel() {
        let packet = RpcPacket { channel_id: 1, ..Default::default() };
        let err = Codec::new().encode(&packet, &mut BytesMut::new()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }
}
