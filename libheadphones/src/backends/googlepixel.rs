//! Backend for Google Pixel Buds.

use std::any::Any;

use futures::future::BoxFuture;
use futures::FutureExt;

use googlepixel::settings::{SettingId, Values};

use crate::backend::{Connection, DeviceOps};
use crate::description::{Description, FormFactor, Model};
use crate::settings::{Choice, SettingInfo, Value, ValueKind};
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
        _info: &'a rfcomm::DeviceInfo,
    ) -> BoxFuture<'a, Result<Connection, Error>> {
        async move {
            let stream = device.connect(googlepixel::UUID).await?;
            let (mut client, service) = googlepixel::connect(stream).await
                .map_err(Error::backend)?;

            let driver: Driver = Box::pin(async move {
                client.run().await.map_err(Error::backend)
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
            let model = self.service.model().await.map_err(error)?;
            let supported = self.service.supported_settings().await.map_err(error)?;

            let settings = supported.into_iter()
                .map(|id| SettingInfo {
                    id: id.name().into(),
                    label: id.label().into(),
                    description: Some(id.description().into()),
                    kind: kind(id.values(model)),
                    disconnects: false,
                    advanced: id.is_internal(),
                })
                .collect();

            Ok(Description {
                vendor: "Google".into(),
                model: match model {
                    googlepixel::Model::Unknown(device_type) => Model::Unknown(device_type.to_string()),
                    model => Model::Known(model.to_string()),
                },
                form_factor: Some(FormFactor::Earbuds),
                settings,
            })
        }.boxed()
    }

    fn get<'a>(&'a self, setting: &'a SettingInfo) -> BoxFuture<'a, Result<Value, Error>> {
        async move {
            let id = setting_id(setting)?;
            let value = self.service.get(id).await.map_err(error)?;

            setting.kind.from_number(value.to_number())
        }.boxed()
    }

    fn set<'a>(&'a self, setting: &'a SettingInfo, value: Value) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            let id = setting_id(setting)?;
            let value = setting.kind.to_number(&value).ok_or(Error::InvalidValue)?;
            let value = id.from_number(value).map_err(|_| Error::InvalidValue)?;

            self.service.set(value).await.map_err(error)
        }.boxed()
    }
}

fn setting_id(setting: &SettingInfo) -> Result<SettingId, Error> {
    setting.id.parse().map_err(|_| Error::UnknownSetting(setting.id.clone()))
}

fn kind(values: Values) -> ValueKind {
    match values {
        Values::Bool => ValueKind::Bool,
        Values::Range(range) => ValueKind::Int { min: (*range.start()).into(), max: (*range.end()).into() },
        Values::List(values) => {
            let choices = values.iter()
                .filter_map(|value| {
                    Some(Choice {
                        id: u32::try_from(value.to_number()).ok()?,
                        name: value.to_string(),
                        label: value.label(),
                        description: value.description().map(Into::into),
                    })
                })
                .collect();

            ValueKind::Choice(choices)
        },
    }
}

fn error(err: googlepixel::Error) -> Error {
    match err {
        googlepixel::Error::Unsupported => Error::Unsupported,
        googlepixel::Error::InvalidValue => Error::InvalidValue,
        err => Error::backend(err),
    }
}
