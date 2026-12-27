use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::task::Poll;

use futures::{Sink, SinkExt, Stream, StreamExt};
use futures::channel::mpsc;
use futures::stream::{SplitSink, SplitStream, FusedStream};

use prost::Message;

use super::id::Path;
use super::status::{Status, Error};
use super::types::{RpcType, RpcPacket, PacketType};


#[derive(Debug)]
pub struct Client<S> {
    /// Stream for lower-level transport.
    io_rx: SplitStream<S>,

    /// Sink for lower-level transport.
    io_tx: SplitSink<S, RpcPacket>,

    /// Queue receiver for requests to be processed and sent by us.
    queue_rx: mpsc::UnboundedReceiver<CallRequest>,

    /// Queue sender for requests to be processed by us. Counter-part for
    /// `queue_rx`, used by callers via `ClientHandle` to initiate new calls.
    queue_tx: mpsc::UnboundedSender<CallRequest>,

    /// Counter for call IDs, see [`ClientHandle::next_call_id`].
    call_ids: Arc<AtomicU32>,

    /// Pending RPC calls, waiting for a response.
    pending: Vec<Call>,
}

impl<S, E> Client<S>
where
    S: Sink<RpcPacket>,
    S: Stream<Item = Result<RpcPacket, E>> + Unpin,
    Error: From<S::Error>,
    Error: From<E>,
{
    pub fn new(stream: S) -> Client<S> {
        let (io_tx, io_rx) = stream.split();
        let (queue_tx, queue_rx) = mpsc::unbounded();

        Client {
            io_rx,
            io_tx,
            queue_rx,
            queue_tx,
            call_ids: Default::default(),
            pending: Vec::new(),
        }
    }

    pub fn handle(&self) -> ClientHandle {
        ClientHandle {
            queue_tx: self.queue_tx.clone(),
            call_ids: self.call_ids.clone(),
        }
    }

    pub async fn run(&mut self) -> Result<(), Error> {
        // Process the request queue first in case we are trying to catch some
        // early RPC responses via open() calls.
        while let Ok(request) = self.queue_rx.try_recv() {
            self.process_request(request).await?;
        }

        loop {
            tokio::select! {
                packet = self.io_rx.next() => {
                    let packet = packet
                        .ok_or_else(|| Error::connection_lost("underlying IO stream closed"))??;

                    self.process_packet(packet).await?;
                },
                request = self.queue_rx.next() => {
                    // SAFETY: We hold both sender and receiver parts and are
                    // the only ones allowed to close this queue. Therefore, it
                    // will always be open here.
                    let request = request.expect("request queue closed unexpectedly");

                    self.process_request(request).await?;
                },
            }
        }
    }

    pub async fn terminate(&mut self) -> Result<(), Error> {
        tracing::trace!("terminating client");

        // Collect messages to be sent instead of directly sending them. We
        // process infallible (local) operations first, before we try to
        // communicate with the RPC peer, which is fallible.
        let mut send = Vec::new();

        // Close our request queue.
        self.queue_rx.close();

        // Process all pending requests. Abort requests for new calls and
        // send/forward any errors. As the queue is closed, try_recv() returns an
        // error once all remaining requests have been processed.
        while let Ok(msg) = self.queue_rx.try_recv() {
            match msg {
                // Drop new requests, which notifies the caller.
                CallRequest::New { .. } => {},
                CallRequest::Error { uid, code, tx } => {
                    // Process error requests as normal: Send error message to
                    // peer, remove and complete call.
                    if let Some(mut call) = self.find_and_remove_call(uid) {
                        call.complete_with_error(code.into()).await;
                        if tx {
                            send.push((uid, code));
                        }
                    }
                },
            }
        }

        // Cancel all pending RPCs and remove them from the list.
        // Dropping them notifies the callers.
        for call in self.pending.drain(..) {
            send.push((call.uid, Status::Cancelled));
        }

        // Define functions because async try-catch blocks aren't a thing yet...
        async fn do_send<S, E>(client: &mut Client<S>, send: Vec<(CallUid, Status)>) -> Result<(), Error>
        where
            S: Sink<RpcPacket>,
            S: Stream<Item = Result<RpcPacket, E>> + Unpin,
            Error: From<S::Error>,
            Error: From<E>,
        {
            for (uid, code) in send {
                client.send_client_error(uid, code).await?;
            }
            Ok(())
        }

        async fn do_close<S, E>(client: &mut Client<S>) -> Result<(), Error>
        where
            S: Sink<RpcPacket>,
            S: Stream<Item = Result<RpcPacket, E>> + Unpin,
            Error: From<S::Error>,
            Error: From<E>,
        {
            client.io_tx.close().await?;
            Ok(())
        }

        // Try to send cancel/error messages.
        let res_send = do_send(self, send).await;

        // Try to close the transport.
        let res_close = do_close(self).await;

        // Return the first error.
        res_send?;
        res_close
    }

    async fn process_packet(&mut self, packet: RpcPacket) -> Result<(), Error> {
        tracing::trace!(
            "received packet: type=0x{:02x}, channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
            packet.r#type, packet.channel_id, packet.service_id, packet.method_id, packet.call_id
        );

        let ty = packet.r#type;
        let ty = PacketType::try_from(ty);

        match ty {
            Ok(PacketType::Response) => {
                self.rpc_complete(packet).await
            },
            Ok(PacketType::ServerError) => {
                self.rpc_complete_with_error(packet).await
            },
            Ok(PacketType::ServerStream) => {
                self.rpc_stream_push(packet).await?
            },
            Ok(_) => {
                tracing::error!(
                    "unsupported packet type: type=0x{:02x}, channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
                    packet.r#type, packet.channel_id, packet.service_id, packet.method_id, packet.call_id
                );
            },
            Err(_) => {
                tracing::error!(
                    "unknown packet type: type=0x{:02x}, channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
                    packet.r#type, packet.channel_id, packet.service_id, packet.method_id, packet.call_id
                );
            },
        }

        Ok(())
    }

    async fn rpc_complete(&mut self, packet: RpcPacket) {
        let uid = CallUid::from_packet(&packet);
        let call = self.find_and_remove_call(uid);

        match call {
            Some(mut call) => {     // pending call found, complete rpc
                tracing::trace!(
                    "completing rpc: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
                    packet.channel_id, packet.service_id, packet.method_id, packet.call_id
                );

                if packet.status != 0 {
                    tracing::warn!(
                        "completing rpc with non-zero status: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}, status={}",
                        packet.channel_id, packet.service_id, packet.method_id, packet.call_id, packet.status
                    );
                }

                let status = Status::from(packet.status);
                call.complete(packet.payload, status).await;
            },
            None => {               // no pending call found, silently drop packet
                tracing::debug!(
                    "received response for non-pending rpc: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
                    packet.channel_id, packet.service_id, packet.method_id, packet.call_id
                );
            },
        }
    }

    async fn rpc_complete_with_error(&mut self, packet: RpcPacket) {
        let uid = CallUid::from_packet(&packet);
        let call = self.find_and_remove_call(uid);

        match call {
            Some(mut call) => {     // pending call found, complete rpc with error
                tracing::trace!(
                    "completing rpc with error: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}, status={}",
                    packet.channel_id, packet.service_id, packet.method_id, packet.call_id, packet.status
                );

                let status = Status::from(packet.status);
                call.complete_with_error(status.into()).await;
            },
            None => {               // no pending call found, silently drop packet
                tracing::debug!(
                    "received error for non-pending rpc: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}, status={}",
                    packet.channel_id, packet.service_id, packet.method_id, packet.call_id, packet.status
                );
            },
        }
    }

    async fn rpc_stream_push(&mut self, packet: RpcPacket) -> Result<(), Error> {
        let uid = CallUid::from_packet(&packet);
        let call = self.find_call_mut(uid);

        match call {
            Some(call) => {         // pending call found, forward packet to caller
                tracing::trace!(
                    "pushing server stream packet to caller: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
                    packet.channel_id, packet.service_id, packet.method_id, packet.call_id
                );

                if call.ty.has_server_stream() {    // packet was expected, forward it
                    call.push_item(packet.payload).await;
                } else {            // this type of rpc doesn't expect streaming packets from the server
                    // SAFETY: We are the only ones that can add, remove, or
                    //         otherwise modify items in-between the above find
                    //         operation and this one as we have the lock.
                    let mut call = self.find_and_remove_call(uid).unwrap();

                    tracing::warn!(
                        "received stream packet for non-stream rpc: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
                        packet.channel_id, packet.service_id, packet.method_id, packet.call_id
                    );

                    call.complete_with_error(Status::InvalidArgument.into()).await;
                    self.send_client_error(uid, Status::InvalidArgument).await?;
                }
            },
            None => {               // no pending call found, try to notify server
                tracing::debug!(
                    "received stream packet for non-pending rpc: service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
                    packet.service_id, packet.method_id, packet.call_id
                );

                self.send_client_error(uid, Status::FailedPrecondition).await?;
            },
        }

        Ok(())
    }

    async fn process_request(&mut self, request: CallRequest) -> Result<(), Error> {
        match request {
            CallRequest::New { call, payload, tx } => {
                let uid = call.uid;

                let packet = RpcPacket {
                    r#type: PacketType::Request.into(),
                    channel_id: uid.channel,
                    service_id: uid.service,
                    method_id: uid.method,
                    payload,
                    status: Status::Ok as _,
                    call_id: uid.call,
                };

                let action = if tx { "starting" } else { "opening" };
                tracing::trace!(
                    "{} rpc: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
                    action, packet.channel_id, packet.service_id, packet.method_id, packet.call_id,
                );

                self.pending.push(call);
                if tx {
                    self.send(packet).await?;
                }

                Ok(())
            },
            CallRequest::Error { uid, code, tx } => {
                match self.find_and_remove_call(uid) {
                    Some(mut call) => {
                        tracing::trace!(
                            "cancelling active rpc with code: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}, code={}",
                            uid.channel, uid.service, uid.method, uid.call, code as u32,
                        );

                        call.complete_with_error(code.into()).await;
                        if tx {
                            self.send_client_error(uid, code).await?;
                        }

                        Ok(())
                    },
                    None => {
                        tracing::trace!(
                            "received error request for non-pending rpc: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}, code={}",
                            uid.channel, uid.service, uid.method, uid.call, code as u32,
                        );
                        Ok(())
                    },
                }
            },
        }
    }

    fn find_and_remove_call(&mut self, uid: CallUid) -> Option<Call> {
        self.find_call(uid).map(|index| self.pending.remove(index))
    }

    fn find_call_mut(&mut self, uid: CallUid) -> Option<&mut Call> {
        self.find_call(uid).map(|index| &mut self.pending[index])
    }

    /// Index of the pending call with the given ID. Peers that do not support
    /// call IDs always send [`LEGACY_CALL_ID`], which is used for the oldest
    /// call of the method.
    fn find_call(&self, uid: CallUid) -> Option<usize> {
        let find = |matches: &dyn Fn(&CallUid) -> bool| self.pending.iter().position(|call| matches(&call.uid));

        find(&|other| *other == uid).or_else(|| {
            let is_legacy = uid.call == LEGACY_CALL_ID;
            is_legacy.then(|| find(&|other| CallUid { call: uid.call, ..*other } == uid))?
        })
    }

    async fn send_client_error(&mut self, uid: CallUid, status: Status) -> Result<(), Error> {
        let status: u32 = status.into();

        tracing::trace!(
            "sending client error packet: status={}, channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}",
            status, uid.channel, uid.service, uid.method, uid.call,
        );

        let error_packet = RpcPacket {
            r#type: PacketType::ClientError as _,
            channel_id: uid.channel,
            service_id: uid.service,
            method_id: uid.method,
            call_id: uid.call,
            payload: Vec::new(),
            status,
        };

        self.send(error_packet).await
    }

    async fn send(&mut self, packet: RpcPacket) -> Result<(), Error> {
        self.io_tx.send(packet).await?;
        Ok(())
    }
}


