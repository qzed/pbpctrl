//! Backend for Google Pixel Buds.

use std::any::Any;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};

use googlepixel::extras::{ActionId, BudSeal, HeadGestureKind, MonitorId, SealVerdict};
use googlepixel::settings::{Group, SettingId, SettingValue, Values};
use googlepixel::states::{StateValue, StateValues};

use tokio_util::sync::CancellationToken;

use crate::action::{ActionInfo, FieldInfo, MonitorInfo, Record};
use crate::backend::{Connection, DeviceOps, RecordStream};
use crate::description::{Description, Features, FormFactor, GroupInfo, Model};
use crate::eq::{EqBand, EqBandInfo, EqualizerInfo};
use crate::change::Change;
use crate::info::{Battery, BatteryLevel, ChargingState, Details, Part};
use crate::property::{Access, PropertyInfo};
use crate::value::{Choice, Unit, Value, ValueKind};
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
            let states = self.service.supported_states().await.map_err(error)?;

            let mut properties: Vec<_> = supported.into_iter()
                .map(|id| PropertyInfo {
                    id: crate::PropertyId::from_static(id.name()),
                    label: id.label().into(),
                    description: Some(id.description().into()),
                    group: Some(crate::GroupId::from_static(id.group().name())),
                    kind: kind(id.values(model)),
                    access: Access::SETTING.notify(id.notifies()),
                    disconnects: false,
                    advanced: id.is_internal(),
                })
                .collect();

            properties.extend(states.iter().map(|id| PropertyInfo {
                id: crate::PropertyId::from_static(id.name()),
                label: id.label().into(),
                description: Some(id.description().into()),
                group: Some(crate::GroupId::from_static(id.group().name())),
                kind: state_kind(id.values()),
                access: Access::STATE.notify(id.notifies()),
                disconnects: false,
                advanced: false,
            }));

            let actions: Vec<_> = ActionId::supported(model).iter().map(action_info).collect();
            let monitors: Vec<_> = MonitorId::supported(model).iter().map(monitor_info).collect();

            Ok(Description {
                vendor: "Google".into(),
                model: match model {
                    googlepixel::Model::Unknown(device_type) => Model::Unknown(device_type.to_string()),
                    model => Model::Known(model.to_string()),
                },
                form_factor: Some(FormFactor::Earbuds),
                features: Features {
                    battery: true,
                    details: true,
                    equalizer: Some(EqualizerInfo {
                        bands: googlepixel::types::EQ_BANDS.iter()
                            .map(|name| EqBandInfo { label: (*name).into(), frequency: None })
                            .collect(),
                        min: *googlepixel::types::EQ_GAIN_RANGE.start(),
                        max: *googlepixel::types::EQ_GAIN_RANGE.end(),
                        step: None,
                        preview: false,
                    }),
                    changes: true,
                },
                groups: groups(&properties, &actions, &monitors),
                properties,
                actions,
                monitors,
            })
        }.boxed()
    }

    fn get<'a>(&'a self, setting: &'a PropertyInfo) -> BoxFuture<'a, Result<Value, Error>> {
        async move {
            if !setting.is_setting() {
                let id = setting.id.parse().map_err(|_| Error::UnknownProperty(setting.id.clone()))?;
                let value = self.service.state(id).await.map_err(error)?;

                return Ok(state_value(&setting.kind, value));
            }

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
            Ok(convert_battery(&battery))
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

    fn equalizer(&self) -> BoxFuture<'_, Result<Vec<EqBand>, Error>> {
        async move {
            let bands = self.service.custom_eq().await.map_err(error)?;

            let bands = bands.into_iter()
                .map(|band| EqBand { label: band.name.into(), frequency: None, gain: band.gain })
                .collect();

            Ok(bands)
        }.boxed()
    }

    fn set_equalizer<'a>(&'a self, gains: &'a [f32]) -> BoxFuture<'a, Result<(), Error>> {
        async move {
            self.service.set_custom_eq(gains).await.map_err(error)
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
            let mut result = Record::new();

            match id {
                ActionId::TakeAudio => self.service.take_audio(stop).await.map_err(error)?,
                ActionId::EndTestMode => self.service.end_test_mode().await.map_err(error)?,
                ActionId::EartipSealTest => {
                    let sound = params.get("sound") == Some(&Value::Bool(true));
                    let seal = self.service.test_eartip_seal(sound, stop).await.map_err(error)?;

                    seal_record(&mut result, &SEAL_LEFT, &seal.left);
                    seal_record(&mut result, &SEAL_RIGHT, &seal.right);
                },
            }

            Ok(result)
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
                MonitorId::HeadGestures => self.service.head_gestures(stop).await.map_err(error)?
                    .map(|gesture| gesture.map_err(error).map(|gesture| {
                        let mut record = Record::new()
                            .with(crate::FieldId::from_static("gesture"), Value::Choice(gesture.kind.to_number() as u32));

                        if let Some(count) = gesture.count {
                            record.push(crate::FieldId::from_static("count"), Value::Int(count.into()));
                        }

                        record
                    }))
                    .boxed(),
                MonitorId::MicMute => {
                    let muted = params.get("muted") == Some(&Value::Bool(true));

                    self.service.mic_mute(muted, stop).await.map_err(error)?
                        .map(|muted| muted.map_err(error).map(|muted| Record::new().with(crate::FieldId::from_static("muted"), Value::Bool(muted))))
                        .boxed()
                },
            };

            Ok(records)
        }.boxed()
    }

    fn changes(&self, description: Arc<Description>) -> BoxFuture<'_, Result<BoxStream<'static, Change>, Error>> {
        async move {
            let events = self.service.events().map_err(error)?;

            let events = events
                // Errors mean that the buds stopped reporting, see the driver.
                .scan((), |_, event| {
                    let event = event.inspect_err(|err| tracing::debug!("events ended: {err}")).ok();
                    std::future::ready(event)
                })
                .filter_map(move |event| std::future::ready(convert_event(&description, event)));

            Ok(events.boxed())
        }.boxed()
    }
}

