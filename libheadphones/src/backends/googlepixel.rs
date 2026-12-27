//! Backend for Google Pixel Buds.
//!
//! Descriptions and conversions are done by the `googlepixel` crate, see
//! [`googlepixel::generic`]. This only forwards calls.

use std::any::Any;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};

use googlepixel::generic::Property;

use tokio_util::sync::CancellationToken;

use crate::action::{ActionInfo, MonitorInfo, Record};
use crate::backend::{ChangeStream, Connection, DeviceOps, RecordStream};
use crate::backends::{connect_error, until_error};
use crate::device::merge;
use crate::description::Description;
use crate::info::Battery;
use crate::property::PropertyInfo;
use crate::value::Value;
use crate::{Backend, Device, Driver, Error};


/// Backend for Google Pixel Buds, see the `googlepixel` crate.
#[derive(Debug, Clone, Copy, Default)]
pub struct GooglePixel;

impl Backend for GooglePixel {
    fn id(&self) -> &'static str {
        "googlepixel"
    }

    fn name(&self) -> &'static str {
        "Google Pixel Buds"
    }

    fn probe(&self, info: &rfcomm::DeviceInfo) -> bool {
        googlepixel::is_compatible(info)
    }

    fn connect<'a>(
        &'a self,
        device: &'a rfcomm::Device,
        info: &'a rfcomm::DeviceInfo,
    ) -> BoxFuture<'a, Result<Connection, Error>> {
        async move {
            let stream = device.connect(googlepixel::UUID).await.map_err(|err| connect_error(info, err))?;
            let (mut client, service) = googlepixel::connect(stream).await?;

            let driver: Driver = Box::pin(async move {
                client.run().await.map_err(|err| googlepixel::Error::Rpc(err).into())
            });

            Ok((Device::new(self.id(), PixelBuds { service }), driver))
        }.boxed()
    }
}

struct PixelBuds {
    service: googlepixel::Service,
}

impl DeviceOps for PixelBuds {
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
            Ok(self.service.read_property(self.property(property)?).await?)
        }.boxed()
    }

    fn get_many<'a>(&'a self, properties: &'a [&'a PropertyInfo]) -> BoxFuture<'a, Vec<Result<Value, Error>>> {
        async move {
            let properties: Vec<_> = properties.iter().map(|property| self.property(property)).collect();
            let known: Vec<_> = properties.iter().filter_map(|property| property.as_ref().ok().copied()).collect();
            let values = self.service.read_properties(&known).await;

            merge(properties, values.into_iter().map(|value| value.map_err(Error::from)))
        }.boxed()
    }

    fn set<'a>(&'a self, property: &'a PropertyInfo, value: Value) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            Ok(self.service.write_property(self.property(property)?, &value).await?)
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

    fn run<'a>(
        &'a self,
        action: &'a ActionInfo,
        params: Record,
        stop: CancellationToken,
    ) -> BoxFuture<'a, Result<Record, Error>> {
        async move {
            Ok(self.service.run_action(&action.id, &params, stop).await?)
        }.boxed()
    }

    fn monitor<'a>(
        &'a self,
        monitor: &'a MonitorInfo,
        params: Record,
        stop: CancellationToken,
    ) -> BoxFuture<'a, Result<RecordStream, Error>> {
        async move {
            let records = self.service.start_monitor(&monitor.id, &params, stop).await?;
            Ok(records.map(|record| record.map_err(Error::from)).boxed())
        }.boxed()
    }

    fn changes(&self) -> BoxFuture<'_, Result<ChangeStream, Error>> {
        async move {
            let changes = until_error(self.service.events()?)
                .flat_map(|event| {
                    let changes: Vec<_> = match event {
                        Ok(event) => event.to_changes().into_iter().map(Ok).collect(),
                        Err(err) => vec![Err(err.into())],
                    };

                    futures::stream::iter(changes)
                });

            Ok(changes.boxed())
        }.boxed()
    }
}

impl PixelBuds {
    /// The property of the vendor crate for a property of the description.
    fn property(&self, property: &PropertyInfo) -> Result<Property, Error> {
        Property::from_id(&property.id).ok_or_else(|| Error::UnknownProperty(property.id.clone()))
    }
}