/// Call ID of peers that do not support call IDs.
const LEGACY_CALL_ID: u32 = 0;

/// Call ID of messages that the peer sends without being asked.
const OPEN_CALL_ID: u32 = u32::MAX;


#[derive(Debug, Clone)]
pub struct ClientHandle {
    queue_tx: mpsc::UnboundedSender<CallRequest>,
    call_ids: Arc<AtomicU32>,
}

impl ClientHandle {
    /// Get an ID for a new call. These are unique, as a response may still
    /// arrive after its call has been cancelled, and would be mistaken for the
    /// one of the next call to the same method otherwise.
    pub fn next_call_id(&self) -> u32 {
        loop {
            let id = self.call_ids.fetch_add(1, Ordering::Relaxed);
            if ![LEGACY_CALL_ID, OPEN_CALL_ID].contains(&id) {
                return id;
            }
        }
    }

    pub fn call_unary<M1, M2>(&mut self, request: Request<M1>) -> Result<UnaryResponse<M2>, Error>
    where
        M1: Message,
        M2: Message + Default,
    {
        let handle = self.call(RpcType::Unary, request)?;

        let response = UnaryResponse {
            maker: std::marker::PhantomData,
            handle,
        };

        Ok(response)
    }

    pub fn call_server_stream<M1, M2>(&mut self, request: Request<M1>) -> Result<StreamResponse<M2>, Error>
    where
        M1: Message,
        M2: Message + Default,
    {
        let handle = self.call(RpcType::ServerStream, request)?;

        let stream = StreamResponse {
            marker: std::marker::PhantomData,
            handle,
        };

        Ok(stream)
    }

