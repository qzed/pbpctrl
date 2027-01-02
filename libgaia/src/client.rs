//! GAIA client.
//!
//! The [`Client`] drives the connection and must be polled via
//! [`Client::run`]. Commands are sent and notifications received via one or
//! more [`ClientHandle`]s.
//!
//! GAIA has no sequence numbers or similar means to match a response to its
//! command: A response is matched only by vendor and command ID. The client
//! therefore keeps at most one command per vendor and command ID in flight and
//! queues any further ones until the first one has been completed, i.e. its
//! response (or error) has been received or it has timed out, even if its
//! caller is gone.
//!
//! If a device responds after the call has timed out, that response may be
//! mistaken for the response to the next command with the same ID.
//!
//! Each packet is written to the connection on its own, i.e. several ones are
//! not combined into a single write.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;

use futures::channel::{mpsc, oneshot};
use futures::stream::{FusedStream, SplitSink, SplitStream};
use futures::{Sink, SinkExt, Stream, StreamExt};

use tokio::time::Instant;

use crate::packet::{CommandId, Packet, PacketKind, VendorId};


/// Default time to wait for a response before a call fails.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);


/// Error returned by client operations.
#[derive(Debug)]
pub enum Error {
    /// The underlying transport failed.
    Io(std::io::Error),

    /// The connection has been closed before the device responded. It may have
    /// received the command.
    Disconnected,

    /// The connection has been closed before the command was sent, or the
    /// client has been terminated or dropped. In the latter case, the device
    /// may have received the command.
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
            Self::Aborted => write!(f, "connection closed or client terminated"),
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

    /// Default timeout for handles created via this client.
    timeout: Duration,

    /// Packets to be written.
    outgoing: VecDeque<Packet>,

    /// Whether there may be packets that have not been written completely.
    writing: bool,

