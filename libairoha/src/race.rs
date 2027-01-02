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
use tokio::time::Instant;


/// Head of regular RACE frames.
pub const HEAD: u8 = 0x05;

/// Head of RACE frames used for firmware updates.
pub const HEAD_FOTA: u8 = 0x15;

/// Default timeout for responses.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Command for listing the devices commands can be relayed to.
pub const CMD_RELAY_DESTINATIONS: u16 = 0x0d00;

/// Command for relaying a command to another device, e.g. the partner bud.
pub const CMD_RELAY: u16 = 0x0d01;

/// Destination type of the partner bud in [`CMD_RELAY_DESTINATIONS`].
pub const DESTINATION_PARTNER: u8 = 0x05;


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

    /// The request cannot be encoded, e.g. because it is too long.
    InvalidRequest,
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
            Self::InvalidRequest => write!(f, "invalid RACE request"),
        }
    }
}

impl std::error::Error for Error {}


/// Destination for relayed commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Destination {
    pub kind: u8,
    pub id: u8,
}

/// Device a command is sent to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The device connected to the host.
    Agent,

    /// Another device, via the agent, e.g. the partner bud.
    Relay(Destination),
}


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
        current: Arc::default(),
        timeout: DEFAULT_TIMEOUT,
    };

    (handle, Port { outgoing: out_rx, incoming: in_tx })
}


/// Handle for sending RACE commands.
#[derive(Debug, Clone)]
pub struct Handle {
    outgoing: mpsc::UnboundedSender<Frame>,
    incoming: broadcast::Sender<Frame>,
    timeout: Duration,

    /// The last command that has been sent, while waiting for its response.
    /// Remains if the caller is gone.
    current: Arc<Mutex<Option<Exchange>>>,
}

/// A command that has been sent.
#[derive(Debug)]
struct Exchange {
    /// Frames received since then.
    received: broadcast::Receiver<Frame>,

    expected: Expected,
    deadline: Instant,
}

/// Tells which frame is the response to a command.
#[derive(Debug)]
struct Expected {
    kind: FrameKind,
    command: u16,
    prefix: Bytes,
}

impl Expected {
    fn matches(&self, frame: &Frame) -> bool {
        frame.kind == self.kind && frame.command == self.command && frame.payload.starts_with(&self.prefix)
    }
}

impl Handle {
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Send a command and wait for its response. Calls are processed one
    /// after the other, as responses only carry the command ID.
    ///
    /// The timeout starts once the command is sent, i.e. does not include
    /// waiting for earlier ones. Dropping the returned future before that
    /// discards the command. Later on, it only stops waiting for the response,
    /// which still has to arrive or time out before the next one is sent.
    pub async fn call(&self, command: u16, payload: impl Into<Bytes>) -> Result<Bytes, Error> {
        let frame = Frame::new(FrameKind::Command, command, payload);
        let expected = Expected { kind: FrameKind::Response, command, prefix: Bytes::new() };

        Ok(self.exchange(frame, expected).await?.payload)
    }

    /// Send a command to the given target and wait for its response.
    pub async fn call_to(&self, target: Target, command: u16, payload: impl Into<Bytes>) -> Result<Bytes, Error> {
        match target {
            Target::Agent => self.call(command, payload).await,
            Target::Relay(dst) => self.relay_call(dst, command, payload).await,
        }
    }

    /// Relay a command to another device and wait for its response.
    ///
    /// The command is sent as complete frame in the payload of
    /// [`CMD_RELAY`], prefixed by the destination. The agent acknowledges the
    /// relay command itself with a response, and forwards the response of the
    /// destination as indication with the same layout.
    pub async fn relay_call(&self, dst: Destination, command: u16, payload: impl Into<Bytes>) -> Result<Bytes, Error> {
        let mut inner = BytesMut::new();
        Frame::new(FrameKind::Command, command, payload).encode(&mut inner);

        let mut outer = BytesMut::with_capacity(2 + inner.len());
        outer.put_u8(dst.kind);
        outer.put_u8(dst.id);
        outer.put_slice(&inner);

        let frame = Frame::new(FrameKind::Command, CMD_RELAY, outer.freeze());
        let prefix = Bytes::copy_from_slice(&[dst.kind, dst.id]);
        let expected = Expected { kind: FrameKind::Indication, command: CMD_RELAY, prefix };

        let response = self.exchange(frame, expected).await?.payload;

        let mut buf = BytesMut::from(&response[2..]);
        match Frame::decode(&mut buf) {
            Ok(Some(f)) if f.kind == FrameKind::Response && f.command == command && buf.is_empty() => Ok(f.payload),
            _ => Err(Error::InvalidResponse { command: CMD_RELAY, payload: response }),
        }
    }

    /// Devices commands can be relayed to.
    pub async fn destinations(&self) -> Result<Vec<Destination>, Error> {
        let payload = self.call(CMD_RELAY_DESTINATIONS, Bytes::new()).await?;

        let (pairs, rest) = payload.as_chunks::<2>();
        if !rest.is_empty() {
            return Err(Error::InvalidResponse { command: CMD_RELAY_DESTINATIONS, payload });
        }

        Ok(pairs.iter().map(|&[kind, id]| Destination { kind, id }).collect())
    }