    fn call<M>(&mut self, ty: RpcType, request: Request<M>) -> Result<CallHandle, Error>
    where
        M: Message,
    {
        let (sender, receiver) = mpsc::unbounded();

        let uid = CallUid {
            channel: request.channel_id,
            service: request.service_id,
            method: request.method_id,
            call: request.call_id,
        };

        let payload = request.message.encode_to_vec();
        let queue_tx = self.queue_tx.clone();

        let request = CallRequest::New { call: Call { ty, uid, sender }, payload, tx: true };
        let handle = CallHandle { uid, queue_tx, receiver, cancel_on_drop: true };

        self.queue_tx.unbounded_send(request)
            .map_err(|_| Error::connection_lost("the channel has been closed, no new calls are allowed"))?;

        Ok(handle)
    }

    pub fn open_unary<M>(&mut self, request: Request<()>) -> Result<UnaryResponse<M>, Error>
    where
        M: Message + Default,
    {
        let handle = self.open(RpcType::Unary, request)?;

        let response = UnaryResponse {
            maker: std::marker::PhantomData,
            handle,
        };

        Ok(response)
    }

    pub fn open_server_stream<M>(&mut self, request: Request<()>) -> Result<StreamResponse<M>, Error>
    where
        M: Message + Default,
    {
        let handle = self.open(RpcType::ServerStream, request)?;

        let stream = StreamResponse {
            marker: std::marker::PhantomData,
            handle,
        };

        Ok(stream)
    }

