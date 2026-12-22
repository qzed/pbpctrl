//! Backend for Google Pixel Buds.
//!
//! Descriptions and conversions are done by the `googlepixel` crate, see
//! [`googlepixel::generic`]. This only forwards calls.

use std::any::Any;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};

use googlepixel::extras::{ActionId, MonitorId};
use googlepixel::generic::{mute_record, volume_record, PARAM_MUTED, PARAM_SOUND};
use googlepixel::settings::SettingId;
use googlepixel::states::StateId;

use tokio_util::sync::CancellationToken;

use crate::action::{ActionInfo, MonitorInfo, Record};
use crate::backend::{ChangeStream, Connection, DeviceOps, RecordStream};
use crate::backends::until_error;
use crate::change::Change;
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
        _info: &'a rfcomm::DeviceInfo,
    ) -> BoxFuture<'a, Result<Connection, Error>> {
        async move {
            let stream = device.connect(googlepixel::UUID).await.map_err(Error::bluetooth)?;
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
            if let Ok(id) = property.id.parse::<StateId>() {
                let value = self.service.state(id).await.map_err(Error::from)?;
                return Ok(value.to_value());
            }

            let id = setting_id(property)?;
            let value = self.service.get(id).await.map_err(Error::from)?;

            Ok(value.to_value())
        }.boxed()
    }

    fn get_many<'a>(&'a self, properties: &'a [&'a PropertyInfo]) -> BoxFuture<'a, Vec<Result<Value, Error>>> {
        async move {
            // Read the settings together, and the states together.
            let settings: Vec<_> = properties.iter().filter_map(|p| p.id.parse::<SettingId>().ok()).collect();
            let mut settings = self.service.get_many(&settings).await.into_iter();

            let states: Vec<_> = properties.iter().filter_map(|p| p.id.parse::<StateId>().ok()).collect();
            let mut states = self.service.states(&states).await.into_iter();

            let mut values = Vec::with_capacity(properties.len());

            for property in properties {
                let value = if property.id.parse::<SettingId>().is_ok() {
                    settings.next().unwrap_or(Err(googlepixel::Error::NoData))
                        .map(|value| value.to_value())
                        .map_err(Error::from)
                } else if property.id.parse::<StateId>().is_ok() {
                    states.next().unwrap_or(Err(googlepixel::Error::NoData))
                        .map(|value| value.to_value())
                        .map_err(Error::from)
                } else {
                    Err(Error::UnknownProperty(property.id.clone()))
                };

                values.push(value);
            }

            values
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
            let battery = self.service.battery().await.map_err(Error::from)?;
            Ok(battery.into())
        }.boxed()
    }

    fn details(&self) -> BoxFuture<'_, Result<Record, Error>> {
        async move {
            self.service.details().await.map_err(Error::from)
        }.boxed()
    }

    fn equalizer(&self) -> BoxFuture<'_, Result<Vec<f32>, Error>> {
        async move {
            let bands = self.service.custom_eq().await.map_err(Error::from)?;
            Ok(bands.into_iter().map(|band| band.gain).collect())
        }.boxed()
    }

    fn set_equalizer<'a>(&'a self, gains: &'a [f32]) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            self.service.set_custom_eq(gains).await.map_err(Error::from)
        }.boxed()
    }

    fn run<'a>(
        &'a self,
        action: &'a ActionInfo,
        params: Record,
        stop: CancellationToken,
    ) -> BoxFuture<'a, Result<Record, Error>> {
        async move {
            let id: ActionId = action.id.parse().map_err(|_| Error::UnknownAction(action.id.clone()))?;

            match id {
                ActionId::TakeAudio => self.service.take_audio(stop).await.map_err(Error::from)?,
                ActionId::EartipSealTestEnd => self.service.end_eartip_seal_test().await.map_err(Error::from)?,
                ActionId::EartipSealTest => {
                    let sound = params.get(PARAM_SOUND) == Some(&Value::Bool(true));
                    let seal = self.service.test_eartip_seal(sound, stop).await.map_err(Error::from)?;

                    return Ok(seal.to_record());
                },
            }

            Ok(Record::new())
        }.boxed()
    }

    fn monitor<'a>(
        &'a self,
        monitor: &'a MonitorInfo,
        params: Record,
        stop: CancellationToken,
    ) -> BoxFuture<'a, Result<RecordStream, Error>> {
        async move {
            let id: MonitorId = monitor.id.parse().map_err(|_| Error::UnknownMonitor(monitor.id.clone()))?;

            let records = match id {
                MonitorId::HeadGestures => self.service.head_gestures(stop).await.map_err(Error::from)?
                    .map(|gesture| gesture.map(|g| g.to_record()).map_err(Error::from))
                    .boxed(),
                MonitorId::MicMute => {
                    let muted = params.get(PARAM_MUTED) == Some(&Value::Bool(true));

                    self.service.mic_mute(muted, stop).await.map_err(Error::from)?
                        .map(|muted| muted.map(mute_record).map_err(Error::from))
                        .boxed()
                },
                MonitorId::Volume => self.service.volume(stop).await.map_err(Error::from)?
                    .map(|volume| volume.map(volume_record).map_err(Error::from))
                    .boxed(),
            };

            Ok(records)
        }.boxed()
    }

    fn changes(&self, description: Arc<Description>) -> BoxFuture<'_, Result<ChangeStream, Error>> {
        async move {
            let events = self.service.events()?;

            let changes = until_error(events)
                .filter_map(move |event| {
                    let change = match event {
                        Ok(event) => described(&description, event.to_change()).map(Ok),
                        Err(err) => Some(Err(err.into())),
                    };

                    std::future::ready(change)
                });

            Ok(changes.boxed())
        }.boxed()
    }
}

/// The change, if it is about something in the description.
fn described(description: &Description, change: Change) -> Option<Change> {
    match &change {
        Change::Property { id, .. } if description.property(id).is_none() => None,
        _ => Some(change),
    }
}

fn setting_id(property: &PropertyInfo) -> Result<SettingId, Error> {
    property.id.parse().map_err(|_| Error::UnknownProperty(property.id.clone()))
}



#[cfg(test)]
mod test {
    use googlepixel::Model;

    use super::*;

    #[test]
    fn test_described() {
        let description = Description {
            vendor: "Google".into(),
            model: crate::Model::Known("Pixel Buds Pro 2".into()),
            form_factor: None,
            features: Default::default(),
            properties: vec![SettingId::Mono.info(Model::PixelBudsPro2)],
            actions: Vec::new(),
            monitors: Vec::new(),
            details: Vec::new(),
            groups: Vec::new(),
        };

        let change = Change::Property { id: SettingId::Mono.id(), value: Some(Value::Bool(true)) };
        assert_eq!(described(&description, change.clone()), Some(change));

        // Changes of properties not in the description are not reported.
        let change = Change::Property { id: SettingId::CaseSounds.id(), value: Some(Value::Bool(true)) };
        assert_eq!(described(&description, change), None);
    }
}
