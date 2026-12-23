//! Persistent configuration entries (NVKeys).

use bytes::Bytes;

use crate::race::{Error, Handle, Target};


/// RACE command for reading an NVKey.
pub const READ: u16 = 0x0a00;

/// RACE command for writing an NVKey: `<id:u16> <data>`.
pub const WRITE: u16 = 0x0a01;

/// RACE command for reclaiming flash space before writing an NVKey:
/// `<length:u16>`. Unlike other commands, a non-zero status means success.
pub const RECLAIM: u16 = 0x0a03;

/// Maximum length requested when reading, as used by Airoha's SDK.
const MAX_LEN: u16 = 1000;


/// Read the NVKey with the given ID.
pub async fn read(race: &Handle, id: u16) -> Result<Bytes, Error> {
    read_from(race, Target::Agent, id).await
}

/// Read the NVKey with the given ID from the given device.
pub async fn read_from(race: &Handle, target: Target, id: u16) -> Result<Bytes, Error> {
    let mut request = Vec::with_capacity(4);
    request.extend_from_slice(&id.to_le_bytes());
    request.extend_from_slice(&MAX_LEN.to_le_bytes());

    let payload = race.call_to(target, READ, request).await?;
    decode_read(&payload).ok_or(Error::InvalidResponse { command: READ, payload })
}

/// Reclaim flash space for writing an NVKey of the given length.
pub async fn reclaim(race: &Handle, target: Target, len: usize) -> Result<(), Error> {
    let len = u16::try_from(len).map_err(|_| Error::InvalidRequest)?;
    let payload = race.call_to(target, RECLAIM, len.to_le_bytes().to_vec()).await?;

    match payload[..] {
        [0, ..] => Err(Error::Status { command: RECLAIM, status: 0 }),
        [_, ..] => Ok(()),
        [] => Err(Error::InvalidResponse { command: RECLAIM, payload }),
    }
}

/// Write the NVKey with the given ID. Use [`reclaim`] before.
pub async fn write(race: &Handle, target: Target, id: u16, data: &[u8]) -> Result<(), Error> {
    let mut request = Vec::with_capacity(2 + data.len());
    request.extend_from_slice(&id.to_le_bytes());
    request.extend_from_slice(data);

    let payload = race.call_to(target, WRITE, request).await?;
    expect_success(WRITE, payload)
}

/// Check the status byte of a response.
pub fn expect_success(command: u16, payload: Bytes) -> Result<(), Error> {
    match payload[..] {
        [0, ..] => Ok(()),
        [status, ..] => Err(Error::Status { command, status }),
        [] => Err(Error::InvalidResponse { command, payload }),
    }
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