    fn open<M>(&mut self, ty: RpcType, request: Request<M>) -> Result<CallHandle, Error>
    where
        M: Message,
    {
        let (sender, receiver) = mpsc::unbounded();

        let uid = CallUid {
            channel: request.channel_id,
            service: request.service_id,
            method: request.method_id,
            call: request.call_id,
        };

        let payload = Vec::new();
        let queue_tx = self.queue_tx.clone();

        let request = CallRequest::New { call: Call { ty, uid, sender }, payload, tx: false };
        let handle = CallHandle { uid, queue_tx, receiver, cancel_on_drop: false };

        self.queue_tx.unbounded_send(request)
            .map_err(|_| Error::connection_lost("the channel has been closed, no new calls are allowed"))?;

        Ok(handle)
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CallUid {
    channel: u32,
    service: u32,
    method: u32,
    call: u32,
}

impl CallUid {
    fn from_packet(packet: &RpcPacket) -> Self {
        Self {
            channel: packet.channel_id,
            service: packet.service_id,
            method: packet.method_id,
            call: packet.call_id
        }
    }
}


#[derive(Debug)]
enum CallRequest {
    New {
        call: Call,
        payload: Vec<u8>,
        tx: bool,
    },
    Error {
        uid: CallUid,
        code: Status,
        tx: bool,
    },
}


#[derive(Debug)]
enum CallUpdate {
    Complete {
        data: Vec<u8>,
        status: Status,
    },
    StreamItem {
        data: Vec<u8>,
    },
    Error {
        error: Error,
    }
}


#[derive(Debug)]
struct Call {
    ty: RpcType,
    uid: CallUid,
    sender: mpsc::UnboundedSender<CallUpdate>,
}

impl Call {
    pub async fn complete(&mut self, payload: Vec<u8>, status: Status) {
        let update = CallUpdate::Complete { data: payload, status };
        self.push_update(update).await;
        self.sender.close_channel();
    }

    pub async fn complete_with_error(&mut self, error: Error) {
        let update = CallUpdate::Error { error };
        self.push_update(update).await;
        self.sender.close_channel();
    }

    pub async fn push_item(&mut self, payload: Vec<u8>) {
        let update = CallUpdate::StreamItem { data: payload };
        self.push_update(update).await;
    }

    async fn push_update(&mut self, update: CallUpdate) {
        if let Err(e) = self.sender.unbounded_send(update) {
            let update = e.into_inner();

            match update {
                CallUpdate::Complete { .. } => {
                    tracing::warn!(
                        "cannot send call update, caller is gone: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}, update=complete",
                        self.uid.channel, self.uid.service, self.uid.method, self.uid.call,
                    )
                },
                CallUpdate::StreamItem { .. } => {
                    tracing::warn!(
                        "cannot send call update, caller is gone: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}, update=stream",
                        self.uid.channel, self.uid.service, self.uid.method, self.uid.call,
                    )
                },
                CallUpdate::Error { error } => {
                    let code: u32 = error.code().into();

                    tracing::trace!(
                        "cannot send call update, caller is gone: channel_id=0x{:02x}, service_id=0x{:08x}, method_id=0x{:08x}, call_id=0x{:02x}, update=error, error={}",
                        self.uid.channel, self.uid.service, self.uid.method, self.uid.call, code,
                    )
                },
            }
        }
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        // Notify the caller if the call has not been completed yet, also if
        // it has not been started. This only happens when the client is gone.
        // Ignore errors.
        if !self.sender.is_closed() {
            let error = Error::connection_lost("the connection has been closed");
            let update = CallUpdate::Error { error };
            let _ = self.sender.unbounded_send(update);
            self.sender.close_channel();
        }
    }
}


struct CallHandle {
    uid: CallUid,
    queue_tx: mpsc::UnboundedSender<CallRequest>,
    receiver: mpsc::UnboundedReceiver<CallUpdate>,
    cancel_on_drop: bool,
}

impl CallHandle {
    fn is_complete(&self) -> bool {
        self.queue_tx.is_closed()
    }

    fn error(&mut self, code: Status, tx: bool) -> bool {
        let request = CallRequest::Error { uid: self.uid, code, tx };
        let ok = self.queue_tx.unbounded_send(request).is_ok();

        // Sending an error will complete the RPC. Disconnect our queue end to
        // prevent more errors/cancel-requests to be sent.
        self.queue_tx.disconnect();

        ok
    }

    fn abandon(&mut self) -> bool {
        self.error(Status::Cancelled, false)
    }

    fn cancel_on_drop(&mut self, cancel: bool) {
        self.cancel_on_drop = cancel
    }

    fn cancel(&mut self) -> bool {
        self.error(Status::Cancelled, true)
    }

    async fn cancel_and_wait(&mut self) -> Result<(), Error> {
        if !self.cancel() {
            return Ok(())
        }

        loop {
            match self.receiver.next().await {
                Some(CallUpdate::StreamItem { .. }) => {
                    continue
                },
                Some(CallUpdate::Complete { .. }) => {
                    return Ok(())
                },
                Some(CallUpdate::Error { error }) if error.code() == Status::Cancelled => {
                    return Ok(())
                },
                Some(CallUpdate::Error { error }) => {
                    return Err(error)
                },
                None => {
                    return Ok(())
                },
            }
        }
    }
}

impl Drop for CallHandle {
    fn drop(&mut self) {
        if self.cancel_on_drop {
            self.cancel();
        } else {
            self.abandon();
        }
    }
}


pub struct Request<M> {
    pub channel_id: u32,
    pub service_id: u32,
    pub method_id: u32,
    pub call_id: u32,
    pub message: M,
}


pub struct UnaryResponse<M> {
    maker: std::marker::PhantomData<M>,
    handle: CallHandle,
}

impl<M> UnaryResponse<M>
where
    M: Message + Default,
{
    pub async fn result(&mut self) -> Result<M, Error> {
        let update = match self.handle.receiver.next().await {
            Some(update) => update,
            None => return Err(Error::resource_exhausted("cannot fetch result() multiple times")),
        };

        let data = match update {
            CallUpdate::Complete { data, status: Status::Ok } => data,
            CallUpdate::Complete { status, .. } => return Err(Error::from(status)),
            CallUpdate::Error { error } => return Err(error),
            CallUpdate::StreamItem { .. } => unreachable!("received stream update on unary rpc"),
        };

        self.handle.queue_tx.disconnect();

        let message = M::decode(&data[..])?;
        Ok(message)
    }

    pub fn abandon(&mut self) -> bool {
        self.handle.abandon()
    }

    pub fn cancel_on_drop(&mut self, cacnel: bool) {
        self.handle.cancel_on_drop(cacnel)
    }

    pub fn cancel(&mut self) -> bool {
        self.handle.cancel()
    }

    pub async fn cancel_and_wait(&mut self) -> Result<(), Error> {
        self.handle.cancel_and_wait().await
    }

    pub fn is_complete(&self) -> bool {
        self.handle.is_complete()
    }
}


pub struct StreamResponse<M> {
    marker: std::marker::PhantomData<M>,
    handle: CallHandle,
}

impl<M> StreamResponse<M>
where
    M: Message + Default,
{
    pub fn stream(&mut self) -> ServerStream<'_, M> {
        ServerStream {
            marker: std::marker::PhantomData,
            handle: &mut self.handle,
        }
    }

    pub fn abandon(&mut self) -> bool {
        self.handle.abandon()
    }

    pub fn cancel_on_drop(&mut self, cacnel: bool) {
        self.handle.cancel_on_drop(cacnel)
    }

    pub fn cancel(&mut self) -> bool {
        self.handle.cancel()
    }

    pub async fn cancel_and_wait(&mut self) -> Result<(), Error> {
        self.handle.cancel_and_wait().await
    }

    pub fn is_complete(&self) -> bool {
        self.handle.is_complete()
    }
}


pub struct ServerStream<'a, M> {
    marker: std::marker::PhantomData<&'a mut M>,
    handle: &'a mut CallHandle,
}

