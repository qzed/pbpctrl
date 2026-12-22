//! Backend for beyerdynamic headphones.

use std::any::Any;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};

use beyerdynamic::settings::{Group, SettingId, Values};
use beyerdynamic::Transport;

use crate::backend::{Connection, DeviceOps};
use crate::description::{Description, Features, FormFactor, GroupInfo, Model};
use crate::eq::{frequency_label, EqBand, EqBandInfo, EqualizerInfo};
use crate::change::Change;
use crate::info::{Battery, BatteryLevel, Details, Part};
use crate::property::{Access, PropertyInfo};
use crate::value::{Choice, Value, ValueKind};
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

            let properties: Vec<_> = supported.into_iter()
                .map(|id| PropertyInfo {
                    id: crate::PropertyId::from_static(id.name()),
                    label: id.label().into(),
                    description: Some(id.description().into()),
                    group: Some(crate::GroupId::from_static(id.group().name())),
                    kind: kind(id.values(model)),
                    access: Access::SETTING.notify(id.notifies(model)),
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
                features: Features {
                    battery: true,
                    details: true,
                    equalizer: model.custom_eq_frequencies().map(|frequencies| EqualizerInfo {
                        bands: frequencies.iter().copied().map(EqBandInfo::with_frequency).collect(),
                        min: *beyerdynamic::eq::GAIN_RANGE.start(),
                        max: *beyerdynamic::eq::GAIN_RANGE.end(),
                        step: Some(beyerdynamic::eq::GAIN_STEP),
                        preview: model.can_preview_custom_eq(),
                    }),
                    changes: true,
                },
                groups: groups(&properties),
                properties,
                actions: Vec::new(),
                monitors: Vec::new(),
            })
        }.boxed()
    }

    fn get<'a>(&'a self, setting: &'a PropertyInfo) -> BoxFuture<'a, Result<Value, Error>> {
        async move {
            let id = setting_id(setting)?;
            let value = self.service.get(id).await.map_err(error)?;

            setting.kind.from_number(value.to_number())
        }.boxed()
    }

    fn set<'a>(&'a self, setting: &'a PropertyInfo, value: Value) -> BoxFuture<'a, Result<(), Error>> {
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
            let remaining = optional(self.service.remaining_time().await)?;

            Ok(convert_battery(battery, remaining))
        }.boxed()
    }

    fn details(&self) -> BoxFuture<'_, Result<Details, Error>> {
        use beyerdynamic::types::{Firmware as F, SerialNumbers as S};

        async move {
            let mut details = Details {
                name: optional(self.service.name().await)?,
                ..Default::default()
            };

            if let Some(firmware) = optional(self.service.firmware().await)? {
                details.firmware = match firmware {
                    F::Headset { version } => vec![(Part::Device, version.to_string())],
                    F::Earbuds { left, right, case } => [(Part::Left, left), (Part::Right, right), (Part::Case, case)]
                        .into_iter()
                        .filter_map(|(part, version)| Some((part, version?.to_string())))
                        .collect(),
                };
            }

            if let Some(serials) = optional(self.service.serial_numbers().await)? {
                details.serial_numbers = match serials {
                    S::Headset { serial } => vec![(Part::Device, serial)],
                    S::Earbuds { left, right } => vec![(Part::Left, left), (Part::Right, right)],
                };
            }

            details.color = optional(self.service.color().await)?.map(|c| c.color.to_string());

            Ok(details)
        }.boxed()
    }

    fn equalizer(&self) -> BoxFuture<'_, Result<Vec<EqBand>, Error>> {
        async move {
            let bands = self.service.custom_eq().await.map_err(error)?;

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
            self.service.set_custom_eq(gains).await.map_err(error)
        }.boxed()
    }

    fn preview_equalizer<'a>(&'a self, gains: &'a [f32]) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            self.service.preview_custom_eq(gains).await.map_err(error)
        }.boxed()
    }

    fn changes(&self, description: Arc<Description>) -> BoxFuture<'_, Result<BoxStream<'static, Change>, Error>> {
        async move {
            let events = self.service.events().await.map_err(error)?;

            // Battery levels and remaining times are reported separately.
            let mut battery = None;
            let mut remaining = None;

            let events = events.filter_map(move |event| {
                use beyerdynamic::Event as E;

                let event = match event {
                    E::Battery(value) => {
                        battery = Some(value);
                        Some(Change::Battery(convert_battery(value, remaining)))
                    },
                    E::RemainingTime(value) => {
                        remaining = Some(value);
                        battery.map(|battery| Change::Battery(convert_battery(battery, remaining)))
                    },
                    E::Setting(value) => description.property(&crate::PropertyId::from_static(value.id().name())).and_then(|setting| {
                        let value = setting.kind.from_number(value.to_number()).ok()?;
                        Some(Change::Property { id: setting.id.clone(), value: Some(value) })
                    }),
                    E::AdaptiveAncLevel(level) => Some(Change::Other {
                        label: "Adaptive noise cancelling level".into(),
                        value: level.to_string(),
                    }),
                    E::PlayStatus(status) => Some(Change::Other {
                        label: "Playback".into(),
                        value: status.to_string(),
                    }),
                    E::Unknown { .. } => None,
                };

                std::future::ready(event)
            });

            Ok(events.boxed())
        }.boxed()
    }
}

