use crate::protocol::addr;
use crate::protocol::types::{ForceMultipointSwitchMsg, QuietModeStatusEvent};
use crate::pwrpc::client::{ClientHandle, ServerStreamRpc, StreamResponse, UnaryRpc};
use crate::pwrpc::Error;


#[derive(Debug, Clone)]
pub struct MultipointService {
    client: ClientHandle,
    channel_id: u32,

    rpc_sub_quiet_mode_status: ServerStreamRpc<(), QuietModeStatusEvent>,
    rpc_force_multipoint_switch: UnaryRpc<ForceMultipointSwitchMsg, ()>,
}

impl MultipointService {
    pub fn new(client: ClientHandle, channel_id: u32) -> Self {
        Self {
            client,
            channel_id,

            rpc_sub_quiet_mode_status: ServerStreamRpc::new("maestro_pw.Multipoint/SubscribeToQuietModeStatus"),
            rpc_force_multipoint_switch: UnaryRpc::new("maestro_pw.Multipoint/ForceMultipointSwitch"),
        }
    }

    /// Subscribe to changes of the quiet mode.
    ///
    /// This host is in quiet mode if the buds are currently playing audio from
    /// another connected host. The current state is sent on subscribing.
    pub fn subscribe_to_quiet_mode_status(&mut self) -> Result<StreamResponse<QuietModeStatusEvent>, Error> {
        self.rpc_sub_quiet_mode_status.call(&mut self.client, self.channel_id, 0, ())
    }

    /// Set whether the buds should switch to another connected host.
    ///
    /// Disallowing this also switches audio to this host, if it is currently
    /// playing from another one.
    ///
    /// Note: Only the switch itself has been confirmed. Other hosts may still
    /// be able to take over while this is disallowed.
    pub async fn set_switching_allowed(&mut self, allowed: bool) -> Result<(), Error> {
        // The buds assign an address to each connected host. This can change
        // on reconnect.
        let host = addr::address_for_channel(self.channel_id)
            .ok_or_else(|| Error::invalid_argument("unknown channel"))?
            .source();

        let msg = ForceMultipointSwitchMsg {
            host: u8::from(host).into(),
            allow_switching: allowed,
        };

        self.rpc_force_multipoint_switch.call(&mut self.client, self.channel_id, 0, msg)?
            .result().await
    }
}