impl<M> Stream for ServerStream<'_, M>
where
    M: Message + Default,
{
    type Item = Result<M, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<Option<Self::Item>> {
        let update = match Pin::new(&mut self.handle.receiver).poll_next(cx) {
            Poll::Ready(Some(update)) => update,
            Poll::Ready(None) => return Poll::Ready(None),
            Poll::Pending => return Poll::Pending,
        };

        let data = match update {
            CallUpdate::StreamItem { data } => {
                data
            },
            CallUpdate::Complete { status, .. } => {
                // This indicates the end of the stream. The payload
                // should be empty.
                self.handle.receiver.close();
                self.handle.queue_tx.disconnect();
                return Poll::Ready(match status {
                    Status::Ok => None,
                    status => Some(Err(status.into())),
                });
            },
            CallUpdate::Error { error } => {
                self.handle.receiver.close();
                self.handle.queue_tx.disconnect();
                return Poll::Ready(Some(Err(error)));
            },
        };

        let result = match M::decode(&data[..]) {
            Ok(message) => {
                Ok(message)
            },
            Err(e) => {
                self.handle.error(Status::InvalidArgument, true);
                Err(e.into())
            },
        };

        Poll::Ready(Some(result))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.handle.receiver.size_hint()
    }
}

impl<M> FusedStream for ServerStream<'_, M>
where
    M: Message + Default,
{
    fn is_terminated(&self) -> bool {
        self.handle.receiver.is_terminated()
    }
}


