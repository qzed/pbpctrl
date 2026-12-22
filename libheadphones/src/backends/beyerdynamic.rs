//! Backend for beyerdynamic headphones.

use std::any::Any;

use futures::future::BoxFuture;
use futures::FutureExt;

use beyerdynamic::settings::{SettingId, Values};
use beyerdynamic::Transport;

use crate::backend::{Connection, DeviceOps};
use crate::description::{Description, FormFactor, Model};
use crate::settings::{Choice, SettingInfo, Value, ValueKind};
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

            let stream = device.connect(transport.uuid()).await?;
            let (mut client, service) = beyerdynamic::connect(stream, transport);

            let driver: Driver = Box::pin(async move {
                client.run().await.map_err(Error::backend)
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
            let model = self.service.model().await.map_err(error)?;
            let supported = self.service.supported_settings().await.map_err(error)?;

            let settings = supported.into_iter()
                .map(|id| SettingInfo {
                    id: id.name().into(),
                    label: id.label().into(),
                    description: Some(id.description().into()),
                    kind: kind(id.values(model)),
                    disconnects: id.disconnects(model),
                    advanced: false,
                })
                .collect();

            let form_factor = model.is_earbuds()
                .map(|earbuds| if earbuds { FormFactor::Earbuds } else { FormFactor::Headphones });

            Ok(Description {
                vendor: "beyerdynamic".into(),
                model: match model {
                    beyerdynamic::types::Model::Unknown(id) => Model::Unknown(id.to_string()),
                    model => Model::Known(model.to_string()),
                },
                form_factor,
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

fn error(err: beyerdynamic::Error) -> Error {
    match err {
        beyerdynamic::Error::Unsupported => Error::Unsupported,
        beyerdynamic::Error::InvalidValue => Error::InvalidValue,
        err => Error::backend(err),
    }
}
