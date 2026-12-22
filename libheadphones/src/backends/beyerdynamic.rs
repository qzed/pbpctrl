//! Backend for beyerdynamic headphones.
//!
//! Descriptions and conversions are done by the `beyerdynamic` crate, see
//! [`beyerdynamic::generic`]. This only forwards calls.

use std::any::Any;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};

use beyerdynamic::generic::Changes;
use beyerdynamic::settings::SettingId;
use beyerdynamic::Transport;

use crate::backend::{ChangeStream, Connection, DeviceOps};
use crate::change::Change;
use crate::description::Description;
use crate::eq::{frequency_label, EqBand};
use crate::info::{Battery, Details};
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

            let stream = device.connect(transport.uuid()).await.map_err(Error::bluetooth)?;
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
            let id = setting_id(property)?;
            let value = self.service.get(id).await.map_err(Error::from)?;

            Ok(value.to_value())
        }.boxed()
    }

    fn get_many<'a>(&'a self, properties: &'a [&'a PropertyInfo]) -> BoxFuture<'a, Vec<Result<Value, Error>>> {
        async move {
            let ids: Vec<_> = properties.iter().map(|p| setting_id(p)).collect();
            let known: Vec<_> = ids.iter().filter_map(|id| id.as_ref().ok().copied()).collect();
            let mut values = self.service.get_many(&known).await.into_iter();

            ids.into_iter()
                .map(|id| match id {
                    Ok(_) => values.next()
                        .unwrap_or(Err(beyerdynamic::Error::Unsupported))
                        .map(|value| value.to_value())
                        .map_err(Error::from),
                    Err(err) => Err(err),
                })
                .collect()
        }.boxed()
    }

    fn set<'a>(&'a self, property: &'a PropertyInfo, value: Value) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            let id = setting_id(property)?;
            let value = id.from_value(&value).map_err(|_| Error::InvalidValue)?;

            self.service.set(value).await.map_err(Error::from)
        }.boxed()
    }

    fn battery(&self) -> BoxFuture<'_, Result<Battery, Error>> {
        async move {
            self.service.battery_levels().await.map_err(Error::from)
        }.boxed()
    }

    fn details(&self) -> BoxFuture<'_, Result<Details, Error>> {
        async move {
            self.service.details().await.map_err(Error::from)
        }.boxed()
    }

    fn equalizer(&self) -> BoxFuture<'_, Result<Vec<EqBand>, Error>> {
        async move {
            let bands = self.service.custom_eq().await.map_err(Error::from)?;

            let bands = bands.into_iter()
                .map(|band| EqBand {
                    label: frequency_label(band.frequency),
                    frequency: Some(band.frequency),
                    gain: band.gain,
                })
                .collect();

            Ok(bands)
        }.boxed()
    }

    fn set_equalizer<'a>(&'a self, gains: &'a [f32]) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            self.service.set_custom_eq(gains).await.map_err(Error::from)
        }.boxed()
    }

    fn preview_equalizer<'a>(&'a self, gains: &'a [f32]) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            self.service.preview_custom_eq(gains).await.map_err(Error::from)
        }.boxed()
    }

    fn changes(&self, description: Arc<Description>) -> BoxFuture<'_, Result<ChangeStream, Error>> {
        async move {
            let events = self.service.events().await?;
            let mut changes = Changes::new();

            let changes = events
                .filter_map(move |event| {
                    let change = changes.convert(event).filter(|change| match change {
                        Change::Property { id, .. } => description.property(id).is_some(),
                        _ => true,
                    });

                    std::future::ready(change.map(Ok))
                })
                // Events end when the connection is closed.
                .chain(futures::stream::once(async { Err(Error::ConnectionLost(None)) }));

            Ok(changes.boxed())
        }.boxed()
    }
}

fn setting_id(property: &PropertyInfo) -> Result<SettingId, Error> {
    property.id.parse().map_err(|_| Error::UnknownProperty(property.id.clone()))
}