    /// Calls that have been sent and are waiting for a response.
    pending: Vec<PendingCall>,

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
            timeout: DEFAULT_TIMEOUT,
            outgoing: VecDeque::new(),
            writing: false,
            pending: Vec::new(),
            waiting: VecDeque::new(),
            subscribers: Vec::new(),
        }
    }

    /// Set the default response timeout for handles created after this call.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Create a new handle for sending commands and receiving notifications.
    pub fn handle(&self) -> ClientHandle {
        ClientHandle {
            queue_tx: self.queue_tx.clone(),
            timeout: self.timeout,
        }
    }

    /// Process incoming packets and outgoing commands.
    ///
    /// Runs until the connection is closed or fails. Calls still in flight at
    /// that point fail with [`Error::Disconnected`], ones that have not been
    /// sent with [`Error::Aborted`], and no new calls are accepted afterwards.
    pub async fn run(&mut self) -> Result<(), Error> {
        let result = self.run_loop().await;

        // Calls that have not been sent are aborted by dropping them.
        self.queue_rx.close();
        while self.queue_rx.try_recv().is_ok() {}
        self.waiting.clear();

        // Calls in flight will not receive any response anymore.
        for pending in self.pending.drain(..) {
            let _ = pending.call.sender.send(Err(Error::Disconnected));
        }

        result
    }

    async fn run_loop(&mut self) -> Result<(), Error> {
        loop {
            let deadline = self.pending.iter().filter_map(|pending| pending.deadline).min();

            tokio::select! {
                // Read first, so that a response that has arrived in time counts
                // even if we have been held up.
                biased;
                packet = self.io_rx.next() => {
                    match packet {
                        Some(packet) => self.process_packet(packet?),
                        None => return Err(Error::Disconnected),
                    }
                },
                request = self.queue_rx.next() => {
                    match request {
                        Some(request) => self.process_request(request),
                        None => return Err(Error::Aborted),     // terminated
                    }
                },
                // Does not hold up anything else if the connection is stalled.
                result = write(&mut self.io_tx, &mut self.outgoing), if self.writing => {
                    result?;
                    self.writing = false;
                },
                () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                    self.expire();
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

        write(&mut self.io_tx, &mut self.outgoing).await?;
        self.io_tx.close().await?;
        Ok(())
    }

    fn process_packet(&mut self, packet: Packet) {
        tracing::trace!(%packet, "received packet");

        match packet.kind {
            PacketKind::Response | PacketKind::Error | PacketKind::Notification => {
                self.complete(&packet);
            },
            PacketKind::Command => {
                tracing::debug!(%packet, "received command from device");
            },
        }

        self.publish(&packet);
    }

    fn process_request(&mut self, request: Request) {
        match request {
            Request::Call(call) => {
                if self.pending.iter().any(|pending| pending.call.key() == call.key()) {
                    tracing::trace!(vendor=%call.vendor, command=%call.command, "queuing command, waiting for pending one");
                    self.waiting.push_back(call);
                } else {
                    self.start(call);
                }
            },
            Request::Send { packet } => {
                self.send(packet);
            },
            Request::Subscribe(subscriber) => {
                self.subscribers.push(subscriber);
            },
        }
    }

    /// Send the command of a call and start its time limit. Returns `false` if
    /// the caller is no longer interested in it.
    fn start(&mut self, call: Call) -> bool {
        if call.sender.is_canceled() {
            return false;
        }

        let packet = Packet::command(call.vendor, call.command, call.payload.clone());
        let deadline = Instant::now().checked_add(call.timeout);

        self.pending.push(PendingCall { call, deadline });
        self.send(packet);
        true
    }

    fn start_next(&mut self, key: (VendorId, CommandId)) {
        while let Some(index) = self.waiting.iter().position(|call| call.key() == key) {
            let call = self.waiting.remove(index).unwrap();

            if self.start(call) {
                break;
            }
        }
    }

    /// Fail the calls that the device has not responded to in time.
    fn expire(&mut self) {
        let now = Instant::now();
        let is_expired = |pending: &PendingCall| pending.deadline.is_some_and(|deadline| deadline <= now);

        while let Some(index) = self.pending.iter().position(is_expired) {
            let call = self.pending.swap_remove(index).call;
            let key = call.key();

            tracing::trace!(vendor=%call.vendor, command=%call.command, "command timed out");
            let _ = call.sender.send(Err(Error::Timeout));
            self.start_next(key);
        }
    }

    /// Complete the call that the packet responds to or confirms, if any.
    fn complete(&mut self, packet: &Packet) {
        let Some(index) = self.pending.iter().position(|pending| pending.call.is_completed_by(packet)) else {
            if packet.kind != PacketKind::Notification {
                tracing::debug!(%packet, "received response without pending command");
            }
            return;
        };

        let call = self.pending.swap_remove(index).call;
        let key = call.key();

        let result = match packet.kind {
            PacketKind::Error => Err(Error::Rejected(ErrorResponse {
                vendor: packet.vendor,
                command: packet.command,
                payload: packet.payload.clone(),
            })),
            _ => Ok(packet.clone()),
        };

        if call.sender.send(result).is_err() {
            tracing::debug!(%packet, "received response for abandoned command");
        }

        self.start_next(key);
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

    fn send(&mut self, packet: Packet) {
        tracing::trace!(%packet, "sending packet");

        self.outgoing.push_back(packet);
        self.writing = true;
    }
}

/// Write all packets. Can be aborted without losing any.
///
/// Each one is written on its own, as devices may ignore further ones in the
/// same RFCOMM frame.
async fn write<S>(io_tx: &mut SplitSink<S, Packet>, packets: &mut VecDeque<Packet>) -> Result<(), std::io::Error>
where
    S: Sink<Packet, Error = std::io::Error>,
{
    // There may be one left from the last time.
    io_tx.flush().await?;

    while !packets.is_empty() {
        poll_fn(|cx| io_tx.poll_ready_unpin(cx)).await?;

        if let Some(packet) = packets.pop_front() {
            io_tx.start_send_unpin(packet)?;
        }
        io_tx.flush().await?;
    }

    Ok(())
}


/// Handle for sending commands and receiving notifications via a [`Client`].
#[derive(Debug, Clone)]
pub struct ClientHandle {
    queue_tx: mpsc::UnboundedSender<Request>,
    timeout: Duration,
}

impl ClientHandle {
    /// Set the response timeout for calls made via this handle.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The response timeout for calls made via this handle.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Send a command and wait for its response, returning the response
    /// payload.
    ///
    /// The timeout starts once the command is sent, i.e. does not include
    /// waiting for an earlier one with the same ID. Dropping the returned
    /// future before that discards the command. Later on, it only stops waiting
    /// for the response, which still has to arrive or time out before the next
    /// command with the same ID is sent.
    ///
    /// The client has to be running for this to complete, also for the timeout.
    pub async fn call(&self, vendor: VendorId, command: CommandId, payload: impl Into<Bytes>) -> Result<Bytes, Error> {
        Ok(self.request(vendor, command, payload.into(), None).await?.payload)
    }

    /// Same as [`ClientHandle::call`], for commands that the device may confirm
    /// with the given notification (command ID and payload) instead of a
    /// response. Returns whichever arrives first.
    pub async fn call_or_notified(
        &self,
        vendor: VendorId,
        command: CommandId,
        payload: impl Into<Bytes>,
        notification: (CommandId, Bytes),
    ) -> Result<Packet, Error> {
        self.request(vendor, command, payload.into(), Some(notification)).await
    }

    async fn request(
        &self,
        vendor: VendorId,
        command: CommandId,
        payload: Bytes,
        notification: Option<(CommandId, Bytes)>,
    ) -> Result<Packet, Error> {
        let (sender, receiver) = oneshot::channel();
        let call = Call { vendor, command, payload, notification, timeout: self.timeout, sender };

        self.queue_tx.unbounded_send(Request::Call(call))
            .map_err(|_| Error::Aborted)?;

        receiver.await.unwrap_or(Err(Error::Aborted))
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
    Send { packet: Packet },
    Subscribe(Subscriber),
}

#[derive(Debug)]
struct Call {
    vendor: VendorId,
    command: CommandId,
    payload: Bytes,

    /// Command ID and payload of the notification that also completes this.
    notification: Option<(CommandId, Bytes)>,

    timeout: Duration,
    sender: oneshot::Sender<Result<Packet, Error>>,
}

impl Call {
    fn key(&self) -> (VendorId, CommandId) {
        (self.vendor, self.command)
    }

    fn is_completed_by(&self, packet: &Packet) -> bool {
        if packet.kind != PacketKind::Notification {
            return self.key() == (packet.vendor, packet.command);
        }

        self.vendor == packet.vendor
            && self.notification.as_ref().is_some_and(|(command, payload)| {
                *command == packet.command && *payload == packet.payload
            })
    }
}

/// A call that has been sent.
#[derive(Debug)]
struct PendingCall {
    call: Call,

    /// When this times out, if that can be represented.
    deadline: Option<Instant>,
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
        let handle = handle.with_timeout(Duration::from_secs(1));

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

    /// The time waiting for earlier calls does not count for the timeout.
    #[tokio::test(start_paused = true)]
    async fn test_call_timeout_queued() {
        let (handle, mut device, _task) = setup();

        let respond = async {
            for _ in 0..3 {
                recv(&mut device).await;
                tokio::time::sleep(DEFAULT_TIMEOUT * 3 / 4).await;
                device.send(response(CMD_A, PacketKind::Response, &[])).await.unwrap();
            }
        };
        let call = || handle.call(VENDOR, CMD_A, Bytes::new());

        let (first, second, third, ()) = tokio::join!(call(), call(), call(), respond);
        assert!(matches!((&first, &second, &third), (Ok(_), Ok(_), Ok(_))), "{first:?}, {second:?}, {third:?}");
    }

    /// Calls also time out if nothing can be sent, however much there is.
    #[tokio::test(start_paused = true)]
    async fn test_call_timeout_stalled() {
        let (handle, _device, _task) = setup();
        let start = Instant::now();

        let calls = (0..20).map(|id| handle.call(VENDOR, CommandId::new(0x11, id), vec![0x00; 2000]));
        for result in futures::future::join_all(calls).await {
            assert!(matches!(result, Err(Error::Timeout)));
        }
        assert_eq!(start.elapsed(), DEFAULT_TIMEOUT);
    }

    /// Each packet is written on its own, also if there are several at once.
    #[tokio::test]
    async fn test_separate_writes() {
        let (written, mut writes) = mpsc::unbounded();
        let io = tokio::io::join(tokio::io::empty(), Writes(written));
        let mut client = Client::new(Codec::new(4).wrap(io));

        let packets = [&[0x01][..], &[0x02, 0x03][..]]
            .map(|payload| Packet::command(VENDOR, CMD_A, Bytes::from_static(payload)));
        for packet in packets.clone() {
            client.send(packet);
        }
        client.terminate().await.unwrap();

        for packet in packets {
            let mut encoded = bytes::BytesMut::new();
            tokio_util::codec::Encoder::encode(&mut Codec::new(4), packet, &mut encoded).unwrap();
            assert_eq!(writes.next().await.unwrap(), encoded);
        }
    }

    /// Reports each write.
    struct Writes(mpsc::UnboundedSender<Vec<u8>>);

    impl tokio::io::AsyncWrite for Writes {
        fn poll_write(self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
            self.0.unbounded_send(buf.to_vec()).unwrap();
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// A response that has arrived in time counts, even if the client only gets
    /// to run later.
    #[tokio::test(start_paused = true)]
    async fn test_call_held_up() {
        for _ in 0..20 {
            let (host, device) = tokio::io::duplex(1024);
            let mut client = Client::new(Codec::new(4).wrap(host));
            let mut device = Codec::new(4).wrap(device);
            let handle = client.handle();
            let mut call = std::pin::pin!(handle.call(VENDOR, CMD_A, Bytes::new()));

            tokio::select! {
                _ = client.run() => unreachable!(),
                _ = &mut call => unreachable!(),
                _ = recv(&mut device) => {},
            }

            device.send(response(CMD_A, PacketKind::Response, &[0x01])).await.unwrap();
            tokio::time::advance(2 * DEFAULT_TIMEOUT).await;

            tokio::select! {
                _ = client.run() => unreachable!(),
                result = &mut call => assert_eq!(result.unwrap()[..], [0x01]),
            }
        }
    }

    /// Some commands are confirmed by a notification instead of a response,
    /// which does not hold up the next one.
    #[tokio::test(start_paused = true)]
    async fn test_call_or_notified() {
        let (handle, mut device, _task) = setup();
        let notification = (CMD_B, Bytes::from_static(&[0x01]));
        let call = || handle.call_or_notified(VENDOR, CMD_A, Bytes::new(), notification.clone());

        let respond = async {
            // Must be sent after the command, and be the right one.
            device.send(response(CMD_B, PacketKind::Notification, &[0x01])).await.unwrap();
            recv(&mut device).await;
            device.send(response(CMD_B, PacketKind::Notification, &[0x02])).await.unwrap();
            device.send(response(CMD_A, PacketKind::Notification, &[0x01])).await.unwrap();
            assert!(tokio::time::timeout(Duration::from_secs(1), recv(&mut device)).await.is_err());

            device.send(response(CMD_B, PacketKind::Notification, &[0x01])).await.unwrap();
            recv(&mut device).await;
            device.send(response(CMD_A, PacketKind::Response, &[0x03])).await.unwrap();
        };

        // The first notification may arrive before any command has been sent.
        let calls = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            tokio::join!(call(), call())
        };
        let ((first, second), ()) = tokio::join!(calls, respond);
        assert_eq!(first.unwrap().kind, PacketKind::Notification);
        assert_eq!(second.unwrap().payload[..], [0x03]);
    }

    /// The response to a call that has been dropped is not used for the next
    /// one.
    #[tokio::test(start_paused = true)]
    async fn test_call_dropped() {
        let (handle, mut device, _task) = setup();
        let call = |payload: u8| handle.call(VENDOR, CMD_A, vec![payload]);
        let dropped = |payload| tokio::time::timeout(Duration::from_millis(100), call(payload));

        // One that has been sent, and one that has not.
        assert!(dropped(0x01).await.is_err());
        assert!(dropped(0x02).await.is_err());

        let respond = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            for payload in [0x01, 0x03] {
                let packet = recv(&mut device).await;
                assert_eq!(packet.payload[..], [payload]);
                device.send(Packet { kind: PacketKind::Response, ..packet }).await.unwrap();
            }
        };

        let (result, ()) = tokio::join!(call(0x03), respond);
        assert_eq!(result.unwrap()[..], [0x03]);

        // The next one is sent nevertheless if there is no response.
        let start = Instant::now();
        assert!(dropped(0x04).await.is_err());
        assert!(matches!(call(0x05).await, Err(Error::Timeout)));
        assert_eq!(start.elapsed(), 2 * DEFAULT_TIMEOUT);
        assert_eq!(recv(&mut device).await.payload[..], [0x04]);
        assert_eq!(recv(&mut device).await.payload[..], [0x05]);
    }

    #[tokio::test]
    async fn test_disconnect() {
        let (handle, mut device, task) = setup();

        // The second one is not sent before the first one has completed.
        let calls = {
            let handle = handle.clone();
            tokio::spawn(async move {
                let call = || handle.call(VENDOR, CMD_A, Bytes::new());
                tokio::join!(call(), call())
            })
        };

        // Close the connection while the calls are pending.
        recv(&mut device).await;
        drop(device);

        assert!(matches!(task.await.unwrap(), Err(Error::Disconnected)));
        assert!(matches!(calls.await.unwrap(), (Err(Error::Disconnected), Err(Error::Aborted))));

        // New calls must fail immediately.
        let result = handle.call(VENDOR, CMD_A, Bytes::new()).await;
        assert!(matches!(result, Err(Error::Aborted)));
    }
}
