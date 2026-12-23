//! GAIA client.
//!
//! The [`Client`] drives the connection and must be polled via
//! [`Client::run`]. Commands are sent and notifications received via one or
//! more [`ClientHandle`]s.
//!
//! GAIA has no sequence numbers or similar means to match a response to its
//! command: A response is matched only by vendor and command ID. The client
//! therefore keeps at most one command per vendor and command ID in flight and
//! queues any further ones until the response (or error) for the first one
//! has been received, or the call has been cancelled (e.g. by a timeout).
//!
//! If a device responds after the call has been cancelled, that response may
//! be mistaken for the response to the next command with the same ID.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;

use futures::channel::{mpsc, oneshot};
use futures::stream::{FusedStream, SplitSink, SplitStream};
use futures::{Sink, SinkExt, Stream, StreamExt};

use crate::packet::{CommandId, Packet, PacketKind, VendorId};


/// Default time to wait for a response before a call fails.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);


/// Error returned by client operations.
#[derive(Debug)]
pub enum Error {
    /// The underlying transport failed.
    Io(std::io::Error),

    /// The connection has been closed.
    Disconnected,

    /// The client has been terminated or dropped.
    Aborted,

    /// The device did not respond in time.
    Timeout,

    /// The device responded with an error.
    Rejected(ErrorResponse),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(_) => write!(f, "transport error"),
            Self::Disconnected => write!(f, "connection closed"),
            Self::Aborted => write!(f, "client terminated"),
            Self::Timeout => write!(f, "device did not respond in time"),
            Self::Rejected(e) => match e.status() {
                Some(status) => write!(f, "device rejected command {} (vendor {}) with status 0x{status:02x}", e.command, e.vendor),
                None => write!(f, "device rejected command {} (vendor {})", e.command, e.vendor),
            },
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}


/// Error response sent by the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorResponse {
    pub vendor: VendorId,
    pub command: CommandId,
    pub payload: Bytes,
}

impl ErrorResponse {
    /// The status code, i.e. the first byte of the payload, if present.
    pub fn status(&self) -> Option<u8> {
        self.payload.first().copied()
    }
}


/// GAIA client, managing a connection.
#[derive(Debug)]
pub struct Client<S> {
    /// Stream for lower-level transport.
    io_rx: SplitStream<S>,

    /// Sink for lower-level transport.
    io_tx: SplitSink<S, Packet>,

    /// Queue receiver for requests to be processed by us.
    queue_rx: mpsc::UnboundedReceiver<Request>,

    /// Queue sender for requests, used by callers via `ClientHandle`.
    queue_tx: mpsc::UnboundedSender<Request>,

    /// Counter for call IDs, shared with all handles.
    next_uid: Arc<AtomicU64>,

    /// Default timeout for handles created via this client.
    timeout: Option<Duration>,

    /// Calls that have been sent and are waiting for a response.
    pending: Vec<Call>,

    /// Calls waiting for a pending call with the same command ID to complete.
    waiting: VecDeque<Call>,

    /// Receivers for incoming packets.
    subscribers: Vec<Subscriber>,
}

