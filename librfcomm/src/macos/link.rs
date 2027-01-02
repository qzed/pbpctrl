//! RFCOMM connections.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::ErrorKind;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use objc2::rc::Retained;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{NSObject, NSObjectProtocol};
use objc2_io_bluetooth::{IOBluetoothRFCOMMChannel, IOBluetoothRFCOMMChannelDelegate};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot;

use crate::pipe::Pipe;
use crate::{Address, Error, Result};

use super::{IOReturn, check, dispatch, dispatch_after, find_device, on_main};


/// Time limit for opening a channel, once connected to the device. This usually
/// takes less than 1 s. The system does not have any limit and never responds in
/// some cases, e.g., if the device refuses to open the channel or if the channel is
/// used by another program.
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);

/// Time limit for closing a channel. This usually takes less than 50 ms.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);


thread_local! {
    /// All links, by their key. Only used on the main thread.
    ///
    /// Note: Do not call any functions of the system while borrowing this, as they
    /// may call the delegate.
    static LINKS: RefCell<HashMap<u64, Link>> = RefCell::new(HashMap::new());
}

/// The system's side of a connection.
///
/// We have to work around some issues of macOS (as of version 27.3):
///
/// - Closing a channel closes the one that has been opened first on that device,
///   regardless of which one we want to close. The system also does not tell us
///   about this. Therefore, we only allow a single link per device.
///
/// - Opening a channel never completes if another one is still being closed. The
///   same can happen after closing a channel that has not been opened completely.
///   Therefore, we always wait for either to complete before we continue.
struct Link {
    address: Address,
    channel: Retained<IOBluetoothRFCOMMChannel>,
    delegate: Retained<LinkDelegate>,

    /// Set while the channel is being opened. Receives the MTU.
    opened: Option<oneshot::Sender<Result<u16>>>,

    /// Whether there still is a [`Handle`] for this link.
    used: bool,

    /// Whether the channel is being closed.
    closing: bool,

    /// Data of the current write. Has to be valid until that is complete.
    data: Box<[u8]>,

    /// Notified on drop, i.e., once the channel has been closed. Has to be last.
    closed: Vec<oneshot::Sender<()>>,
}

impl Drop for Link {
    fn drop(&mut self) {
        // SAFETY: We are on the main thread. The delegate is not retained by the
        // channel, so it has to be removed before we release it.
        unsafe { self.channel.setDelegate(None) };
    }
}

/// Functions for managing links. These have to be called on the main thread, but
/// not by the delegate directly.
impl Link {
    /// Access a link. Returns `None` if it has already been removed.
    fn with<T>(key: u64, f: impl FnOnce(&mut Link) -> T) -> Option<T> {
        LINKS.with_borrow_mut(|links| links.get_mut(&key).map(f))
    }

    /// Find a channel that is not used any more, but has not been closed yet. Returns
    /// a receiver that is notified once it has been.
    fn next_unused() -> Option<oneshot::Receiver<()>> {
        LINKS.with_borrow_mut(|links| {
            let link = links.values_mut().find(|link| link.closing || !link.used)?;

            let (tx, rx) = oneshot::channel();
            link.closed.push(tx);
            Some(rx)
        })
    }

    /// Opening the channel has been completed or has failed.
    fn opened(key: u64, result: Result<u16>) {
        let link = Self::with(key, |link| Some((link.opened.take()?, link.used)));

        // Ignore this if we have already given up.
        let Some((opened, used)) = link.flatten() else { return };

        if result.is_err() || !used {
            Self::close(key);
        }

        let _ = opened.send(result);
    }

    /// The link is not used any more.
    fn release(key: u64) {
        let is_open = Self::with(key, |link| {
            link.used = false;
            link.opened.is_none()
        });

        // Otherwise, this is done once the channel has been opened.
        if is_open == Some(true) {
            Self::close(key);
        }
    }