#[derive(Debug, Clone)]
pub struct UnaryRpc<M1, M2> {
    marker1: std::marker::PhantomData<fn() -> M1>,
    marker2: std::marker::PhantomData<fn() -> M2>,
    path: Path,
}

impl<M1, M2> UnaryRpc<M1, M2>
where
    M1: Message,
    M2: Message + Default,
{
    pub fn new(path: impl Into<Path>) -> Self {
        Self {
            marker1: std::marker::PhantomData,
            marker2: std::marker::PhantomData,
            path: path.into(),
        }
    }

    pub fn call(&self, handle: &mut ClientHandle, channel_id: u32, message: M1)
        -> Result<UnaryResponse<M2>, Error>
    {
        let req = Request {
            channel_id,
            service_id: self.path.service().hash(),
            method_id: self.path.method().hash(),
            call_id: handle.next_call_id(),
            message,
        };

        handle.call_unary(req)
    }

    pub fn open(&self, handle: &mut ClientHandle, channel_id: u32, call_id: u32)
        -> Result<UnaryResponse<M2>, Error>
    {
        let req = Request {
            channel_id,
            service_id: self.path.service().hash(),
            method_id: self.path.method().hash(),
            call_id,
            message: (),
        };

        handle.open_unary(req)
    }
}


#[derive(Debug, Clone)]
pub struct ServerStreamRpc<M1, M2> {
    marker1: std::marker::PhantomData<fn() -> M1>,
    marker2: std::marker::PhantomData<fn() -> M2>,
    path: Path,
}