fn convert_event(description: &Description, event: googlepixel::Event) -> Option<Change> {
    use googlepixel::Event as E;

    let event = match event {
        E::Setting(value) => {
            let setting = description.property(&crate::PropertyId::from_static(value.id().name()))?;
            let value = setting.kind.from_number(value.to_number()).ok()?;
            Change::Property { id: setting.id.clone(), value: Some(value) }
        },
        E::Battery(battery) => Change::Battery(convert_battery(&battery)),
        E::State(value) => {
            let state = description.property(&crate::PropertyId::from_static(value.id().name()))?;
            Change::Property { id: state.id.clone(), value: Some(state_value(&state.kind, value)) }
        },
    };

    Some(event)
}

fn convert_battery(battery: &googlepixel::types::Battery) -> Battery {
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

    Battery { levels }
}

fn setting_id(setting: &PropertyInfo) -> Result<SettingId, Error> {
    setting.id.parse().map_err(|_| Error::UnknownProperty(setting.id.clone()))
}

/// Groups used by the given entries, in the order of the vendor crate.
fn groups(properties: &[PropertyInfo], actions: &[ActionInfo], monitors: &[MonitorInfo]) -> Vec<GroupInfo> {
    let used: Vec<_> = properties.iter().map(|p| &p.group)
        .chain(actions.iter().map(|a| &a.group))
        .chain(monitors.iter().map(|m| &m.group))
        .flatten()
        .collect();

    Group::ALL.iter()
        .filter(|group| used.iter().any(|g| *g == group.name()))
        .map(|group| GroupInfo { id: crate::GroupId::from_static(group.name()), label: group.label().into(), description: None })
        .collect()
}

fn kind(values: Values) -> ValueKind {
    match values {
        Values::Bool => ValueKind::Bool,
        Values::Range(range) => ValueKind::Int { min: Some((*range.start()).into()), max: Some((*range.end()).into()), unit: None },
        Values::List(values) => ValueKind::Choice(choices(values)),
        Values::Flags { values, min } => ValueKind::Flags { choices: choices(values), min },
    }
}

fn state_kind(values: StateValues) -> ValueKind {
    let number = |min, unit| ValueKind::Float { min, max: None, step: None, unit: Some(unit) };

    match values {
        StateValues::Bool => ValueKind::Bool,
        StateValues::Decibel => number(None, Unit::Decibel),
        StateValues::Percent => number(Some(0.0), Unit::Percent),
    }
}

fn state_value(kind: &ValueKind, value: StateValue) -> Value {
    match kind {
        ValueKind::Bool => Value::Bool(value.to_number() != 0.0),
        _ => Value::Float(value.to_number()),
    }
}

fn choices(values: &[SettingValue]) -> Vec<Choice> {
    values.iter()
        .filter_map(|value| {
            Some(Choice {
                number: u32::try_from(value.to_number()).ok()?,
                name: crate::ChoiceName::new(value.to_string()).ok()?,
                label: value.label(),
                description: value.description().map(Into::into),
            })
        })
        .collect()
}

