//! Connection carrying both GAIA and RACE frames.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures::{Sink, Stream};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{broadcast, mpsc};
use tokio_util::codec::Framed;

use airoha::race;
use gaia::Packet;

use crate::codec::{Codec, Frame};


/// Connection to the settings channel, splitting GAIA and RACE frames.
///
/// Acts as stream and sink of GAIA packets for a [`gaia::Client`], and
/// forwards RACE frames from and to the [`race::Handle`] returned on
/// creation. RACE frames are only sent and received while the GAIA side is
/// polled, i.e. while the client is running.
#[derive(Debug)]
pub struct Link<T> {
    inner: Framed<T, Codec>,
    outgoing: mpsc::UnboundedReceiver<race::Frame>,
    pending: Option<race::Frame>,
    incoming: broadcast::Sender<race::Frame>,
}

impl<T> Link<T>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    pub fn new(io: T, codec: Codec) -> (Self, race::Handle) {
        let (handle, port) = race::channel();

        let link = Self {
            inner: codec.wrap(io),
            outgoing: port.outgoing,
            pending: None,
            incoming: port.incoming,
        };

        (link, handle)
    }

    /// Send RACE frames queued via the handle.
    fn poll_send_race(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        loop {
            if self.pending.is_none() {
                match self.outgoing.poll_recv(cx) {
                    Poll::Ready(Some(frame)) => self.pending = Some(frame),
                    Poll::Ready(None) | Poll::Pending => break,
                }
            }

            match Pin::new(&mut self.inner).poll_ready(cx) {
                Poll::Ready(Ok(())) => {
                    let frame = self.pending.take().unwrap();
                    Pin::new(&mut self.inner).start_send(Frame::Race(frame))?;
                },
                Poll::Ready(Err(e)) => return Err(e),
                Poll::Pending => return Ok(()),
            }
        }

        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Ready(Err(e)) => Err(e),
            _ => Ok(()),
        }
    }
}

impl<T> Stream for Link<T>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    type Item = io::Result<Packet>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        if let Err(e) = this.poll_send_race(cx) {
            return Poll::Ready(Some(Err(e)));
        }

        loop {
            match ready!(Pin::new(&mut this.inner).poll_next(cx)) {
                Some(Ok(Frame::Gaia(packet))) => return Poll::Ready(Some(Ok(packet))),
                Some(Ok(Frame::Race(frame))) => {
                    tracing::trace!(%frame, "received RACE frame");

                    // No receivers is fine, the frame is just not needed.
                    let _ = this.incoming.send(frame);
                },
                Some(Err(e)) => return Poll::Ready(Some(Err(e))),
                None => return Poll::Ready(None),
            }
        }
    }
}

impl<T> Sink<Packet> for Link<T>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    type Error = io::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.get_mut().inner).poll_ready(cx)
    }

    fn start_send(self: Pin<&mut Self>, packet: Packet) -> Result<(), Self::Error> {
        Pin::new(&mut self.get_mut().inner).start_send(Frame::Gaia(packet))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Pin::new(&mut self.get_mut().inner).poll_close(cx)
    }
}


#[cfg(test)]
mod test {
    use super::*;

    use bytes::Bytes;
    use futures::{SinkExt, StreamExt};
    use gaia::{CommandId, PacketKind, VendorId};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn test_link() {
        let (local, mut remote) = tokio::io::duplex(1024);
        let (mut link, race) = Link::new(local, Codec::new(4));

        // A RACE call is sent once the link is polled, and its response is
        // forwarded while GAIA packets are passed through.
        let call = tokio::spawn(async move { race.call(0x0a00, &[0x01][..]).await });

        let remote_task = tokio::spawn(async move {
            let mut buf = [0u8; 7];
            remote.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, [0x05, 0x5a, 0x03, 0x00, 0x00, 0x0a, 0x01]);

            remote.write_all(&[0x05, 0x5b, 0x03, 0x00, 0x00, 0x0a, 0x42]).await.unwrap();
            remote.write_all(&[0xff, 0x04, 0x00, 0x01, 0x2e, 0x50, 0x23, 0x60, 0x02]).await.unwrap();

            let mut buf = [0u8; 8];
            remote.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, [0xff, 0x04, 0x00, 0x00, 0x2e, 0x50, 0x22, 0x00]);
            remote
        });

        let packet = link.next().await.unwrap().unwrap();
        assert_eq!(packet.command, CommandId::new(0x11, 0x60));
        assert_eq!(&call.await.unwrap().unwrap()[..], &[0x42]);

        let command = Packet::command(VendorId(0x2e50), CommandId::new(0x11, 0x00), Bytes::new());
        assert_eq!(command.kind, PacketKind::Command);
        link.send(command).await.unwrap();

        drop(remote_task.await.unwrap());
    }
}