fn convert_battery(
    battery: beyerdynamic::types::Battery,
    remaining: Option<beyerdynamic::types::RemainingTime>,
) -> Battery {
    use beyerdynamic::types::{Battery as B, RemainingTime as R};

    let level = |part, percent, remaining| BatteryLevel { part, percent, charging: None, remaining };

    let levels = match battery {
        B::Headset { level: percent } => {
            let remaining = match remaining {
                Some(R::Headset { time }) => Some(time),
                _ => None,
            };

            vec![level(Part::Device, Some(percent), remaining)]
        },
        B::Earbuds { left, right, case } => {
            let (left_time, right_time) = match remaining {
                Some(R::Earbuds { left, right }) => (left, right),
                _ => (None, None),
            };

            vec![
                level(Part::Left, left, left_time),
                level(Part::Right, right, right_time),
                level(Part::Case, case, None),
            ]
        },
    };

    Battery { levels }
}

/// Treat information the device does not provide as missing.
fn optional<T>(result: Result<T, beyerdynamic::Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(beyerdynamic::Error::Unsupported) => Ok(None),
        Err(err) => Err(error(err)),
    }
}

fn setting_id(setting: &PropertyInfo) -> Result<SettingId, Error> {
    setting.id.parse().map_err(|_| Error::UnknownProperty(setting.id.clone()))
}

/// Groups used by the given settings, in the order of the vendor crate.
fn groups(settings: &[PropertyInfo]) -> Vec<GroupInfo> {
    Group::ALL.iter()
        .filter(|group| settings.iter().any(|s| s.group.as_deref() == Some(group.name())))
        .map(|group| GroupInfo { id: crate::GroupId::from_static(group.name()), label: group.label().into(), description: None })
        .collect()
}

fn kind(values: Values) -> ValueKind {
    match values {
        Values::Bool => ValueKind::Bool,
        Values::Range(range) => ValueKind::Int { min: Some((*range.start()).into()), max: Some((*range.end()).into()), unit: None },
        Values::List(values) => {
            let choices = values.iter()
                .filter_map(|value| {
                    Some(Choice {
                        number: u32::try_from(value.to_number()).ok()?,
                        name: crate::ChoiceName::new(value.to_string()).ok()?,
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


#[cfg(test)]
mod test {
    use beyerdynamic::types::Model;

    use super::*;

    #[test]
    fn test_ids() {
        for group in Group::ALL {
            crate::GroupId::from_static(group.name());
        }

        for model in [Model::Amiron300, Model::Aventho300, Model::Unknown(0)] {
            for id in SettingId::ALL {
                crate::PropertyId::from_static(id.name());

                // All values offered have valid names.
                if let Values::List(values) = id.values(model) {
                    let ValueKind::Choice(choices) = kind(id.values(model)) else { panic!() };
                    assert_eq!(choices.len(), values.len(), "{id}");
                }
            }
        }
    }
}
