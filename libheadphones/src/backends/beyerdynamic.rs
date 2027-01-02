//! Backend for beyerdynamic headphones.
//!
//! Descriptions and conversions are done by the `beyerdynamic` crate, see
//! [`beyerdynamic::generic`]. This only forwards calls.

use std::any::Any;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};

use beyerdynamic::generic::Property;
use beyerdynamic::Transport;

use tokio_util::sync::CancellationToken;

use crate::action::{ActionInfo, Record};
use crate::backend::{ChangeStream, Connection, DeviceOps};
use crate::backends::connect_error;
use crate::device::merge;
use crate::description::Description;
use crate::info::Battery;
use crate::property::PropertyInfo;
use crate::value::Value;
use crate::{Backend, Device, Driver, Error};


/// Backend for beyerdynamic headphones, such as the AMIRON 300 and AVENTHO
/// 300, see the `beyerdynamic` crate.
#[derive(Debug, Clone, Copy, Default)]
pub struct Beyerdynamic;

impl Backend for Beyerdynamic {
    fn id(&self) -> &'static str {
        "beyerdynamic"
    }

    fn name(&self) -> &'static str {
        "beyerdynamic"
    }

    fn probe(&self, info: &rfcomm::DeviceInfo) -> bool {
        beyerdynamic::is_compatible(info)
    }

    fn connect<'a>(
        &'a self,
        device: &'a rfcomm::Device,
        info: &'a rfcomm::DeviceInfo,
    ) -> BoxFuture<'a, Result<Connection, Error>> {
        async move {
            let transport = Transport::detect(info).ok_or(Error::Unsupported)?;

            let stream = device.connect(transport.uuid()).await.map_err(|err| connect_error(info, err))?;
            let (mut client, service) = beyerdynamic::connect(stream, transport);

            let driver: Driver = Box::pin(async move {
                client.run().await.map_err(|err| beyerdynamic::Error::Gaia(err).into())
            });

            Ok((Device::new(self.id(), Headphones { service }), driver))
        }.boxed()
    }
}

struct Headphones {
    service: beyerdynamic::Service,
}

impl DeviceOps for Headphones {
    fn vendor(&self) -> &dyn Any {
        &self.service
    }

    fn describe(&self) -> BoxFuture<'_, Result<Description, Error>> {
        async move {
            self.service.describe().await.map_err(Error::from)
        }.boxed()
    }

    fn get<'a>(&'a self, property: &'a PropertyInfo) -> BoxFuture<'a, Result<Value, Error>> {
        async move {
            let property = self.property(property).await?;
            Ok(self.service.read_property(property).await?)
        }.boxed()
    }

    fn get_many<'a>(&'a self, properties: &'a [&'a PropertyInfo]) -> BoxFuture<'a, Vec<Result<Value, Error>>> {
        async move {
            let mut checked = Vec::with_capacity(properties.len());
            for property in properties {
                checked.push(self.property(property).await);
            }

            let known: Vec<_> = checked.iter().filter_map(|property| property.as_ref().ok().copied()).collect();
            let values = self.service.read_properties(&known).await;

            merge(checked, values.into_iter().map(|value| value.map_err(Error::from)))
        }.boxed()
    }

    fn set<'a>(&'a self, property: &'a PropertyInfo, value: Value) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            let property = self.property(property).await?;
            Ok(self.service.write_property(property, &value).await?)
        }.boxed()
    }

    fn run<'a>(
        &'a self,
        action: &'a ActionInfo,
        _params: Record,
        stop: CancellationToken,
    ) -> BoxFuture<'a, Result<Record, Error>> {
        async move {
            // There is nothing to restore, this only waits for the response.
            tokio::select! {
                result = self.service.run_action(&action.id) => Ok(result?),
                () = stop.cancelled() => Err(Error::Cancelled),
            }
        }.boxed()
    }

    fn battery(&self) -> BoxFuture<'_, Result<Battery, Error>> {
        async move {
            self.service.battery_levels().await.map_err(Error::from)
        }.boxed()
    }

    fn details(&self) -> BoxFuture<'_, Result<Record, Error>> {
        async move {
            self.service.details().await.map_err(Error::from)
        }.boxed()
    }

    fn preview<'a>(&'a self, property: &'a PropertyInfo, value: Value) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            let property = self.property(property).await?;
            Ok(self.service.preview_property(property, &value).await?)
        }.boxed()
    }

    fn changes(&self) -> BoxFuture<'_, Result<ChangeStream, Error>> {
        async move {
            let changes = self.service.changes().await?
                .map(Ok)
                // Events end when the connection is closed.
                .chain(futures::stream::once(async { Err(Error::ConnectionLost(None)) }));

            Ok(changes.boxed())
        }.boxed()
    }
}

impl Headphones {
    /// The property of the vendor crate for a property of the description.
    async fn property(&self, property: &PropertyInfo) -> Result<Property, Error> {
        let model = self.service.model().await?;
        Property::from_id(&property.id, model).ok_or_else(|| Error::UnknownProperty(property.id.clone()))
    }
}


#[cfg(test)]
mod test {
    use std::time::Duration;

    use beyerdynamic::controls::MediaControl;
    use tokio::io::AsyncReadExt;
    use tokio::time::timeout;

    use super::*;

    /// Media controls take effect right away, but the response may take several
    /// seconds, which must not hold up stopping.
    #[tokio::test(start_paused = true)]
    async fn test_stop_action() {
        let (local, mut remote) = tokio::io::duplex(1024);
        let (mut client, service) = beyerdynamic::connect(local, Transport::Spp);
        let headphones = Headphones { service };

        let action = MediaControl::NextTrack.info();
        let stop = CancellationToken::new();

        let stopped = async {
            assert!(remote.read(&mut [0; 64]).await.unwrap() > 0);
            stop.cancel();
            std::future::pending::<()>().await;
        };

        tokio::select! {
            result = timeout(Duration::from_secs(1), headphones.run(&action, Record::new(), stop.clone())) => {
                assert!(matches!(result, Ok(Err(Error::Cancelled))), "{result:?}");
            },
            res = client.run() => panic!("client terminated: {res:?}"),
            () = stopped => unreachable!(),
        }
    }
}