    /// Start closing the channel.
    fn close(key: u64) {
        let channel = Self::with(key, |link| {
            let closing = std::mem::replace(&mut link.closing, true);
            (!closing).then(|| link.channel.clone())
        });

        let Some(channel) = channel.flatten() else { return };

        // SAFETY: We are on the main thread.
        unsafe { channel.closeChannel() };

        // The delegate may not get called if the channel has never been open.
        dispatch_after(CLOSE_TIMEOUT, move || Self::remove(key));
    }

    /// The channel has been closed.
    fn remove(key: u64) {
        let link = LINKS.with_borrow_mut(|links| links.remove(&key));
        drop(link);
    }
}

/// Wait until all channels that are not used any more have been closed.
pub async fn wait_unused() -> Result<()> {
    // Channels are released via the main thread, in order. So this already knows about
    // all that have been released before.
    while let Some(closed) = on_main(Link::next_unused).await? {
        let _ = closed.await;
    }

    Ok(())
}


/// Open a channel, connecting to the device first if necessary.
pub async fn open(address: Address, id: u8) -> Result<Stream> {
    // Note: If we get dropped at any point, the handle takes care of closing the
    // channel again.
    let (handle, opened) = loop {
        match on_main(move || Handle::open(address, id)).await?? {
            Attempt::Started(handle, opened) => break (handle, opened),
            Attempt::Wait(closed) => {
                tracing::debug!(%address, "waiting for previous connection to close");
                let _ = closed.await;
            }
        }
    };

    let mtu = opened.await
        .map_err(|_| Error::Other("the device closed the connection".into()))??;

    Ok(Stream { handle, mtu: usize::from(mtu).max(1) })
}

enum Attempt {
    /// The channel is being opened. Provides its MTU when complete.
    Started(Handle, oneshot::Receiver<Result<u16>>),

    /// The previous channel is being closed. Try again after that.
    Wait(oneshot::Receiver<()>),
}


/// Refers to a [`Link`] and closes that on drop. In contrast to the link itself,
/// this can be used on any thread.
#[derive(Debug)]
struct Handle {
    key: u64,
    pipe: Arc<Pipe>,
}

impl Handle {
    /// Start opening a channel. Has to be called on the main thread.
    fn open(address: Address, id: u8) -> Result<Attempt> {
        static NEXT_KEY: AtomicU64 = AtomicU64::new(0);

        let previous = LINKS.with_borrow_mut(|links| {
            let link = links.values_mut().find(|link| link.address == address)?;

            if link.used && !link.closing {
                return Some(Err(Error::Busy));
            }

            let (tx, rx) = oneshot::channel();
            link.closed.push(tx);
            Some(Ok(Attempt::Wait(rx)))
        });

        if let Some(result) = previous {
            return result;
        }

        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let pipe = Arc::new(Pipe::default());

        let device = find_device(address)?;
        let delegate = LinkDelegate::new(key, pipe.clone());

        // SAFETY: We are on the main thread. The delegate implements the correct
        // protocol and is removed from the channel before it is released.
        //
        // Note: According to its documentation, this returns an owned reference, which
        // we would have to release. This is not the case (as of macOS 27.3): the system
        // releases the channel some time after it has been closed.
        let mut channel = None;
        let status = unsafe {
            device.openRFCOMMChannelAsync_withChannelID_delegate(Some(&mut channel), id, Some(&delegate))
        };

        check(status, "failed to open channel")?;

        let (tx, rx) = oneshot::channel();
        let link = Link {
            address,
            channel: channel.ok_or_else(|| Error::Other("failed to open channel".into()))?,
            delegate,
            opened: Some(tx),
            used: true,
            closing: false,
            data: Box::default(),
            closed: Vec::new(),
        };

        LINKS.with_borrow_mut(|links| links.insert(key, link));
        dispatch_after(OPEN_TIMEOUT, move || Link::opened(key, Err(Error::Timeout)));

        Ok(Attempt::Started(Self { key, pipe }, rx))
    }

