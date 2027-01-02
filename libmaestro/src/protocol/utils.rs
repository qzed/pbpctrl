use std::time::Duration;

use futures::StreamExt;
use futures::stream::FuturesUnordered;

use crate::pwrpc::Error;
use crate::pwrpc::client::{Client, Request, UnaryResponse, ClientHandle};
use crate::pwrpc::id::PathRef;
use crate::pwrpc::types::RpcPacket;

use super::addr;
use super::addr::Peer;
use super::types::SoftwareInfo;


/// Peers that may respond to us.
const TARGETS: [Peer; 3] = [Peer::Case, Peer::LeftBtCore, Peer::RightBtCore];

/// Time to wait for the initial packet sent by the device. Usually, this is
/// received almost immediately after connecting.
const ANNOUNCE_TIMEOUT: Duration = Duration::from_secs(2);

/// Time to wait for a response when explicitly asking the device.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Time to wait for the primary bud if the other one responds first.
const PRIMARY_TIMEOUT: Duration = Duration::from_millis(500);


/// Detect the channel used for communicating with the device.
///
/// The device sends its software info when the connection has been opened,
/// which tells us the channel. If we do not receive (or recognize) this, ask for
/// it on all possible channels. Packets for channels not belonging to us are
/// ignored by the device.
///
/// Fails with [`Status::DeadlineExceeded`][crate::pwrpc::Status] if the device
/// does not respond at all. Needs to be run on a Tokio runtime with timers
/// enabled.
pub async fn resolve_channel<S, E>(client: &mut Client<S>) -> Result<u32, Error>
where
    S: futures::Sink<RpcPacket>,
    S: futures::Stream<Item = Result<RpcPacket, E>> + Unpin,
    Error: From<E>,
    Error: From<S::Error>,
{
    tracing::trace!("resolving channel");

    // Note: The calls opened for this need to be dropped before we start new
    // ones below, as those use the same call ID.
    let result = {
        let announced = wait_for_announcement(client.handle());

        tokio::select! {
            // Ensure that the open() calls are registered before we start
            // running the client.
            biased;

            res = tokio::time::timeout(ANNOUNCE_TIMEOUT, announced) => res,
            res = client.run() => { res?; return Err(Error::connection_lost("client terminated")) }
        }
    };

    let channel = match result {
        Ok(channel) => channel?,
        Err(_) => {
            tracing::debug!("device did not announce its channel, asking for it");

            let requested = request_channel(client.handle());

            tokio::select! {
                biased;

                res = requested => res?,
                res = client.run() => { res?; return Err(Error::connection_lost("client terminated")) }
            }
        },
    };

    tracing::trace!(channel=channel, "channel resolved");
    Ok(channel)
}

fn channels() -> impl Iterator<Item = u32> {
    [Peer::MaestroA, Peer::MaestroB].into_iter()
        .flat_map(|local| TARGETS.into_iter().map(move |remote| addr::channel_id(local, remote).unwrap()))
}

fn software_info_request(channel_id: u32, call_id: u32) -> Request<()> {
    let path = PathRef::new("maestro_pw.Maestro/GetSoftwareInfo");

    Request {
        channel_id,
        service_id: path.service().hash(),
        method_id: path.method().hash(),
        call_id,
        message: (),
    }
}

/// Wait for the device to send its software info by itself.
async fn wait_for_announcement(handle: ClientHandle) -> Result<u32, Error> {
    let mut tasks: FuturesUnordered<_> = channels()
        .map(|channel_id| try_open_channel(handle.clone(), channel_id))
        .collect();

    tasks.next().await.expect("no channels to try")
}