fn action_info(id: &ActionId) -> ActionInfo {
    let (params, result) = match id {
        ActionId::EartipSealTest => {
            let params = vec![FieldInfo {
                id: crate::FieldId::from_static("sound"),
                label: "Play test sound".into(),
                description: Some("Play a bass-heavy sound on the default audio output for the duration of the test. Otherwise, other audio needs to be played.".into()),
                kind: ValueKind::Bool,
                default: Some(Value::Bool(true)),
            }];

            let result = [SEAL_LEFT, SEAL_RIGHT].iter().flat_map(seal_fields).collect();

            (params, result)
        },
        ActionId::TakeAudio | ActionId::EndTestMode => (Vec::new(), Vec::new()),
    };

    ActionInfo {
        id: crate::ActionId::from_static(id.name()),
        label: id.label().into(),
        description: Some(id.description().into()),
        group: Some(crate::GroupId::from_static(id.group().name())),
        params,
        result,
        long_running: *id == ActionId::EartipSealTest,
        recovery: id.recovery().map(|id| crate::ActionId::from_static(id.name())),
        advanced: id.is_internal(),
    }
}

/// IDs and label of the results of the eartip seal test for a bud.
struct SealFields {
    seal: &'static str,
    fit: &'static str,
    noise: &'static str,
    label: &'static str,
}

const SEAL_LEFT: SealFields = SealFields { seal: "left-seal", fit: "left-fit", noise: "left-noise", label: "Left bud" };
const SEAL_RIGHT: SealFields = SealFields { seal: "right-seal", fit: "right-fit", noise: "right-noise", label: "Right bud" };

fn seal_fields(ids: &SealFields) -> [FieldInfo; 3] {
    let verdicts = SealVerdict::ALL.iter()
        .enumerate()
        .map(|(i, verdict)| Choice {
            number: i as u32,
            name: crate::ChoiceName::from_static(verdict.name()),
            label: verdict.label().into(),
            description: Some(verdict.description().into()),
        })
        .collect();

    let score = ValueKind::Float { min: Some(0.0), max: None, step: None, unit: None };

    [
        field(ids.seal, format!("{}: seal", ids.label), ValueKind::Choice(verdicts)),
        field(ids.fit, format!("{}: fit score", ids.label), score.clone()),
        field(ids.noise, format!("{}: noise score", ids.label), score),
    ]
}

fn field(id: &'static str, label: impl Into<String>, kind: ValueKind) -> FieldInfo {
    FieldInfo { id: crate::FieldId::from_static(id), label: label.into(), description: None, kind, default: None }
}

fn seal_record(record: &mut Record, ids: &SealFields, seal: &BudSeal) {
    let verdict = SealVerdict::ALL.iter().position(|v| *v == seal.verdict).unwrap_or_default();
    record.push(crate::FieldId::from_static(ids.seal), Value::Choice(verdict as u32));

    if let Some(fit) = seal.fit {
        record.push(crate::FieldId::from_static(ids.fit), Value::Float(fit.into()));
    }
    if let Some(noise) = seal.noise {
        record.push(crate::FieldId::from_static(ids.noise), Value::Float(noise.into()));
    }
}

fn monitor_info(id: &MonitorId) -> MonitorInfo {
    let (params, fields) = match id {
        MonitorId::HeadGestures => {
            let gestures = HeadGestureKind::ALL.iter()
                .map(|kind| Choice {
                    number: kind.to_number() as u32,
                    name: crate::ChoiceName::from_static(kind.name()),
                    label: kind.label().into(),
                    description: None,
                })
                .collect();

            let fields = vec![
                field("gesture", "Gesture", ValueKind::Choice(gestures)),
                FieldInfo {
                    description: Some("Number of consecutive movements, where a full nod or shake counts as two.".into()),
                    ..field("count", "Count", ValueKind::Int { min: Some(0), max: Some(u32::MAX.into()), unit: None })
                },
            ];

            (Vec::new(), fields)
        },
        MonitorId::MicMute => {
            let params = vec![FieldInfo {
                id: crate::FieldId::from_static("muted"),
                label: "Muted".into(),
                description: Some("State to start with if the buds do not know it, e.g. the last reported one when starting again after the connection has been lost.".into()),
                kind: ValueKind::Bool,
                default: Some(Value::Bool(false)),
            }];

            (params, vec![field("muted", "Muted", ValueKind::Bool)])
        },
    };

    MonitorInfo {
        id: crate::MonitorId::from_static(id.name()),
        label: id.label().into(),
        description: Some(id.description().into()),
        group: Some(crate::GroupId::from_static(id.group().name())),
        params,
        fields,
        advanced: false,
    }
}