impl<S> Client<S>
where
    S: Sink<Packet, Error = std::io::Error>,
    S: Stream<Item = Result<Packet, std::io::Error>> + Unpin,
{
    /// Create a new client for the given packet stream.
    pub fn new(stream: S) -> Self {
        let (io_tx, io_rx) = stream.split();
        let (queue_tx, queue_rx) = mpsc::unbounded();

        Self {
            io_rx,
            io_tx,
            queue_rx,
            queue_tx,
            next_uid: Arc::new(AtomicU64::new(0)),
            timeout: Some(DEFAULT_TIMEOUT),
            pending: Vec::new(),
            waiting: VecDeque::new(),
            subscribers: Vec::new(),
        }
    }

    /// Set the default response timeout for handles created after this call.
    /// `None` waits indefinitely.
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Create a new handle for sending commands and receiving notifications.
    pub fn handle(&self) -> ClientHandle {
        ClientHandle {
            queue_tx: self.queue_tx.clone(),
            next_uid: self.next_uid.clone(),
            timeout: self.timeout,
        }
    }

    /// Process incoming packets and outgoing commands.
    ///
    /// Runs until the connection is closed or fails. Calls still in flight at
    /// that point fail with [`Error::Disconnected`], and no new calls are
    /// accepted afterwards.
    pub async fn run(&mut self) -> Result<(), Error> {
        let result = self.run_loop().await;

        // Calls in flight will not receive any response anymore.
        self.queue_rx.close();
        while let Ok(request) = self.queue_rx.try_recv() {
            if let Request::Call(call) = request {
                self.waiting.push_back(call);
            }
        }

        for call in self.pending.drain(..).chain(self.waiting.drain(..)) {
            let _ = call.sender.send(Err(Error::Disconnected));
        }

        result
    }

    async fn run_loop(&mut self) -> Result<(), Error> {
        loop {
            tokio::select! {
                packet = self.io_rx.next() => {
                    match packet {
                        Some(packet) => self.process_packet(packet?).await?,
                        None => return Err(Error::Disconnected),
                    }
                },
                request = self.queue_rx.next() => {
                    match request {
                        Some(request) => self.process_request(request).await?,
                        None => return Err(Error::Aborted),     // terminated
                    }
                },
            }
        }
    }

    /// Terminate the client: Abort all calls, end all subscriptions, and close
    /// the transport. No new calls are accepted afterwards.
    pub async fn terminate(&mut self) -> Result<(), Error> {
        tracing::trace!("terminating client");

        // Close our queue and drop any remaining requests. Dropping a call
        // notifies its caller.
        self.queue_rx.close();
        while self.queue_rx.try_recv().is_ok() {}

        self.pending.clear();
        self.waiting.clear();
        self.subscribers.clear();

        self.io_tx.close().await?;
        Ok(())
    }

    async fn process_packet(&mut self, packet: Packet) -> Result<(), Error> {
        tracing::trace!(%packet, "received packet");

        match packet.kind {
            PacketKind::Response | PacketKind::Error => {
                self.complete(&packet).await?;
            },
            PacketKind::Notification => {},
            PacketKind::Command => {
                tracing::debug!(%packet, "received command from device");
            },
        }

        self.publish(&packet);
        Ok(())
    }

    async fn process_request(&mut self, request: Request) -> Result<(), Error> {
        match request {
            Request::Call(call) => {
                if self.pending.iter().any(|c| c.key() == call.key()) {
                    tracing::trace!(vendor=%call.vendor, command=%call.command, "queuing command, waiting for pending one");
                    self.waiting.push_back(call);
                    Ok(())
                } else {
                    self.start(call).await
                }
            },
            Request::Cancel { uid } => {
                if let Some(index) = self.pending.iter().position(|c| c.uid == uid) {
                    let call = self.pending.swap_remove(index);

                    tracing::trace!(vendor=%call.vendor, command=%call.command, "cancelling pending command");
                    self.start_next(call.key()).await
                } else {
                    self.waiting.retain(|c| c.uid != uid);
                    Ok(())
                }
            },
            Request::Send { packet } => {
                self.send(packet).await
            },
            Request::Subscribe(subscriber) => {
                self.subscribers.push(subscriber);
                Ok(())
            },
        }
    }

    async fn start(&mut self, call: Call) -> Result<(), Error> {
        let packet = Packet::command(call.vendor, call.command, call.payload.clone());

        self.pending.push(call);
        self.send(packet).await
    }

    async fn start_next(&mut self, key: (VendorId, CommandId)) -> Result<(), Error> {
        while let Some(index) = self.waiting.iter().position(|c| c.key() == key) {
            let call = self.waiting.remove(index).unwrap();

            // Skip calls that the caller is no longer interested in.
            if !call.sender.is_canceled() {
                return self.start(call).await;
            }
        }

        Ok(())
    }

    async fn complete(&mut self, packet: &Packet) -> Result<(), Error> {
        let key = (packet.vendor, packet.command);

        let Some(index) = self.pending.iter().position(|c| c.key() == key) else {
            tracing::debug!(%packet, "received response without pending command");
            return Ok(());
        };

        let call = self.pending.swap_remove(index);

        let result = match packet.kind {
            PacketKind::Response => Ok(packet.payload.clone()),
            _ => Err(Error::Rejected(ErrorResponse {
                vendor: packet.vendor,
                command: packet.command,
                payload: packet.payload.clone(),
            })),
        };

        if call.sender.send(result).is_err() {
            tracing::debug!(%packet, "received response for abandoned command");
        }

        self.start_next(key).await
    }

    fn publish(&mut self, packet: &Packet) {
        self.subscribers.retain(|sub| {
            if sub.filter.matches(packet) {
                sub.sender.unbounded_send(packet.clone()).is_ok()
            } else {
                !sub.sender.is_closed()
            }
        });
    }

    async fn send(&mut self, packet: Packet) -> Result<(), Error> {
        tracing::trace!(%packet, "sending packet");

        self.io_tx.send(packet).await?;
        Ok(())
    }
}