async fn try_open_channel(mut handle: ClientHandle, channel_id: u32) -> Result<u32, Error> {
    // The call ID of the initial packet sent by the device varies: We have seen
    // both 0xffffffff (e.g. Pixel Buds Pro 2) and 0 (Pixel Buds Pro with
    // firmware 4.467). Therefore, listen for both.
    let mut rsp_max: UnaryResponse<SoftwareInfo> = handle.open_unary(software_info_request(channel_id, 0xffffffff))?;
    let mut rsp_zero: UnaryResponse<SoftwareInfo> = handle.open_unary(software_info_request(channel_id, 0))?;

    tokio::select! {
        res = rsp_max.result() => res?,
        res = rsp_zero.result() => res?,
    };

    Ok(channel_id)
}

/// Ask the device for its software info on all possible channels.
///
/// Both buds may respond to this. Prefer the primary one, which is also the one
/// that would normally announce itself.
async fn request_channel(handle: ClientHandle) -> Result<u32, Error> {
    let mut tasks: FuturesUnordered<_> = channels()
        .map(|channel_id| {
            let mut handle = handle.clone();

            async move {
                let mut rsp: UnaryResponse<SoftwareInfo> = handle.call_unary(software_info_request(channel_id, 0))?;

                // Most of these will never be answered. Do not bother the
                // device with cancelling them.
                rsp.cancel_on_drop(false);

                Ok::<_, Error>((channel_id, rsp.result().await?))
            }
        })
        .collect();

    let timeout = tokio::time::sleep(REQUEST_TIMEOUT);
    tokio::pin!(timeout);

    let mut secondary = None;
    let mut error = None;

    loop {
        tokio::select! {
            biased;

            res = tasks.next() => match res {
                Some(Ok((channel_id, info))) if !info.is_secondary => return Ok(channel_id),
                Some(Ok((channel_id, _))) => {
                    secondary = Some(channel_id);
                    timeout.as_mut().reset(tokio::time::Instant::now() + PRIMARY_TIMEOUT);
                },
                Some(Err(err)) => error = Some(err),
                None => break,
            },
            _ = &mut timeout => break,
        }
    }

    secondary.ok_or_else(|| error.unwrap_or_else(|| Error::deadline_exceeded("device did not respond")))
}


#[cfg(test)]
mod test {
    use futures::SinkExt;
    use prost::Message;

    use crate::protocol::codec::Codec;
    use crate::pwrpc::Status;
    use crate::pwrpc::types::PacketType;
    use crate::service::MaestroService;

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(2);

    fn software_info_packet(channel_id: u32, call_id: u32, status: Status, marker: i64) -> RpcPacket {
        let path = PathRef::new("maestro_pw.Maestro/GetSoftwareInfo");
        let info = SoftwareInfo { timestamp_ms: marker, ..Default::default() };

        RpcPacket {
            r#type: PacketType::Response.into(),
            channel_id,
            service_id: path.service().hash(),
            method_id: path.method().hash(),
            payload: info.encode_to_vec(),
            status: status.into(),
            call_id,
        }
    }