    /// Start writing data. The result is reported via the pipe.
    fn write(&self, data: Box<[u8]>) {
        let key = self.key;

        dispatch(move || {
            let link = Link::with(key, |link| {
                link.data = data;

                let ptr = link.data.as_mut_ptr().cast::<c_void>();
                (link.channel.clone(), link.delegate.clone(), ptr, link.data.len())
            });

            // The link has already been closed.
            let Some((channel, delegate, ptr, len)) = link else { return };

            // SAFETY: We are on the main thread. The data is valid until it is
            // replaced by the next write, which is not started before this one is
            // complete, or until the channel has been closed.
            let status = unsafe { channel.writeAsync_length_refcon(ptr, len as u16, std::ptr::null_mut()) };

            if status != 0 {
                delegate.write_complete(status);
            }
        });
    }

    fn close(&self) {
        let key = self.key;

        self.pipe.close();
        dispatch(move || Link::release(key));
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.close();
    }
}


struct DelegateState {
    key: u64,
    pipe: Arc<Pipe>,
}

define_class!(
    // SAFETY: NSObject does not have any requirements for subclasses.
    #[unsafe(super(NSObject))]
    #[ivars = DelegateState]
    struct LinkDelegate;

    // SAFETY: NSObjectProtocol does not have any requirements.
    unsafe impl NSObjectProtocol for LinkDelegate {}

    // SAFETY: The signatures match the ones of the protocol.
    unsafe impl IOBluetoothRFCOMMChannelDelegate for LinkDelegate {
        #[unsafe(method(rfcommChannelOpenComplete:status:))]
        fn channel_open_complete(&self, channel: Option<&IOBluetoothRFCOMMChannel>, status: IOReturn) {
            // SAFETY: We are on the main thread.
            let mtu = channel.map_or(0, |channel| unsafe { channel.getMTU() });
            let result = check(status, "failed to open channel").map(|()| mtu);

            let key = self.ivars().key;
            dispatch(move || Link::opened(key, result));
        }

        #[unsafe(method(rfcommChannelData:data:length:))]
        fn channel_data(&self, _channel: Option<&IOBluetoothRFCOMMChannel>, data: *mut c_void, len: usize) {
            if data.is_null() || len == 0 {
                return;
            }

            // SAFETY: The system guarantees that this is valid during the call.
            let data = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) };
            self.ivars().pipe.received(data);
        }

        #[unsafe(method(rfcommChannelWriteComplete:refcon:status:))]
        fn channel_write_complete(
            &self,
            _channel: Option<&IOBluetoothRFCOMMChannel>,
            _refcon: *mut c_void,
            status: IOReturn,
        ) {
            self.write_complete(status);
        }

        #[unsafe(method(rfcommChannelClosed:))]
        fn channel_closed(&self, _channel: Option<&IOBluetoothRFCOMMChannel>) {
            tracing::debug!("connection closed");

            // Do this first, to ensure that the link is gone if someone tries to
            // reconnect as soon as they notice that the connection has been closed.
            let key = self.ivars().key;
            dispatch(move || Link::remove(key));

            self.ivars().pipe.close();
        }
    }
);

impl LinkDelegate {
    fn new(key: u64, pipe: Arc<Pipe>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateState { key, pipe });

        // SAFETY: This is the initializer of NSObject.
        unsafe { msg_send![super(this), init] }
    }

    fn write_complete(&self, status: IOReturn) {
        let result = check(status, "failed to send data")
            .map_err(|err| std::io::Error::new(ErrorKind::BrokenPipe, err));

        self.ivars().pipe.written(result);
    }
}


#[derive(Debug)]
pub struct Stream {
    handle: Handle,

    /// Maximum number of bytes per write.
    mtu: usize,
}

impl AsyncRead for Stream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        self.handle.pipe.poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }

        ready!(self.handle.pipe.poll_start_write(cx))?;

        // Errors are reported by the next write or flush.
        let len = buf.len().min(self.mtu);
        self.handle.write(buf[..len].into());

        Poll::Ready(Ok(len))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.handle.pipe.poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let result = ready!(self.handle.pipe.poll_flush(cx));
        self.handle.close();

        Poll::Ready(result)
    }
}