    /// The partner bud, if connected.
    pub async fn partner(&self) -> Result<Option<Destination>, Error> {
        let destinations = self.destinations().await?;
        Ok(destinations.into_iter().find(|d| d.kind == DESTINATION_PARTNER))
    }

    async fn exchange(&self, frame: Frame, expected: Expected) -> Result<Frame, Error> {
        let mut current = self.current.lock().await;

        // The caller of the last one is gone, but its response would be mistaken
        // for the one of this command.
        if let Some(last) = &mut *current {
            let _ = self.response(last).await;
        }

        let received = self.incoming.subscribe();
        self.send_frame(frame)?;

        let exchange = current.insert(Exchange { received, expected, deadline: Instant::now() + self.timeout });
        let result = self.response(exchange).await;
        *current = None;
        result
    }

    async fn response(&self, exchange: &mut Exchange) -> Result<Frame, Error> {
        let response = async {
            loop {
                match exchange.received.recv().await {
                    Ok(frame) if exchange.expected.matches(&frame) => return Ok(frame),
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return Err(Error::Disconnected),
                }
            }
        };

        // The receiver does not end when the connection is closed, as we hold a
        // sender ourselves.
        let response = async {
            tokio::select! {
                biased;
                result = response => result,
                () = self.outgoing.closed() => Err(Error::Disconnected),
            }
        };

        tokio::time::timeout_at(exchange.deadline, response).await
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

    /// Fails right away if the connection is lost while waiting.
    #[tokio::test(start_paused = true)]
    async fn test_disconnected() {
        let (handle, mut port) = channel();
        let start = tokio::time::Instant::now();

        let device = async {
            port.outgoing.recv().await.unwrap();
            drop(port);
        };

        let (result, ()) = tokio::join!(handle.call(0x0a00, &[][..]), device);
        assert!(matches!(result, Err(Error::Disconnected)));
        assert!(start.elapsed() < DEFAULT_TIMEOUT);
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

    #[tokio::test]
    async fn test_relay() {
        let (handle, mut port) = channel();

        let device = tokio::spawn(async move {
            let frame = port.outgoing.recv().await.unwrap();
            assert_eq!(frame.command, CMD_RELAY_DESTINATIONS);
            port.incoming.send(Frame::new(FrameKind::Response, CMD_RELAY_DESTINATIONS, &[0x05, 0x06][..])).unwrap();

            let frame = port.outgoing.recv().await.unwrap();
            assert_eq!(frame.command, CMD_RELAY);
            assert_eq!(&frame.payload[..], &[0x05, 0x06, 0x05, 0x5a, 0x04, 0x00, 0x03, 0x0a, 0xb9, 0x00]);

            // Acknowledgement of the relay command, then the relayed response.
            port.incoming.send(Frame::new(FrameKind::Response, CMD_RELAY, &[0x00][..])).unwrap();
            let relayed = [0x05, 0x06, 0x05, 0x5b, 0x03, 0x00, 0x03, 0x0a, 0x01];
            port.incoming.send(Frame::new(FrameKind::Indication, CMD_RELAY, Bytes::copy_from_slice(&relayed))).unwrap();
            port
        });

        let partner = handle.partner().await.unwrap().unwrap();
        assert_eq!(partner, Destination { kind: 0x05, id: 0x06 });

        let response = handle.call_to(Target::Relay(partner), 0x0a03, &[0xb9, 0x00][..]).await.unwrap();
        assert_eq!(&response[..], &[0x01]);

        drop(device.await.unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn test_timeout() {
        let (handle, _port) = channel();
        assert_eq!(handle.call(0x0a00, Bytes::new()).await, Err(Error::Timeout));
    }

    /// The response to a call that has been dropped is not used for the next
    /// one.
    #[tokio::test(start_paused = true)]
    async fn test_dropped() {
        let (handle, mut port) = channel();
        let call = |payload: u8| handle.call(0x0a00, vec![payload]);
        let dropped = |payload| tokio::time::timeout(Duration::from_millis(100), call(payload));

        // One that has been sent, and one that has not.
        assert!(dropped(0x01).await.is_err());
        assert!(dropped(0x02).await.is_err());

        let respond = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            for payload in [0x01, 0x03] {
                let frame = port.outgoing.recv().await.unwrap();
                assert_eq!(frame.payload[..], [payload]);
                port.incoming.send(Frame { kind: FrameKind::Response, ..frame }).unwrap();
            }
        };
        let (result, ()) = tokio::join!(call(0x03), respond);
        assert_eq!(result.unwrap()[..], [0x03]);

        // The next one is sent nevertheless if there is no response.
        let start = Instant::now();
        assert!(dropped(0x04).await.is_err());
        assert_eq!(call(0x05).await, Err(Error::Timeout));
        assert_eq!(start.elapsed(), 2 * DEFAULT_TIMEOUT);
    }
}
