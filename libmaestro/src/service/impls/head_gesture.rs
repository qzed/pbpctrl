use crate::protocol::types::{
    EndHeadGestureDetectionMsg, HeadGestureResult, StartHeadGestureDetectionMsg,
    SubscribeToHeadGestureResultsMsg,
};
use crate::pwrpc::client::{ClientHandle, ServerStreamRpc, StreamResponse, UnaryRpc};
use crate::pwrpc::Error;


/// Service for detecting head gestures, i.e., nodding and shaking.
///
/// Note: This is independent of any calls or notifications and meant for
/// testing. Gestures are only reported after detection has been started. While
/// a gesture continues, it is reported repeatedly with an increasing count of
/// movements. A full nod or shake consists of two movements.
#[derive(Debug, Clone)]
pub struct HeadGestureService {
    client: ClientHandle,
    channel_id: u32,

    rpc_start_detection: UnaryRpc<StartHeadGestureDetectionMsg, ()>,
    rpc_end_detection: UnaryRpc<EndHeadGestureDetectionMsg, ()>,
    rpc_sub_results: ServerStreamRpc<SubscribeToHeadGestureResultsMsg, HeadGestureResult>,
}

impl HeadGestureService {
    pub fn new(client: ClientHandle, channel_id: u32) -> Self {
        Self {
            client,
            channel_id,

            rpc_start_detection: UnaryRpc::new("maestro_pw.HeadGesture/StartDetection"),
            rpc_end_detection: UnaryRpc::new("maestro_pw.HeadGesture/EndDetection"),
            rpc_sub_results: ServerStreamRpc::new("maestro_pw.HeadGesture/SubscribeToResults"),
        }
    }

    pub async fn start_detection(&mut self) -> Result<(), Error> {
        self.rpc_start_detection.call(&mut self.client, self.channel_id, 0, StartHeadGestureDetectionMsg {})?
            .result().await
    }

    pub async fn end_detection(&mut self) -> Result<(), Error> {
        self.rpc_end_detection.call(&mut self.client, self.channel_id, 0, EndHeadGestureDetectionMsg {})?
            .result().await
    }

    pub fn subscribe_to_results(&mut self) -> Result<StreamResponse<HeadGestureResult>, Error> {
        self.rpc_sub_results.call(&mut self.client, self.channel_id, 0, SubscribeToHeadGestureResultsMsg {})
    }
}


#[cfg(test)]
mod test {
    use prost::Message;

    use crate::protocol::types::HeadGestureType;

    use super::*;

    #[test]
    fn decode_results() {
        // Messages sent by the Pixel Buds Pro 2.
        let messages = [
            ([0x12, 0x04, 0x08, 0x01, 0x10, 0x01], HeadGestureType::HeadGestureNod, 1),
            ([0x12, 0x04, 0x08, 0x01, 0x10, 0x02], HeadGestureType::HeadGestureNod, 2),
            ([0x12, 0x04, 0x08, 0x02, 0x10, 0x01], HeadGestureType::HeadGestureShake, 1),
            ([0x12, 0x04, 0x08, 0x02, 0x10, 0x02], HeadGestureType::HeadGestureShake, 2),
        ];

        for (data, gesture, count) in messages {
            let event = HeadGestureResult::decode(&data[..]).unwrap().event.unwrap();

            assert_eq!(event.gesture(), gesture);
            assert_eq!(event.count, count);
        }
    }
}