/// Handle for sending commands and receiving notifications via a [`Client`].
#[derive(Debug, Clone)]
pub struct ClientHandle {
    queue_tx: mpsc::UnboundedSender<Request>,
    next_uid: Arc<AtomicU64>,
    timeout: Option<Duration>,
}

impl ClientHandle {
    /// Set the response timeout for calls made via this handle. `None` waits
    /// indefinitely.
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// The response timeout for calls made via this handle.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// Send a command and wait for its response, returning the response
    /// payload.
    ///
    /// Dropping the returned future cancels the call.
    pub async fn call(&self, vendor: VendorId, command: CommandId, payload: impl Into<Bytes>) -> Result<Bytes, Error> {
        let uid = self.next_uid.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();

        let call = Call { uid, vendor, command, payload: payload.into(), sender };

        self.queue_tx.unbounded_send(Request::Call(call))
            .map_err(|_| Error::Aborted)?;

        // Cancel the call if we time out or the future gets dropped.
        let mut guard = CancelOnDrop { uid, queue_tx: &self.queue_tx, armed: true };

        let response = async {
            let result = receiver.await.unwrap_or(Err(Error::Aborted));
            guard.armed = false;
            result
        };

        match self.timeout {
            Some(timeout) => tokio::time::timeout(timeout, response).await
                .unwrap_or(Err(Error::Timeout)),
            None => response.await,
        }
    }

    /// Send a packet without waiting for a response.
    ///
    /// Responses to such packets are not matched to any call, but can be
    /// received via [`ClientHandle::packets`].
    pub fn send(&self, packet: Packet) -> Result<(), Error> {
        self.queue_tx.unbounded_send(Request::Send { packet })
            .map_err(|_| Error::Aborted)
    }

    /// Subscribe to notifications sent by the device, from all vendors.
    ///
    /// The subscription only receives notifications that arrive after it has
    /// been registered, which happens before any command sent via any handle
    /// after this call.
    pub fn notifications(&self) -> Result<Subscription, Error> {
        self.subscribe(Filter::Notifications)
    }

    /// Subscribe to all packets received from the device, including responses
    /// and notifications. Useful for debugging.
    pub fn packets(&self) -> Result<Subscription, Error> {
        self.subscribe(Filter::All)
    }

    fn subscribe(&self, filter: Filter) -> Result<Subscription, Error> {
        let (sender, receiver) = mpsc::unbounded();

        self.queue_tx.unbounded_send(Request::Subscribe(Subscriber { filter, sender }))
            .map_err(|_| Error::Aborted)?;

        Ok(Subscription { receiver })
    }
}


/// Stream of packets received from the device. Ends when the client is
/// terminated or dropped.
#[derive(Debug)]
pub struct Subscription {
    receiver: mpsc::UnboundedReceiver<Packet>,
}