impl<M1, M2> ServerStreamRpc<M1, M2>
where
    M1: Message,
    M2: Message + Default,
{
    pub fn new(path: impl Into<Path>) -> Self {
        Self {
            marker1: std::marker::PhantomData,
            marker2: std::marker::PhantomData,
            path: path.into(),
        }
    }

    pub fn call(&self, handle: &mut ClientHandle, channel_id: u32, message: M1)
        -> Result<StreamResponse<M2>, Error>
    {
        let req = Request {
            channel_id,
            service_id: self.path.service().hash(),
            method_id: self.path.method().hash(),
            call_id: handle.next_call_id(),
            message,
        };

        handle.call_server_stream(req)
    }

    pub fn open(&self, handle: &mut ClientHandle, channel_id: u32, call_id: u32)
        -> Result<StreamResponse<M2>, Error>
    {
        let req = Request {
            channel_id,
            service_id: self.path.service().hash(),
            method_id: self.path.method().hash(),
            call_id,
            message: (),
        };

        handle.open_server_stream(req)
    }
}


#[cfg(test)]
mod test {
    use super::*;

    use crate::protocol::codec::Codec;

    const CHANNEL: u32 = 19;

    fn read(mut handle: ClientHandle) -> UnaryResponse<()> {
        let rpc = UnaryRpc::<(), ()>::new("maestro_pw.Maestro/ReadSetting");
        rpc.call(&mut handle, CHANNEL, ()).unwrap()
    }

    #[test]
    fn test_call_ids() {
        let (queue_tx, _queue_rx) = mpsc::unbounded();
        let handle = ClientHandle { queue_tx, call_ids: Arc::new(AtomicU32::new(u32::MAX - 1)) };

        // Does not use the special ones when wrapping around.
        assert_eq!([handle.next_call_id(), handle.next_call_id(), handle.clone().next_call_id()], [u32::MAX - 1, 1, 2]);
    }

