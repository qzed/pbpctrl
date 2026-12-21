//! Connects callbacks with an asynchronous stream.

use std::collections::VecDeque;
use std::io::{Error, ErrorKind, Result};
use std::sync::{Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use tokio::io::ReadBuf;


/// State shared between the callbacks of a connection and its stream.
///
/// Received data is buffered without any limit, as we cannot tell the system to
/// stop receiving. Only a single write can be in progress at any time.
#[derive(Debug, Default)]
pub struct Pipe {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    received: VecDeque<u8>,
    closed: bool,
    writing: bool,
    write_error: Option<Error>,
    read_waker: Option<Waker>,
    write_waker: Option<Waker>,
}

/// Functions for the callbacks.
impl Pipe {
    /// Data has been received. Ignored if the connection has been closed.
    pub fn received(&self, data: &[u8]) {
        let mut state = self.lock();

        if state.closed {
            return;
        }

        state.received.extend(data);

        let waker = state.read_waker.take();
        drop(state);

        wake(waker);
    }

    /// The current write has been completed.
    pub fn written(&self, result: Result<()>) {
        let mut state = self.lock();
        state.writing = false;
        state.write_error = result.err();

        let waker = state.write_waker.take();
        drop(state);

        wake(waker);
    }

    /// The connection has been closed.
    pub fn close(&self) {
        let mut state = self.lock();
        state.closed = true;

        let wakers = [state.read_waker.take(), state.write_waker.take()];
        drop(state);

        wakers.into_iter().for_each(wake);
    }
}

/// Functions for the stream.
impl Pipe {
    /// Read received data. Returns end-of-file once the connection has been
    /// closed and all data has been read.
    pub fn poll_read(&self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<Result<()>> {
        let mut state = self.lock();

        if state.received.is_empty() && !state.closed {
            state.read_waker = Some(cx.waker().clone());
            return Poll::Pending;
        }

        let (data, _) = state.received.as_slices();
        let len = data.len().min(buf.remaining());

        buf.put_slice(&data[..len]);
        state.received.drain(..len);

        Poll::Ready(Ok(()))
    }

    /// Wait until the current write is complete and start a new one. If this
    /// succeeds, the caller has to ensure that [`Pipe::written()`] is called.
    pub fn poll_start_write(&self, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let mut state = self.lock();

        let result = state.poll_written(cx);
        if let Poll::Ready(Ok(())) = result {
            if state.closed {
                return Poll::Ready(Err(ErrorKind::BrokenPipe.into()));
            }

            state.writing = true;
        }

        result
    }

    /// Wait until the current write is complete.
    pub fn poll_flush(&self, cx: &mut Context<'_>) -> Poll<Result<()>> {
        self.lock().poll_written(cx)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

impl State {
    fn poll_written(&mut self, cx: &mut Context<'_>) -> Poll<Result<()>> {
        if let Some(err) = self.write_error.take() {
            return Poll::Ready(Err(err));
        }

        if !self.writing {
            return Poll::Ready(Ok(()));
        }

        if self.closed {
            return Poll::Ready(Err(ErrorKind::BrokenPipe.into()));
        }

        self.write_waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Note: Do not call this while holding the lock, as wakers can run any code.
fn wake(waker: Option<Waker>) {
    if let Some(waker) = waker {
        waker.wake();
    }
}


#[cfg(test)]
mod test {
    use super::*;

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

    #[derive(Default)]
    struct Counter(AtomicUsize);

    impl Counter {
        fn count(&self) -> usize {
            self.0.load(Ordering::Relaxed)
        }
    }

    impl Wake for Counter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Read with a small buffer, to get partial reads.
    fn read(pipe: &Pipe, cx: &mut Context<'_>) -> Poll<Vec<u8>> {
        let mut data = [0; 4];
        let mut buf = ReadBuf::new(&mut data);

        pipe.poll_read(cx, &mut buf).map(|res| {
            res.unwrap();
            buf.filled().to_vec()
        })
    }

    fn kind(result: Poll<Result<()>>) -> Poll<std::result::Result<(), ErrorKind>> {
        result.map_err(|err| err.kind())
    }

    #[test]
    fn test_read() {
        let counter = Arc::new(Counter::default());
        let waker = counter.clone().into();
        let mut cx = Context::from_waker(&waker);

        let pipe = Pipe::default();
        assert_eq!(read(&pipe, &mut cx), Poll::Pending);
        assert_eq!(counter.count(), 0);

        pipe.received(&[1, 2, 3]);
        assert_eq!(counter.count(), 1);

        pipe.received(&[4, 5, 6]);
        assert_eq!(counter.count(), 1);

        // Data may be split at any point, but has to be complete and in order.
        let mut data = Vec::new();
        while let Poll::Ready(part) = read(&pipe, &mut cx) {
            assert!(!part.is_empty());
            data.extend(part);
        }
        assert_eq!(data, [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn test_read_closed() {
        let counter = Arc::new(Counter::default());
        let waker = counter.clone().into();
        let mut cx = Context::from_waker(&waker);

        let pipe = Pipe::default();
        assert_eq!(read(&pipe, &mut cx), Poll::Pending);

        pipe.close();
        assert_eq!(counter.count(), 1);
        assert_eq!(read(&pipe, &mut cx), Poll::Ready(vec![]));

        // Remaining data has to be returned before signalling end-of-file.
        let pipe = Pipe::default();
        pipe.received(&[1, 2]);
        pipe.close();
        pipe.received(&[3, 4]);
        assert_eq!(read(&pipe, &mut cx), Poll::Ready(vec![1, 2]));
        assert_eq!(read(&pipe, &mut cx), Poll::Ready(vec![]));
        assert_eq!(read(&pipe, &mut cx), Poll::Ready(vec![]));
    }

    #[test]
    fn test_write() {
        let counter = Arc::new(Counter::default());
        let waker = counter.clone().into();
        let mut cx = Context::from_waker(&waker);

        let pipe = Pipe::default();
        assert_eq!(kind(pipe.poll_flush(&mut cx)), Poll::Ready(Ok(())));
        assert_eq!(kind(pipe.poll_start_write(&mut cx)), Poll::Ready(Ok(())));

        // Only one write at a time.
        assert_eq!(kind(pipe.poll_start_write(&mut cx)), Poll::Pending);
        assert_eq!(kind(pipe.poll_flush(&mut cx)), Poll::Pending);
        assert_eq!(counter.count(), 0);

        pipe.written(Ok(()));
        assert_eq!(counter.count(), 1);
        assert_eq!(kind(pipe.poll_flush(&mut cx)), Poll::Ready(Ok(())));
        assert_eq!(kind(pipe.poll_start_write(&mut cx)), Poll::Ready(Ok(())));

        // Errors are reported once.
        pipe.written(Err(ErrorKind::TimedOut.into()));
        assert_eq!(kind(pipe.poll_flush(&mut cx)), Poll::Ready(Err(ErrorKind::TimedOut)));
        assert_eq!(kind(pipe.poll_flush(&mut cx)), Poll::Ready(Ok(())));
    }

    #[test]
    fn test_write_closed() {
        let counter = Arc::new(Counter::default());
        let waker = counter.clone().into();
        let mut cx = Context::from_waker(&waker);

        // Closed during a write: this has not been completed.
        let pipe = Pipe::default();
        assert_eq!(kind(pipe.poll_start_write(&mut cx)), Poll::Ready(Ok(())));
        assert_eq!(kind(pipe.poll_flush(&mut cx)), Poll::Pending);

        pipe.close();
        assert_eq!(counter.count(), 1);
        assert_eq!(kind(pipe.poll_flush(&mut cx)), Poll::Ready(Err(ErrorKind::BrokenPipe)));

        // Closed while idle: everything has been written, but no new writes.
        let pipe = Pipe::default();
        pipe.close();
        assert_eq!(kind(pipe.poll_flush(&mut cx)), Poll::Ready(Ok(())));
        assert_eq!(kind(pipe.poll_start_write(&mut cx)), Poll::Ready(Err(ErrorKind::BrokenPipe)));
    }
}
