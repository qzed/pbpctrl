use crate::pwrpc::Error;
use crate::pwrpc::client::{Client, Request, UnaryResponse, ClientHandle};
use crate::pwrpc::id::PathRef;
use crate::pwrpc::types::RpcPacket;

use super::addr;
use super::addr::Peer;
use super::types::SoftwareInfo;


pub async fn resolve_channel<S, E>(client: &mut Client<S>) -> Result<u32, Error>
where
    S: futures::Sink<RpcPacket>,
    S: futures::Stream<Item = Result<RpcPacket, E>> + Unpin,
    Error: From<E>,
    Error: From<S::Error>,
{
    tracing::trace!("resolving channel");

    let channels = (
        addr::channel_id(Peer::MaestroA, Peer::Case).unwrap(),
        addr::channel_id(Peer::MaestroA, Peer::LeftBtCore).unwrap(),
        addr::channel_id(Peer::MaestroA, Peer::RightBtCore).unwrap(),
        addr::channel_id(Peer::MaestroB, Peer::Case).unwrap(),
        addr::channel_id(Peer::MaestroB, Peer::LeftBtCore).unwrap(),
        addr::channel_id(Peer::MaestroB, Peer::RightBtCore).unwrap(),
    );

    let tasks = (
        try_open_channel(client.handle(), channels.0),
        try_open_channel(client.handle(), channels.1),
        try_open_channel(client.handle(), channels.2),
        try_open_channel(client.handle(), channels.3),
        try_open_channel(client.handle(), channels.4),
        try_open_channel(client.handle(), channels.5),
    );

    let channel = tokio::select! {
        // Ensure that the open() calls are registered before we start running
        // the client.
        biased;

        res = tasks.0 => { res? },
        res = tasks.1 => { res? },
        res = tasks.2 => { res? },
        res = tasks.3 => { res? },
        res = tasks.4 => { res? },
        res = tasks.5 => { res? },
        res = client.run() => { res?; return Err(Error::aborted("client terminated")) }
    };

    tracing::trace!(channel=channel, "channel resolved");
    Ok(channel)
}

async fn try_open_channel(mut handle: ClientHandle, channel_id: u32) -> Result<u32, Error> {
    let path = PathRef::new("maestro_pw.Maestro/GetSoftwareInfo");
    let service_id = path.service().hash();
    let method_id = path.method().hash();

    let req = |call_id| Request {
        channel_id,
        service_id,
        method_id,
        call_id,
        message: (),
    };

    // The call ID of the initial packet sent by the device varies: We have seen
    // both 0xffffffff (e.g. Pixel Buds Pro 2) and 0 (Pixel Buds Pro with
    // firmware 4.467). Therefore, listen for both.
    let mut rsp_max: UnaryResponse<SoftwareInfo> = handle.open_unary(req(0xffffffff))?;
    let mut rsp_zero: UnaryResponse<SoftwareInfo> = handle.open_unary(req(0))?;

    tokio::select! {
        res = rsp_max.result() => res?,
        res = rsp_zero.result() => res?,
    };

    Ok(channel_id)
}


#[cfg(test)]
mod test {
    use std::time::Duration;

    use futures::{SinkExt, StreamExt};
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
}