fn error(err: googlepixel::Error) -> Error {
    match err {
        googlepixel::Error::Unsupported => Error::Unsupported,
        googlepixel::Error::InvalidValue => Error::InvalidValue,
        googlepixel::Error::Unavailable => Error::Unavailable,
        googlepixel::Error::Cancelled => Error::Cancelled,
        err => Error::backend(err),
    }
}


#[cfg(test)]
mod test {
    use googlepixel::maestro::service::settings::AncState;

    use googlepixel::states::StateId;

    use super::*;

    #[test]
    fn test_ids() {
        for group in Group::ALL {
            crate::GroupId::from_static(group.name());
        }

        for model in [googlepixel::Model::PixelBudsPro, googlepixel::Model::PixelBudsPro2, googlepixel::Model::Unknown(0)] {
            for id in SettingId::ALL {
                crate::PropertyId::from_static(id.name());

                // All values offered have valid names.
                let count = match (id.values(model), kind(id.values(model))) {
                    (Values::List(values), ValueKind::Choice(choices)) => Some((values.len(), choices.len())),
                    (Values::Flags { values, .. }, ValueKind::Flags { choices, .. }) => Some((values.len(), choices.len())),
                    _ => None,
                };

                if let Some((values, choices)) = count {
                    assert_eq!(values, choices, "{id}");
                }
            }

            for id in StateId::supported(model) {
                crate::PropertyId::from_static(id.name());
            }

            let _: Vec<_> = ActionId::supported(model).iter().map(action_info).collect();
            let _: Vec<_> = MonitorId::supported(model).iter().map(monitor_info).collect();
        }
    }

    #[test]
    fn test_convert_event() {
        let setting = |id: SettingId| PropertyInfo {
            id: crate::PropertyId::from_static(id.name()),
            label: id.label().into(),
            description: None,
            group: None,
            kind: kind(id.values(googlepixel::Model::PixelBudsPro2)),
            access: Access::SETTING.notify(true),
            disconnects: false,
            advanced: false,
        };

        let state = |id: StateId| PropertyInfo {
            id: crate::PropertyId::from_static(id.name()),
            label: id.label().into(),
            description: None,
            group: None,
            kind: state_kind(id.values()),
            access: Access::STATE.notify(true),
            disconnects: false,
            advanced: false,
        };

        let description = Description {
            vendor: "Google".into(),
            model: crate::Model::Known("Pixel Buds Pro 2".into()),
            form_factor: Some(FormFactor::Earbuds),
            features: Features::default(),
            properties: vec![
                setting(SettingId::AncMode),
                setting(SettingId::Mono),
                state(StateId::LeftInCase),
                state(StateId::Volume),
            ],
            actions: Vec::new(),
            monitors: Vec::new(),
            groups: Vec::new(),
        };

        let event = googlepixel::Event::Setting(SettingValue::AncMode(AncState::Aware));
        let expected = Change::Property { id: crate::PropertyId::from_static("anc-mode"), value: Some(Value::Choice(3)) };
        assert_eq!(convert_event(&description, event), Some(expected));

        let event = googlepixel::Event::Setting(SettingValue::Mono(true));
        let expected = Change::Property { id: crate::PropertyId::from_static("mono"), value: Some(Value::Bool(true)) };
        assert_eq!(convert_event(&description, event), Some(expected));

        // States are reported like settings.
        let event = googlepixel::Event::State(StateValue::LeftInCase(true));
        let expected = Change::Property { id: crate::PropertyId::from_static("left-in-case"), value: Some(Value::Bool(true)) };
        assert_eq!(convert_event(&description, event), Some(expected));

        let event = googlepixel::Event::State(StateValue::Volume(62.5));
        let expected = Change::Property { id: crate::PropertyId::from_static("volume"), value: Some(Value::Float(62.5)) };
        assert_eq!(convert_event(&description, event), Some(expected));

        // Settings not in the description are not reported.
        let event = googlepixel::Event::Setting(SettingValue::CaseSounds(true));
        assert_eq!(convert_event(&description, event), None);

        let event = googlepixel::Event::State(StateValue::LowLatency(true));
        assert_eq!(convert_event(&description, event), None);
    }
}