    /// Resolve the channel against a simulated device announcing itself with
    /// the given call ID, then ensure that a subsequent regular call to the
    /// same RPC method (using call ID 0) gets its own response.
    async fn check_resolve_channel(channel_id: u32, call_id: u32) {
        let (local, remote) = tokio::io::duplex(4096);
        let mut client = Client::new(Codec::new().wrap(local));
        let mut device = Codec::new().wrap(remote);

        device.send(software_info_packet(channel_id, call_id, Status::Ok, 1)).await.unwrap();

        let channel = tokio::time::timeout(TIMEOUT, resolve_channel(&mut client)).await
            .expect("channel detection timed out")
            .unwrap();

        assert_eq!(channel, channel_id);

        let mut service = MaestroService::new(client.handle(), channel);

        let respond = async {
            // The request must be the first thing we ever send to the device.
            let request = device.next().await.unwrap().unwrap();
            assert_eq!(request.r#type, i32::from(PacketType::Request));
            assert_eq!(request.channel_id, channel_id);

            device.send(software_info_packet(channel_id, request.call_id, Status::Ok, 2)).await.unwrap();
            std::future::pending::<()>().await
        };

        let info = tokio::time::timeout(TIMEOUT, async {
            tokio::select! {
                res = service.get_software_info() => res.unwrap(),
                res = client.run() => panic!("client terminated: {res:?}"),
                _ = respond => unreachable!(),
            }
        }).await.expect("software info request timed out");

        assert_eq!(info.timestamp_ms, 2);
    }

    #[tokio::test]
    async fn test_resolve_channel_call_id_max() {
        check_resolve_channel(26, 0xffffffff).await;
    }

    #[tokio::test]
    async fn test_resolve_channel_call_id_zero() {
        check_resolve_channel(19, 0).await;
    }

    #[tokio::test]
    async fn test_resolve_channel_error() {
        for call_id in [0, 0xffffffff] {
            let (local, remote) = tokio::io::duplex(4096);
            let mut client = Client::new(Codec::new().wrap(local));
            let mut device = Codec::new().wrap(remote);

            device.send(software_info_packet(19, call_id, Status::Internal, 0)).await.unwrap();

            let res = tokio::time::timeout(TIMEOUT, resolve_channel(&mut client)).await
                .expect("channel detection timed out");

            assert!(res.is_err());
        }
    }

    /// Simulate a device that does not announce itself in a way that we
    /// understand, but responds to requests on the given channels.
    async fn resolve_by_request(announced: Option<RpcPacket>, responses: &[(u32, bool, u64)]) -> Result<u32, Error> {
        let (local, remote) = tokio::io::duplex(4096);
        let mut client = Client::new(Codec::new().wrap(local));
        let mut device = Codec::new().wrap(remote);

        if let Some(packet) = announced {
            device.send(packet).await.unwrap();
        }

        let respond = async {
            // Expect one request per channel and nothing else.
            for _ in 0..6 {
                let request = device.next().await.unwrap().unwrap();
                assert_eq!(request.r#type, i32::from(PacketType::Request));
                assert_eq!(request.call_id, 0);
            }

            for &(channel_id, is_secondary, delay) in responses {
                tokio::time::sleep(Duration::from_millis(delay)).await;

                let info = SoftwareInfo { is_secondary, ..Default::default() };
                let mut packet = software_info_packet(channel_id, 0, Status::Ok, 0);
                packet.payload = info.encode_to_vec();
                device.send(packet).await.unwrap();
            }

            let packet = device.next().await;
            panic!("unexpected packet: {packet:?}");
        };

        tokio::select! {
            res = resolve_channel(&mut client) => res,
            _ = respond => unreachable!(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn test_resolve_channel_no_announcement() {
        assert_eq!(resolve_by_request(None, &[(21, false, 30)]).await.unwrap(), 21);
    }

    #[tokio::test(start_paused = true)]
    async fn test_resolve_channel_unknown_call_id() {
        let packet = software_info_packet(24, 42, Status::Ok, 0);
        assert_eq!(resolve_by_request(Some(packet), &[(24, false, 30)]).await.unwrap(), 24);
    }

    #[tokio::test(start_paused = true)]
    async fn test_resolve_channel_prefer_primary() {
        // Primary responds first, second, or not at all.
        assert_eq!(resolve_by_request(None, &[(26, false, 30), (24, true, 50)]).await.unwrap(), 26);
        assert_eq!(resolve_by_request(None, &[(24, true, 30), (26, false, 50)]).await.unwrap(), 26);
        assert_eq!(resolve_by_request(None, &[(24, true, 30)]).await.unwrap(), 24);
    }

    #[tokio::test(start_paused = true)]
    async fn test_resolve_channel_no_response() {
        let start = tokio::time::Instant::now();
        let err = resolve_by_request(None, &[]).await.unwrap_err();

        assert_eq!(err.code(), Status::DeadlineExceeded);
        assert!(start.elapsed() <= ANNOUNCE_TIMEOUT + REQUEST_TIMEOUT + Duration::from_millis(100));
    }
}