impl Stream for Subscription {
    type Item = Packet;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.receiver).poll_next(cx)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.receiver.size_hint()
    }
}

impl FusedStream for Subscription {
    fn is_terminated(&self) -> bool {
        self.receiver.is_terminated()
    }
}


#[derive(Debug)]
enum Request {
    Call(Call),
    Cancel { uid: u64 },
    Send { packet: Packet },
    Subscribe(Subscriber),
}

#[derive(Debug)]
struct Call {
    uid: u64,
    vendor: VendorId,
    command: CommandId,
    payload: Bytes,
    sender: oneshot::Sender<Result<Bytes, Error>>,
}

impl Call {
    fn key(&self) -> (VendorId, CommandId) {
        (self.vendor, self.command)
    }
}

#[derive(Debug)]
struct Subscriber {
    filter: Filter,
    sender: mpsc::UnboundedSender<Packet>,
}

#[derive(Debug, Clone, Copy)]
enum Filter {
    Notifications,
    All,
}

impl Filter {
    fn matches(&self, packet: &Packet) -> bool {
        match self {
            Self::Notifications => packet.kind == PacketKind::Notification,
            Self::All => true,
        }
    }
}

struct CancelOnDrop<'a> {
    uid: u64,
    queue_tx: &'a mpsc::UnboundedSender<Request>,
    armed: bool,
}

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.queue_tx.unbounded_send(Request::Cancel { uid: self.uid });
        }
    }
}


#[cfg(test)]
mod test {
    use super::*;
    use crate::codec::Codec;

    use tokio::io::DuplexStream;
    use tokio_util::codec::Framed;

    const VENDOR: VendorId = VendorId(0x2e50);
    const CMD_A: CommandId = CommandId::new(0x11, 0x00);
    const CMD_B: CommandId = CommandId::new(0x11, 0x06);

    type Device = Framed<DuplexStream, Codec>;

    fn setup() -> (ClientHandle, Device, tokio::task::JoinHandle<Result<(), Error>>) {
        let (host, device) = tokio::io::duplex(1024);

        let mut client = Client::new(Codec::new(4).wrap(host));
        let handle = client.handle();
        let task = tokio::spawn(async move { client.run().await });

        (handle, Codec::new(4).wrap(device), task)
    }

    fn response(command: CommandId, kind: PacketKind, payload: &'static [u8]) -> Packet {
        Packet { vendor: VENDOR, command, kind, payload: Bytes::from_static(payload) }
    }

