//! Persistent configuration entries (NVKeys).

use bytes::Bytes;

use crate::race::{Error, Handle};


/// RACE command for reading an NVKey.
pub const READ: u16 = 0x0a00;

/// Maximum length requested when reading, as used by Airoha's SDK.
const MAX_LEN: u16 = 1000;


/// Read the NVKey with the given ID.
pub async fn read(race: &Handle, id: u16) -> Result<Bytes, Error> {
    let mut request = Vec::with_capacity(4);
    request.extend_from_slice(&id.to_le_bytes());
    request.extend_from_slice(&MAX_LEN.to_le_bytes());

    let payload = race.call(READ, request).await?;
    decode_read(&payload).ok_or(Error::InvalidResponse { command: READ, payload })
}

/// Response: `<length:u16> <data>`.
fn decode_read(payload: &Bytes) -> Option<Bytes> {
    let [l0, l1, ..] = payload[..] else {
        return None;
    };

    let len = u16::from_le_bytes([l0, l1]) as usize;
    (payload.len() == 2 + len).then(|| payload.slice(2..))
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_decode_read() {
        let payload = Bytes::from_static(&[0x02, 0x00, 0xab, 0xcd]);
        assert_eq!(decode_read(&payload).as_deref(), Some(&[0xab, 0xcd][..]));

        assert_eq!(decode_read(&Bytes::from_static(&[0x03, 0x00, 0xab])), None);
        assert_eq!(decode_read(&Bytes::from_static(&[0x00])), None);
    }
}
