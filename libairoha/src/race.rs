//! RACE frames and requests.
//!
//! Frames have the format `<head> <kind> <length:u16> <command:u16>
//! <payload>` in little endian, where the head is `0x05` and the length
//! includes the command ID.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use tokio::sync::{broadcast, mpsc, Mutex};


/// Head of regular RACE frames.
pub const HEAD: u8 = 0x05;

/// Head of RACE frames used for firmware updates.
pub const HEAD_FOTA: u8 = 0x15;

/// Default timeout for responses.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);


/// Kind of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// Command expecting a response.
    Command,

    /// Response to a command.
    Response,

    /// Command not expecting a response.
    CommandNoResponse,

    /// Message sent by the device on its own.
    Indication,
}

impl FrameKind {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0x5a => Some(Self::Command),
            0x5b => Some(Self::Response),
            0x5c => Some(Self::CommandNoResponse),
            0x5d => Some(Self::Indication),
            _ => None,
        }
    }

    pub fn to_byte(self) -> u8 {
        match self {
            Self::Command => 0x5a,
            Self::Response => 0x5b,
            Self::CommandNoResponse => 0x5c,
            Self::Indication => 0x5d,
        }
    }
}


/// Error returned when a frame cannot be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidFrame;

impl fmt::Display for InvalidFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid RACE frame")
    }
}

impl std::error::Error for InvalidFrame {}


/// A RACE frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub command: u16,
    pub payload: Bytes,
}

impl Frame {
    pub fn new(kind: FrameKind, command: u16, payload: impl Into<Bytes>) -> Self {
        Self { kind, command, payload: payload.into() }
    }

    /// Whether the buffer may start with a RACE frame, given its first two
    /// bytes.
    pub fn is_start(head: u8, kind: u8) -> bool {
        (head == HEAD || head == HEAD_FOTA) && FrameKind::from_byte(kind).is_some()
    }

    /// Length of the frame at the start of the buffer, if enough bytes are
    /// available to tell.
    pub fn len(src: &[u8]) -> Option<usize> {
        match src {
            [_, _, l0, l1, ..] => Some(4 + u16::from_le_bytes([*l0, *l1]) as usize),
            _ => None,
        }
    }

    /// Decode the frame at the start of the buffer. Returns `Ok(None)` if the
    /// frame is not complete yet.
    pub fn decode(src: &mut BytesMut) -> Result<Option<Frame>, InvalidFrame> {
        let Some(len) = Self::len(src) else {
            return Ok(None);
        };

        if src.len() < len {
            return Ok(None);
        }

        let kind = FrameKind::from_byte(src[1]).ok_or(InvalidFrame);
        if src[0] != HEAD || len < 6 || kind.is_err() {
            src.advance(len);
            return Err(InvalidFrame);
        }

        let mut frame = src.split_to(len);
        frame.advance(4);
        let command = frame.get_u16_le();

        Ok(Some(Frame { kind: kind?, command, payload: frame.freeze() }))
    }

    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(6 + self.payload.len());
        dst.put_u8(HEAD);
        dst.put_u8(self.kind.to_byte());
        dst.put_u16_le((self.payload.len() + 2) as u16);
        dst.put_u16_le(self.command);
        dst.put_slice(&self.payload);
    }
}

impl fmt::Display for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} 0x{:04x} {:02x?}", self.kind, self.command, &self.payload[..])
    }
}


/// Error returned by requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The connection has been closed.
    Disconnected,

    /// The device did not respond in time.
    Timeout,

    /// The response has an unexpected format.
    InvalidResponse { command: u16, payload: Bytes },

    /// The device reported a failure.
    Status { command: u16, status: u8 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected => write!(f, "disconnected"),
            Self::Timeout => write!(f, "device did not respond in time"),
            Self::InvalidResponse { command, payload } => {
                write!(f, "invalid response to RACE command 0x{command:04x}: {payload:02x?}")
            },
            Self::Status { command, status } => {
                write!(f, "RACE command 0x{command:04x} failed with status {status}")
            },
        }
    }
}

impl std::error::Error for Error {}


/// Transport side of a RACE channel: frames to send to the device, and a
/// sender for frames received from it.
#[derive(Debug)]
pub struct Port {
    pub outgoing: mpsc::UnboundedReceiver<Frame>,
    pub incoming: broadcast::Sender<Frame>,
}