    async fn recv(device: &mut Device) -> Packet {
        device.next().await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn test_call() {
        let (handle, mut device, _task) = setup();

        let device = async move {
            let packet = recv(&mut device).await;
            assert_eq!(packet, Packet::command(VENDOR, CMD_A, vec![0x01]));

            device.send(response(CMD_A, PacketKind::Response, &[0x02])).await.unwrap();
            device
        };

        let (result, _device) = tokio::join!(handle.call(VENDOR, CMD_A, vec![0x01]), device);
        assert_eq!(result.unwrap(), Bytes::from_static(&[0x02]));
    }

    #[tokio::test]
    async fn test_call_error() {
        let (handle, mut device, _task) = setup();

        let device = async move {
            recv(&mut device).await;
            device.send(response(CMD_A, PacketKind::Error, &[0x05])).await.unwrap();
            device
        };

        let (result, _device) = tokio::join!(handle.call(VENDOR, CMD_A, Bytes::new()), device);

        match result {
            Err(Error::Rejected(e)) => assert_eq!(e.status(), Some(0x05)),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_call_queued() {
        let (handle, mut device, _task) = setup();

        let device = async move {
            // Only one of the calls for command A must be in flight at a time,
            // a call for command B can go out in parallel.
            let first = recv(&mut device).await;
            let second = recv(&mut device).await;
            assert_eq!(first.command, CMD_A);
            assert_eq!(second.command, CMD_B);

            let none = tokio::time::timeout(Duration::from_millis(10), device.next()).await;
            assert!(none.is_err());

            device.send(response(CMD_B, PacketKind::Response, &[0xb0])).await.unwrap();
            device.send(response(CMD_A, PacketKind::Response, &[0xa0])).await.unwrap();

            let third = recv(&mut device).await;
            assert_eq!(third.command, CMD_A);
            assert_eq!(third.payload, Bytes::from_static(&[0x02]));

            device.send(response(CMD_A, PacketKind::Response, &[0xa1])).await.unwrap();
            device
        };

        let (a0, a1, b0, _device) = tokio::join!(
            handle.call(VENDOR, CMD_A, vec![0x01]),
            handle.call(VENDOR, CMD_A, vec![0x02]),
            handle.call(VENDOR, CMD_B, vec![0x03]),
            device,
        );

        assert_eq!(a0.unwrap(), Bytes::from_static(&[0xa0]));
        assert_eq!(a1.unwrap(), Bytes::from_static(&[0xa1]));
        assert_eq!(b0.unwrap(), Bytes::from_static(&[0xb0]));
    }

    #[tokio::test(start_paused = true)]
    async fn test_call_timeout() {
        let (handle, mut device, _task) = setup();
        let handle = handle.with_timeout(Some(Duration::from_secs(1)));

        // The device never responds to the first call.
        let result = handle.call(VENDOR, CMD_A, vec![0x01]).await;
        assert!(matches!(result, Err(Error::Timeout)));
        assert_eq!(recv(&mut device).await.payload, Bytes::from_static(&[0x01]));

        // The timed-out call must not block further calls.
        let device = async move {
            assert_eq!(recv(&mut device).await.payload, Bytes::from_static(&[0x02]));
            device.send(response(CMD_A, PacketKind::Response, &[0xa0])).await.unwrap();
            device
        };

        let (result, _device) = tokio::join!(handle.call(VENDOR, CMD_A, vec![0x02]), device);
        assert_eq!(result.unwrap(), Bytes::from_static(&[0xa0]));
    }

    #[tokio::test]
    async fn test_subscriptions() {
        let (handle, mut device, _task) = setup();

        let mut notifications = handle.notifications().unwrap();
        let mut packets = handle.packets().unwrap();

        // Make sure the subscriptions are registered before the device sends
        // anything, by waiting for a command to go through.
        let device_task = async move {
            recv(&mut device).await;
            device.send(response(CMD_A, PacketKind::Response, &[])).await.unwrap();
            device
        };
        let (result, mut device) = tokio::join!(handle.call(VENDOR, CMD_A, Bytes::new()), device_task);
        result.unwrap();

        let notification = response(CMD_B, PacketKind::Notification, &[0x42]);
        let unsolicited = response(CMD_B, PacketKind::Response, &[0x43]);

        device.send(unsolicited.clone()).await.unwrap();
        device.send(notification.clone()).await.unwrap();

        assert_eq!(notifications.next().await.unwrap(), notification);

        assert_eq!(packets.next().await.unwrap().command, CMD_A);
        assert_eq!(packets.next().await.unwrap(), unsolicited);
        assert_eq!(packets.next().await.unwrap(), notification);
    }

    #[tokio::test]
    async fn test_disconnect() {
        let (handle, mut device, task) = setup();

        let call = {
            let handle = handle.clone();
            tokio::spawn(async move { handle.call(VENDOR, CMD_A, Bytes::new()).await })
        };

        // Close the connection while the call is pending.
        recv(&mut device).await;
        drop(device);

        assert!(matches!(task.await.unwrap(), Err(Error::Disconnected)));
        assert!(matches!(call.await.unwrap(), Err(Error::Disconnected)));

        // New calls must fail immediately.
        let result = handle.call(VENDOR, CMD_A, Bytes::new()).await;
        assert!(matches!(result, Err(Error::Aborted)));
    }
}
