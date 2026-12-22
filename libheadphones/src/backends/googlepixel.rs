//! Backend for Google Pixel Buds.

use std::any::Any;

use futures::future::BoxFuture;
use futures::FutureExt;

use googlepixel::settings::{SettingId, Values};

use crate::backend::{Connection, DeviceOps};
use crate::description::{Description, Features, FormFactor, Model};
use crate::info::{Battery, BatteryLevel, ChargingState, Details, Part};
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
                features: Features { battery: true, details: true },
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

    fn battery(&self) -> BoxFuture<'_, Result<Battery, Error>> {
        async move {
            let battery = self.service.battery().await.map_err(error)?;

            let level = |part, level: Option<googlepixel::types::BatteryLevel>| {
                use googlepixel::types::ChargingState as C;

                BatteryLevel {
                    part,
                    percent: level.map(|l| l.percent),
                    charging: level.and_then(|l| match l.charging {
                        C::NotCharging => Some(ChargingState::NotCharging),
                        C::Charging => Some(ChargingState::Charging),
                        C::ChargingWireless => Some(ChargingState::ChargingWirelessly),
                        C::Unknown => None,
                    }),
                    remaining: None,
                }
            };

            let levels = vec![
                level(Part::Left, battery.left),
                level(Part::Right, battery.right),
                level(Part::Case, battery.case),
            ];

            Ok(Battery { levels })
        }.boxed()
    }

    fn details(&self) -> BoxFuture<'_, Result<Details, Error>> {
        async move {
            let software = self.service.software_info().await.map_err(error)?;
            let hardware = self.service.hardware_info().await.map_err(error)?;

            let mut details = Details::default();

            if let Some(firmware) = software.firmware {
                let parts = [(Part::Left, firmware.left), (Part::Right, firmware.right), (Part::Case, firmware.case)];
                details.firmware = parts.into_iter()
                    .filter_map(|(part, version)| Some((part, version?.version_string)))
                    .filter(|(_, version)| !version.is_empty())
                    .collect();
            }

            if let Some(serials) = hardware.serial_number {
                let parts = [(Part::Left, serials.left), (Part::Right, serials.right), (Part::Case, serials.case)];
                details.serial_numbers = parts.into_iter()
                    .filter(|(_, serial)| !serial.is_empty())
                    .collect();
            }

            if let Some(sku) = hardware.sku {
                details.other.push(("SKU".into(), sku.to_string()));
            }

            let versions = [("Hardware version (buds)", hardware.bud_version), ("Hardware version (case)", hardware.case_version)];
            for (label, version) in versions {
                if let Some(name) = version.and_then(googlepixel::types::hardware_version_name) {
                    details.other.push((label.into(), name));
                }
            }

            Ok(details)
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