/// Create a channel between a transport and RACE users.
pub fn channel() -> (Handle, Port) {
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let (in_tx, _) = broadcast::channel(64);

    let handle = Handle {
        outgoing: out_tx,
        incoming: in_tx.clone(),
        lock: Arc::new(Mutex::new(())),
        timeout: DEFAULT_TIMEOUT,
    };

    (handle, Port { outgoing: out_rx, incoming: in_tx })
}


/// Handle for sending RACE commands.
#[derive(Debug, Clone)]
pub struct Handle {
    outgoing: mpsc::UnboundedSender<Frame>,
    incoming: broadcast::Sender<Frame>,
    lock: Arc<Mutex<()>>,
    timeout: Duration,
}

impl Handle {
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Send a command and wait for its response. Calls are processed one
    /// after the other, as responses only carry the command ID.
    pub async fn call(&self, command: u16, payload: impl Into<Bytes>) -> Result<Bytes, Error> {
        let _guard = self.lock.lock().await;

        let mut rx = self.incoming.subscribe();
        self.send_frame(Frame::new(FrameKind::Command, command, payload))?;

        let response = async {
            loop {
                match rx.recv().await {
                    Ok(f) if f.kind == FrameKind::Response && f.command == command => return Ok(f.payload),
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return Err(Error::Disconnected),
                }
            }
        };

        tokio::time::timeout(self.timeout, response).await
            .map_err(|_| Error::Timeout)?
    }

    /// Send a command without waiting for a response. Some commands are sent
    /// as regular commands but never answered.
    pub fn send(&self, command: u16, payload: impl Into<Bytes>) -> Result<(), Error> {
        self.send_frame(Frame::new(FrameKind::Command, command, payload))
    }

    fn send_frame(&self, frame: Frame) -> Result<(), Error> {
        tracing::trace!(%frame, "sending RACE frame");
        self.outgoing.send(frame).map_err(|_| Error::Disconnected)
    }

    /// Receive all frames sent by the device.
    pub fn subscribe(&self) -> broadcast::Receiver<Frame> {
        self.incoming.subscribe()
    }
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_codec() {
        let raw = [0x05, 0x5b, 0x03, 0x00, 0x03, 0x0e, 0x00, 0xff];
        let mut buf = BytesMut::from(&raw[..]);

        let frame = Frame::decode(&mut buf).unwrap().unwrap();
        assert_eq!(frame, Frame::new(FrameKind::Response, 0x0e03, &[0x00][..]));
        assert_eq!(&buf[..], &[0xff]);

        let mut out = BytesMut::new();
        frame.encode(&mut out);
        assert_eq!(&out[..], &raw[..7]);

        let mut partial = BytesMut::from(&raw[..5]);
        assert_eq!(Frame::decode(&mut partial), Ok(None));
        assert_eq!(partial.len(), 5);

        assert!(Frame::is_start(0x05, 0x5d));
        assert!(!Frame::is_start(0x05, 0x10));
    }

    #[tokio::test]
    async fn test_call() {
        let (handle, mut port) = channel();

        let device = tokio::spawn(async move {
            let frame = port.outgoing.recv().await.unwrap();
            assert_eq!(frame, Frame::new(FrameKind::Command, 0x0a00, &[0x00, 0xef][..]));

            // Unrelated frames first.
            port.incoming.send(Frame::new(FrameKind::Indication, 0x0a00, &[0x01][..])).unwrap();
            port.incoming.send(Frame::new(FrameKind::Response, 0x0901, &[0x02][..])).unwrap();
            port.incoming.send(Frame::new(FrameKind::Response, 0x0a00, &[0x03][..])).unwrap();
            port
        });

        let response = handle.call(0x0a00, &[0x00, 0xef][..]).await.unwrap();
        assert_eq!(&response[..], &[0x03]);

        drop(device.await.unwrap());
        assert_eq!(handle.call(0x0a00, Bytes::new()).await, Err(Error::Disconnected));
    }

    #[tokio::test(start_paused = true)]
    async fn test_timeout() {
        let (handle, _port) = channel();
        assert_eq!(handle.call(0x0a00, Bytes::new()).await, Err(Error::Timeout));
    }
}
