use crate::protocol::types::{
    EartipFitTestResult, EndEartipFitTestMsg, StartEartipFitTestMsg,
    SubscribeToEartipFitTestResultsMsg,
};
use crate::pwrpc::client::{ClientHandle, ServerStreamRpc, StreamResponse, UnaryRpc};
use crate::pwrpc::Error;


/// Service for testing the eartip seal.
///
/// Note: Each bud needs to be tested separately via its respective channel. The
/// test requires the OTTS mode setting to be enabled and audio to be playing.
#[derive(Debug, Clone)]
pub struct EartipFitTestService {
    client: ClientHandle,
    channel_id: u32,

    rpc_start_test: UnaryRpc<StartEartipFitTestMsg, ()>,
    rpc_end_test: UnaryRpc<EndEartipFitTestMsg, ()>,
    rpc_sub_results: ServerStreamRpc<SubscribeToEartipFitTestResultsMsg, EartipFitTestResult>,
}

impl EartipFitTestService {
    pub fn new(client: ClientHandle, channel_id: u32) -> Self {
        Self {
            client,
            channel_id,

            rpc_start_test: UnaryRpc::new("maestro_pw.EartipFitTest/StartTest"),
            rpc_end_test: UnaryRpc::new("maestro_pw.EartipFitTest/EndTest"),
            rpc_sub_results: ServerStreamRpc::new("maestro_pw.EartipFitTest/SubscribeToResults"),
        }
    }

    pub async fn start_test(&mut self) -> Result<(), Error> {
        self.rpc_start_test.call(&mut self.client, self.channel_id, 0, StartEartipFitTestMsg {})?
            .result().await
    }

    pub async fn end_test(&mut self) -> Result<(), Error> {
        self.rpc_end_test.call(&mut self.client, self.channel_id, 0, EndEartipFitTestMsg {})?
            .result().await
    }

    pub fn subscribe_to_results(&mut self) -> Result<StreamResponse<EartipFitTestResult>, Error> {
        self.rpc_sub_results.call(&mut self.client, self.channel_id, 0, SubscribeToEartipFitTestResultsMsg {})
    }
}
