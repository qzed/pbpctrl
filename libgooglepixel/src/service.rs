//! High-level access to information and settings.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use maestro::protocol::addr::{self, Peer};
use maestro::protocol::types::{HardwareConfig, HardwareInfo, RuntimeInfo, SoftwareInfo};
use maestro::pwrpc::client::ClientHandle;
use maestro::pwrpc::Status;
use maestro::service::MaestroService;
use tokio::sync::OnceCell;

use crate::types::{Battery, Model};


/// Default time limit for requests the buds are expected to answer right
/// away. The buds sometimes stop responding without closing the connection.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Time limit for requests to the other bud, which does not respond if it is
/// not connected, e.g. while in the closed case.
const OTHER_BUD_TIMEOUT: Duration = Duration::from_secs(2);


/// Error returned by [`Service`] operations.
#[derive(Debug)]
pub enum Error {
    /// Communication with the buds failed, or they rejected the request.
    Rpc(maestro::pwrpc::Error),

    /// The buds did not respond in time.
    NoResponse,

    /// The buds did not send the requested information.
    NoData,

    /// There is no channel for communicating with the given peer.
    NoChannel(Peer),
}

impl Error {
    /// Whether the connection has been lost, after which the buds need to be
    /// connected again.
    pub fn is_connection_lost(&self) -> bool {
        match self {
            Self::Rpc(err) => matches!(err.code(), Status::Aborted | Status::Unavailable),
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc(err) => write!(f, "{err}"),
            Self::NoResponse => write!(f, "the buds did not respond, try reconnecting them"),
            Self::NoData => write!(f, "the buds did not send the requested information"),
            Self::NoChannel(peer) => write!(f, "no channel available for {peer:?}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Rpc(err) => Some(err),
            _ => None,
        }
    }
}

impl From<maestro::pwrpc::Error> for Error {
    fn from(err: maestro::pwrpc::Error) -> Self {
        Self::Rpc(err)
    }
}


/// Access to the buds via a Maestro RPC client, see [`crate::connect`].
#[derive(Debug, Clone)]
pub struct Service {
    handle: ClientHandle,
    channel: u32,
    timeout: Duration,
    state: Arc<State>,
}

#[derive(Debug, Default)]
struct State {
    model: OnceCell<Model>,
}

impl Service {
    pub fn new(handle: ClientHandle, channel: u32) -> Self {
        Self {
            handle,
            channel,
            timeout: DEFAULT_TIMEOUT,
            state: Arc::default(),
        }
    }

    /// Use the given time limit for requests instead of [`DEFAULT_TIMEOUT`].
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Handle of the RPC client, for services not covered here.
    pub fn handle(&self) -> &ClientHandle {
        &self.handle
    }

    /// Channel used for communicating with the bud the host is connected to.
    pub fn channel(&self) -> u32 {
        self.channel
    }

    /// The Maestro service, for requests not covered here.
    pub fn maestro(&self) -> MaestroService {
        MaestroService::new(self.handle.clone(), self.channel)
    }

    /// Bud the host is connected to, if known.
    pub fn connected_bud(&self) -> Option<Peer> {
        addr::address_for_channel(self.channel).map(|addr| addr.target())
    }

    /// Channel for communicating with the given bud or the case, via the bud
    /// the host is connected to. Some services are provided by each bud
    /// separately, e.g. the eartip fit test.
    pub fn channel_for(&self, peer: Peer) -> Result<u32, Error> {
        addr::address_for_channel(self.channel)
            .and_then(|addr| addr::channel_id(addr.source(), peer))
            .ok_or(Error::NoChannel(peer))
    }

    /// Software info, including the firmware versions of both buds and the
    /// case.
    pub async fn software_info(&self) -> Result<SoftwareInfo, Error> {
        self.call(self.maestro().get_software_info()).await
    }

    /// Hardware info, including serial numbers and hardware configurations.
    ///
    /// Each bud only knows its own configuration and potentially the one of
    /// the case, so this also asks the other bud, if connected, and fills in
    /// what is missing.
    pub async fn hardware_info(&self) -> Result<HardwareInfo, Error> {
        let mut info = self.call(self.maestro().get_hardware_info()).await?;

        let other = match self.connected_bud() {
            Some(Peer::LeftBtCore) => Peer::RightBtCore,
            _ => Peer::LeftBtCore,
        };

        let mut service = MaestroService::new(self.handle.clone(), self.channel_for(other)?);
        match tokio::time::timeout(OTHER_BUD_TIMEOUT, service.get_hardware_info()).await {
            Ok(other) => {
                let other = other?;
                info.fatp_config = merge_hardware_config(info.fatp_config, other.fatp_config);
                info.smt_config = merge_hardware_config(info.smt_config, other.smt_config);
            },
            Err(_) => tracing::debug!(?other, "other bud did not respond"),
        }

        Ok(info)
    }

    /// Current runtime info: battery, placement, and low latency mode.
    pub async fn runtime_info(&self) -> Result<RuntimeInfo, Error> {
        // The buds send the current state right after subscribing.
        let mut call = self.maestro().subscribe_to_runtime_info()?;

        self.call(async {
            call.stream().next().await
                .unwrap_or_else(|| Err(maestro::pwrpc::Error::aborted("stream terminated without item")))
        }).await
    }

    /// Battery levels of the buds and the case.
    pub async fn battery(&self) -> Result<Battery, Error> {
        let info = self.runtime_info().await?;
        let battery = info.battery_info.ok_or(Error::NoData)?;
        Ok(Battery::from_info(&battery))
    }

    /// Model of the buds. Only read once per service and its clones.
    pub async fn model(&self) -> Result<Model, Error> {
        let model = self.state.model.get_or_try_init(|| async {
            let info = self.call(self.maestro().get_hardware_info()).await?;
            Ok::<_, Error>(Model::from_device_type(info.device_type))
        }).await?;

        Ok(*model)
    }

    /// Run a request with the time limit.
    async fn call<T>(&self, request: impl Future<Output = Result<T, maestro::pwrpc::Error>>) -> Result<T, Error> {
        tokio::time::timeout(self.timeout, request).await
            .map_err(|_| Error::NoResponse)?
            .map_err(Error::from)
    }
}

/// Fill in values missing in the first config with the ones from the second.
fn merge_hardware_config(a: Option<HardwareConfig>, b: Option<HardwareConfig>) -> Option<HardwareConfig> {
    let (a, b) = match (a, b) {
        (Some(a), Some(b)) => (a, b),
        (a, b) => return a.or(b),
    };

    let merge = |a: String, b: String| if a.is_empty() { b } else { a };

    Some(HardwareConfig {
        left: merge(a.left, b.left),
        right: merge(a.right, b.right),
        case: merge(a.case, b.case),
    })
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_merge_hardware_config() {
        let config = |left: &str, right: &str, case: &str| HardwareConfig {
            left: left.into(), right: right.into(), case: case.into(),
        };

        let merged = merge_hardware_config(Some(config("a", "", "c")), Some(config("x", "b", "y")));
        assert_eq!(merged, Some(config("a", "b", "c")));

        assert_eq!(merge_hardware_config(None, Some(config("a", "", ""))), Some(config("a", "", "")));
        assert_eq!(merge_hardware_config(None, None), None);
    }
}