    /// Late responses of cancelled calls are not used for later ones.
    #[tokio::test]
    async fn test_cancelled() {
        let (local, remote) = tokio::io::duplex(4096);
        let mut client = Client::new(Codec::new().wrap(local));
        let mut device = Codec::new().wrap(remote);

        let first = read(client.handle());
        let mut second = read(client.handle());

        let respond = async {
            let request = |packet: Option<Result<RpcPacket, _>>| packet.unwrap().unwrap();
            let requests = [request(device.next().await), request(device.next().await)];
            assert_ne!(requests[0].call_id, requests[1].call_id);

            drop(first);
            assert_eq!(request(device.next().await).r#type, i32::from(PacketType::ClientError));

            for (packet, status) in requests.into_iter().zip([Status::Internal, Status::Ok]) {
                let response = RpcPacket { r#type: PacketType::Response.into(), status: status as _, ..packet };
                device.send(response).await.unwrap();
            }

            std::future::pending::<()>().await;
        };

        tokio::select! {
            res = second.result() => res.unwrap(),
            res = client.run() => panic!("client terminated: {res:?}"),
            () = respond => unreachable!(),
        }
    }

    /// Calls fail once the client is gone, whether it has started them or not.
    #[tokio::test]
    async fn test_connection_lost() {
        let (local, remote) = tokio::io::duplex(4096);
        let mut client = Client::new(Codec::new().wrap(local));
        let mut started = read(client.handle());

        drop(remote);
        assert!(client.run().await.unwrap_err().is_connection_lost());

        let handle = client.handle();
        let mut queued = read(client.handle());
        drop(client);

        for call in [&mut started, &mut queued] {
            let err = call.result().await.unwrap_err();
            assert_eq!(err.code(), Status::Aborted);
            assert!(err.is_connection_lost());
        }

        let rpc = UnaryRpc::<(), ()>::new("maestro_pw.Maestro/ReadSetting");
        assert!(rpc.call(&mut { handle }, CHANNEL, ()).err().unwrap().is_connection_lost());
    }

    /// Same when terminating the client.
    #[tokio::test]
    async fn test_terminate() {
        let (local, _remote) = tokio::io::duplex(4096);
        let mut client = Client::new(Codec::new().wrap(local));
        let mut queued = read(client.handle());

        client.terminate().await.unwrap();
        assert!(queued.result().await.unwrap_err().is_connection_lost());
    }

    /// The peer may use any status, which does not tell anything about the
    /// connection.
    #[tokio::test]
    async fn test_status_of_peer() {
        let (local, remote) = tokio::io::duplex(4096);
        let mut client = Client::new(Codec::new().wrap(local));
        let mut device = Codec::new().wrap(remote);

        let respond = async {
            for status in [Status::Aborted, Status::Unavailable] {
                let packet = device.next().await.unwrap().unwrap();
                let response = RpcPacket { r#type: PacketType::ServerError.into(), status: status as _, ..packet };
                device.send(response).await.unwrap();
            }

            std::future::pending::<()>().await;
        };

        let handle = client.handle();
        let calls = async {
            for status in [Status::Aborted, Status::Unavailable] {
                let err = read(handle.clone()).result().await.unwrap_err();
                assert_eq!(err.code(), status);
                assert!(!err.is_connection_lost());
            }
        };

        tokio::select! {
            () = calls => {},
            res = client.run() => panic!("client terminated: {res:?}"),
            () = respond => unreachable!(),
        }
    }

    /// Peers that do not support call IDs respond in order.
    #[tokio::test]
    async fn test_legacy_call_id() {
        let (local, remote) = tokio::io::duplex(4096);
        let mut client = Client::new(Codec::new().wrap(local));
        let mut device = Codec::new().wrap(remote);

        let (mut first, mut second) = (read(client.handle()), read(client.handle()));

        let respond = async {
            for status in [Status::Ok, Status::Internal] {
                let packet = device.next().await.unwrap().unwrap();
                let response = RpcPacket {
                    r#type: PacketType::Response.into(),
                    call_id: LEGACY_CALL_ID,
                    status: status as _,
                    ..packet
                };
                device.send(response).await.unwrap();
            }

            std::future::pending::<()>().await;
        };

        tokio::select! {
            (first, second) = async { (first.result().await, second.result().await) } => {
                first.unwrap();
                assert_eq!(second.unwrap_err().code(), Status::Internal);
            },
            res = client.run() => panic!("client terminated: {res:?}"),
            () = respond => unreachable!(),
        }
    }

    /// Tells if the server ended a stream because of an error.
    #[tokio::test]
    async fn test_stream_status() {
        for status in [Status::Ok, Status::Unavailable] {
            let (local, remote) = tokio::io::duplex(4096);
            let mut client = Client::new(Codec::new().wrap(local));
            let mut device = Codec::new().wrap(remote);

            let rpc = ServerStreamRpc::<(), ()>::new("maestro_pw.Maestro/SubscribeToSettingsChanges");
            let mut call = rpc.call(&mut client.handle(), CHANNEL, ()).unwrap();

            let respond = async {
                let request = device.next().await.unwrap().unwrap();
                for r#type in [PacketType::ServerStream, PacketType::Response] {
                    let packet = RpcPacket { r#type: r#type.into(), status: status as _, ..request.clone() };
                    device.send(packet).await.unwrap();
                }
                std::future::pending::<()>().await;
            };

            tokio::select! {
                items = async { call.stream().collect::<Vec<_>>().await } => {
                    let errors: Vec<_> = items.iter().map(|item| item.as_ref().err().map(Error::code)).collect();
                    let expected = [None, Some(status)];
                    assert_eq!(errors, expected[..if status == Status::Ok { 1 } else { 2 }]);
                },
                res = client.run() => panic!("client terminated: {res:?}"),
                () = respond => unreachable!(),
            }
        }
    }
}
