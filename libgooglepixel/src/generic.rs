//! The buds in the generic model of the `headphones-model` crate, for
//! frontends that support devices of different vendors: their description,
//! and conversions of values, records, battery levels, and events.
//!
//! IDs and names are the ones of this crate, e.g. [`SettingId::name`].

use std::time::Duration;

use futures::stream::BoxStream;
use futures::StreamExt;

use headphones_model as generic;
use headphones_model::{
    Access, ActionInfo, Change, Choice, ChoiceName, Condition, Description, EqBandInfo, EqPresetCurve, FieldId,
    FieldInfo, FormFactor, GroupId, GroupInfo, Info, MonitorInfo, Part, Prominence, PropertyId, PropertyInfo,
    Record, Requirement, Unit, Value, ValueKind, known,
};

use maestro::pwrpc::Status;
use maestro::service::settings::{self as raw, AncState, RegularActionTarget};
use num_enum::FromPrimitive;
use tokio_util::sync::CancellationToken;

use crate::extras::{ActionId, BudFit, HeadGesture, HeadGestureKind, MonitorId, FitTest, FitVerdict};
use crate::service::Silence;
use crate::settings::{loop_mode, loop_modes, Group, InvalidValue, SettingId, SettingValue, Values};
use crate::states::{StateId, StateValue};
use crate::types::{self, Battery, ChargingState, EQ_BANDS, EQ_GAIN_RANGE, EQ_PRESETS};
use crate::{Error, Event, Model, Service};


impl Service {
    /// Description of the buds, with the settings and states they support.
    pub async fn describe(&self) -> Result<Description, Error> {
        let model = self.model().await?;

        let settings = self.supported_settings().await?;
        let states = self.supported_states().await?;

        let properties: Vec<_> = Property::supported(&settings, states).iter()
            .map(|property| property.info(model))
            .collect();

        let actions: Vec<_> = ActionId::supported(model).iter().map(ActionId::info).collect();
        let monitors: Vec<_> = MonitorId::supported(model).iter().map(MonitorId::info).collect();
        let details = details();

        // Groups used, in the order of this crate.
        let used: Vec<_> = properties.iter().map(|p| &p.info.group)
            .chain(actions.iter().map(|a| &a.info.group))
            .chain(monitors.iter().map(|m| &m.info.group))
            .chain(details.iter().map(|f| &f.info.group))
            .flatten()
            .collect();

        let groups = Group::ALL.iter()
            .filter(|group| used.iter().any(|g| *g == group.name()))
            .map(Group::info)
            .collect();

        Ok(Description {
            vendor: "Google".into(),
            model: match model {
                Model::Unknown(device_type) => generic::Model::Unknown(device_type.to_string()),
                model => generic::Model::Known(model.to_string()),
            },
            form_factor: Some(FormFactor::Earbuds),
            properties,
            actions,
            monitors,
            details,
            groups,
        })
    }

    /// Read a property.
    pub async fn read_property(&self, property: Property) -> Result<Value, Error> {
        self.read_properties(&[property]).await.pop().unwrap_or(Err(Error::NoData))
    }

    /// Read several properties, in the given order. Properties stored
    /// together, e.g. both touch and hold gestures, are read once.
    pub async fn read_properties(&self, properties: &[Property]) -> Vec<Result<Value, Error>> {
        const VOLUME: Property = Property::State(StateId::Volume);

        // The volume takes longer than the others, so read it at the same time.
        let volume = async {
            match properties.contains(&VOLUME) {
                true => Some(self.current_volume().await.map(|value| value.to_value())),
                false => None,
            }
        };

        let others: Vec<_> = properties.iter().copied().filter(|p| *p != VOLUME).collect();
        let (mut volume, others) = tokio::join!(volume, self.read_in_order(&others));
        let mut others = others.into_iter();

        properties.iter()
            .map(|property| match property {
                &VOLUME => volume.take(),
                _ => others.next(),
            })
            .map(|value| value.unwrap_or(Err(Error::NoData)))
            .collect()
    }

    /// Read several properties one after the other.
    async fn read_in_order(&self, properties: &[Property]) -> Vec<Result<Value, Error>> {
        let mut silence = Silence::default();

        let settings: Vec<_> = properties.iter()
            .filter_map(|p| if let Property::Setting(id) = p { Some(*id) } else { None })
            .collect();
        let mut settings = self.get_many_until(&settings, &mut silence).await.into_iter();

        let states: Vec<_> = properties.iter()
            .filter_map(|p| if let Property::State(id) = p { Some(*id) } else { None })
            .collect();
        let mut states = self.states_until(&states, &mut silence).await.into_iter();

        let mut gains: Option<Vec<f32>> = None;
        let mut values = Vec::with_capacity(properties.len());

        for property in properties {
            let value = match property {
                Property::Setting(_) => settings.next().unwrap_or(Err(Error::NoData)).map(|value| value.to_value()),
                Property::State(_) => states.next().unwrap_or(Err(Error::NoData)).map(|value| value.to_value()),
                Property::EqPreset | Property::CustomEq => {
                    let result = match &gains {
                        Some(gains) => Ok(gains.clone()),
                        None => silence.read(self.custom_eq()).await
                            .map(|bands| bands.into_iter().map(|band| band.gain).collect())
                            .inspect(|read| gains = Some(Clone::clone(read))),
                    };

                    result.map(|gains| match property {
                        Property::EqPreset => preset_value(&gains),
                        _ => Value::Gains(gains),
                    })
                },
            };

            values.push(value);
        }

        values
    }

    /// Change a property. The value must have the right type, but is not
    /// checked against the offered values.
    pub async fn write_property(&self, property: Property, value: &Value) -> Result<(), Error> {
        match (property, value) {
            (Property::Setting(id), value) => self.set(id.from_value(value)?).await,
            (Property::EqPreset, Value::Choice(number)) => {
                let preset = EQ_PRESETS.iter().zip(1..).find(|(_, n)| n == number);
                let (preset, _) = preset.ok_or(Error::InvalidValue)?;
                self.set_custom_eq(&preset.gains).await
            },
            (Property::CustomEq, Value::Gains(gains)) => self.set_custom_eq(gains).await,
            (Property::State(_), _) => Err(Error::Unsupported),
            _ => Err(Error::InvalidValue),
        }
    }

    /// Run an action, see [`ActionId::info`] for its parameters and result.
    pub async fn run_action(
        &self,
        id: &generic::ActionId,
        params: &Record,
        stop: CancellationToken,
    ) -> Result<Record, Error> {
        match id.parse().map_err(|_| Error::Unsupported)? {
            ActionId::TakeAudio => self.take_audio(stop).await?,
            ActionId::TakeAudioEnd => self.end_take_audio().await?,
            ActionId::EartipFitTest => {
                let sound = params.get(&known::param::SOUND) == Some(&Value::Bool(true));
                return Ok(self.test_eartip_fit(sound, stop).await?.to_record());
            },
            ActionId::EartipFitTestEnd => self.end_eartip_fit_test().await?,
            ActionId::HeadGesturesEnd => self.end_head_gestures().await?,
            ActionId::MicMuteEnd => self.end_mic_mute().await?,
        }

        Ok(Record::new())
    }

    /// Start monitoring, see [`MonitorId::info`] for the parameters and the
    /// fields of the records.
    pub async fn start_monitor(
        &self,
        id: &generic::MonitorId,
        params: &Record,
        stop: CancellationToken,
    ) -> Result<BoxStream<'static, Result<Record, Error>>, Error> {
        let records = match id.parse().map_err(|_| Error::Unsupported)? {
            MonitorId::HeadGestures => self.head_gestures(stop).await?
                .map(|gesture| gesture.map(|gesture| gesture.to_record()))
                .boxed(),
            MonitorId::MicMute => {
                let muted = params.get(&PARAM_MUTED) == Some(&Value::Bool(true));

                self.mic_mute(muted, stop).await?
                    .map(|muted| muted.map(mute_record))
                    .boxed()
            },
            MonitorId::Volume => self.volume(stop).await?
                .map(|volume| volume.map(volume_record))
                .boxed(),
        };

        Ok(records)
    }

    /// Battery levels of the buds and the case.
    pub async fn battery_levels(&self) -> Result<generic::Battery, Error> {
        Ok(self.battery().await?.into())
    }

    /// Firmware versions, serial numbers, color, and hardware details of the
    /// buds, as far as they provide them, see [`details`].
    pub async fn details(&self) -> Result<Record, Error> {
        let software = self.software_info().await?;
        let hardware = self.hardware_info().await?;

        let mut details = Record::new();
        let mut text = |id: FieldId, text: String| {
            if !text.is_empty() {
                details.set(id, Value::Text(text));
            }
        };

        if let Some(firmware) = software.firmware {
            let parts = [(Part::Left, firmware.left), (Part::Right, firmware.right), (Part::Case, firmware.case)];
            for (part, version) in parts {
                if let Some(version) = version {
                    text(known::detail::firmware(part), version.version_string);
                }
            }
        }

        if let Some(serials) = hardware.serial_number {
            let parts = [(Part::Left, serials.left), (Part::Right, serials.right), (Part::Case, serials.case)];
            for (part, serial) in parts {
                text(known::detail::serial_number(part), serial);
            }
        }

        if let Some(sku) = hardware.sku {
            if let Some(color) = types::color_name(Model::from_device_type(hardware.device_type), sku) {
                text(known::detail::COLOR, color.into());
            }
            text(DETAIL_SKU, sku.to_string());
        }

        let versions = [(DETAIL_HARDWARE_BUDS, hardware.bud_version), (DETAIL_HARDWARE_CASE, hardware.case_version)];
        for (id, version) in versions {
            if let Some(name) = version.and_then(types::hardware_version_name) {
                text(id, name);
            }
        }

        Ok(details)
    }
}


/// Field of [`Service::details`] with the SKU of the buds, which stands for
/// their color, see [`types::color_name`].
pub const DETAIL_SKU: FieldId = FieldId::from_static("sku");

/// Field of [`Service::details`] with the hardware version of the buds.
pub const DETAIL_HARDWARE_BUDS: FieldId = FieldId::from_static("hardware-version-buds");

/// Field of [`Service::details`] with the hardware version of the case.
pub const DETAIL_HARDWARE_CASE: FieldId = FieldId::from_static("hardware-version-case");

/// Fields of [`Service::details`].
pub fn details() -> Vec<FieldInfo> {
    use known::detail::{color_info, firmware_info, serial_number_info};

    let parts = [Part::Left, Part::Right, Part::Case];

    parts.into_iter().map(firmware_info)
        .chain(parts.into_iter().map(serial_number_info))
        .chain([color_info()])
        .chain([
            (DETAIL_SKU, "SKU"),
            (DETAIL_HARDWARE_BUDS, "Hardware version (buds)"),
            (DETAIL_HARDWARE_CASE, "Hardware version (case)"),
        ].map(|(id, label)| known::detail::text(id, Info::new(label).group(Group::Hardware.id()))))
        .collect()
}


/// Errors classified for frontends, e.g. whether the connection has been
/// lost, see [`Error::is_connection_lost`].
impl From<Error> for generic::Error {
    fn from(err: Error) -> Self {
        match err {
            Error::Unsupported => Self::Unsupported,
            Error::Unavailable | Error::NoChannel(_) => Self::Unavailable,
            Error::InvalidValue => Self::InvalidValue,
            Error::Cancelled => Self::Cancelled,
            Error::NoResponse => Self::NoResponse,
            Error::Rpc(ref rpc) => match rpc.code() {
                _ if err.is_connection_lost() => Self::connection_lost(err),
                Status::DeadlineExceeded => Self::NoResponse,
                Status::Unavailable => Self::Unavailable,
                Status::Cancelled | Status::Internal | Status::DataLoss | Status::Ok => Self::backend(err),
                _ => Self::rejected(err),
            },
            Error::NotSwitched => Self::rejected(err),
            Error::NoData | Error::Ended => Self::backend(err),
        }
    }
}


impl Group {
    /// ID of this group, one of the well-known groups.
    pub fn id(&self) -> GroupId {
        match self {
            Self::Source => known::group::SOURCE,
            Self::Sound => known::group::SOUND,
            Self::NoiseControl => known::group::NOISE_CONTROL,
            Self::Equalizer => known::group::EQUALIZER,
            Self::TouchControls => known::group::TOUCH_CONTROLS,
            Self::Calls => known::group::CALLS,
            Self::Hearing => known::group::HEARING,
            Self::Wearing => known::group::WEARING,
            Self::Case => known::group::CASE,
            Self::Device => known::group::DEVICE,
            Self::Firmware => known::group::FIRMWARE,
            Self::SerialNumbers => known::group::SERIAL_NUMBERS,
            Self::Hardware => known::group::HARDWARE,
        }
    }

    pub fn info(&self) -> GroupInfo {
        GroupInfo { id: self.id(), label: self.label().into(), description: None }
    }
}


/// Property of the buds in the generic model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Property {
    Setting(SettingId),
    State(StateId),

    /// Preset of the EQ, see [`EQ_PRESETS`]. The buds only store gains, so
    /// this is the preset with the gains of the custom EQ.
    EqPreset,

    /// Gains of the custom EQ, see [`Service::custom_eq`].
    CustomEq,
}

/// Choice of [`Property::EqPreset`] for gains that are not those of a preset.
/// Presets are numbered from one.
const PRESET_CUSTOM: u32 = 0;

impl Property {
    /// Properties for the given supported settings and states, in the order
    /// to show them.
    pub fn supported(settings: &[SettingId], states: &[StateId]) -> Vec<Property> {
        states.iter().copied().map(Property::State)
            .chain([Property::EqPreset, Property::CustomEq])
            .chain(settings.iter().copied().map(Property::Setting))
            .collect()
    }

    /// The property with the given ID.
    pub fn from_id(id: &str) -> Option<Property> {
        Property::supported(&SettingId::ALL, &StateId::ALL).into_iter().find(|property| property.id() == id)
    }

    /// ID of this property, a well-known one where it applies.
    pub fn id(&self) -> PropertyId {
        match self {
            Self::Setting(id) => id.id(),
            Self::State(id) => id.id(),
            Self::EqPreset => known::property::EQ_PRESET,
            Self::CustomEq => known::property::CUSTOM_EQ,
        }
    }

    /// Description of this property on the given model.
    pub fn info(&self, model: Model) -> PropertyInfo {
        let info = |label: &str, description: &str| {
            Info::new(label)
                .description(description)
                .group(Group::Equalizer.id())
                .prominence(Prominence::Main)
        };

        // Both are derived from the same gains, whose changes are reported.
        let access = Access::SETTING.notify(true);

        match self {
            Self::Setting(id) => id.info(model),
            Self::State(id) => id.info(),
            Self::EqPreset => {
                let custom = Choice {
                    number: PRESET_CUSTOM,
                    name: known::choice::CUSTOM,
                    label: "Custom".into(),
                    description: Some("Other gains, set via the custom EQ.".into()),
                    read_only: true,
                };

                let presets = EQ_PRESETS.iter().zip(1..)
                    .map(|(preset, number)| Choice {
                        number,
                        name: ChoiceName::from_static(preset.name),
                        label: preset.label.into(),
                        description: None,
                        read_only: false,
                    })
                    .chain([custom])
                    .collect();

                PropertyInfo {
                    affects: vec![Self::CustomEq.id()],
                    ..PropertyInfo::new(
                        self.id(),
                        info("EQ preset", "Sound profile. Replaces the gains of the custom EQ."),
                        ValueKind::Choice(presets),
                        access,
                    )
                }
            },
            Self::CustomEq => PropertyInfo {
                affects: vec![Self::EqPreset.id()],
                ..PropertyInfo::new(
                    self.id(),
                    info("Custom EQ", "Gains of the EQ."),
                    ValueKind::Gains {
                        bands: EQ_BANDS.iter()
                            .map(|name| EqBandInfo { label: (*name).into(), frequency: None })
                            .collect(),
                        min: *EQ_GAIN_RANGE.start(),
                        max: *EQ_GAIN_RANGE.end(),
                        step: None,
                        presets: EQ_PRESETS.iter()
                            .map(|preset| EqPresetCurve {
                                preset: ChoiceName::from_static(preset.name),
                                gains: preset.gains.to_vec(),
                            })
                            .collect(),
                    },
                    access,
                )
            },
        }
    }
}

/// Value of [`Property::EqPreset`] for the given gains.
fn preset_value(gains: &[f32]) -> Value {
    let number = EQ_PRESETS.iter().zip(1..)
        .find(|(preset, _)| preset.matches(gains))
        .map_or(PRESET_CUSTOM, |(_, number)| number);

    Value::Choice(number)
}


impl SettingId {
    /// ID of this setting, a well-known one where it applies.
    pub fn id(&self) -> PropertyId {
        match self {
            Self::AncMode => known::property::ANC_MODE,
            id => PropertyId::from_static(id.name()),
        }
    }

    /// Description of this setting on the given model.
    pub fn info(&self, model: Model) -> PropertyInfo {
        let info = Info {
            part: match self {
                Self::HoldLeft => Some(Part::Left),
                Self::HoldRight => Some(Part::Right),
                _ => None,
            },
            prominence: match self {
                Self::AncMode => Prominence::Main,
                Self::BedtimeModeActive => Prominence::Detail,
                id if id.is_internal() => Prominence::Internal,
                _ => Prominence::Normal,
            },
            relevant_when: self.relevant_when(),
            ..Info::new(self.label()).description(self.description()).group(self.group().id())
        };

        PropertyInfo {
            writable_when: self.writable_when(model),
            ..PropertyInfo::new(self.id(), info, self.kind(model), Access::SETTING.notify(self.notifies()))
        }
    }

    /// Condition under which this setting is of any use.
    fn relevant_when(&self) -> Option<Condition> {
        let is = |value: SettingValue| Condition::is(value.id().id(), value.to_value());
        let gestures = is(SettingValue::Gestures(true));

        match self {
            Self::HoldLeft | Self::HoldRight => Some(gestures),
            // Used by touch and hold, if either side switches the mode.
            Self::AncGestureLoop => Some(Condition::All(vec![
                gestures,
                Condition::Any(vec![
                    is(SettingValue::HoldLeft(RegularActionTarget::AncControl)),
                    is(SettingValue::HoldRight(RegularActionTarget::AncControl)),
                ]),
            ])),
            _ => None,
        }
    }

    /// Type of the values of this setting and the values offered on the
    /// given model, see [`SettingId::values`].
    pub fn kind(&self, model: Model) -> ValueKind {
        let choices = |values: &[SettingValue]| values.iter().filter_map(choice).collect();

        // While no bud is worn, the buds report a mode of their own, and
        // refuse to change it. Without in-ear detection, they take buds as
        // worn.
        if let (Self::AncMode, Values::List(values)) = (self, self.values(model)) {
            let mut choices: Vec<_> = choices(values);
            choices.push(Choice {
                number: ANC_INACTIVE,
                name: ChoiceName::from_static("inactive"),
                label: "Inactive".into(),
                description: Some("No bud is worn, as detected with in-ear detection on.".into()),
                read_only: true,
            });
            return ValueKind::Choice(choices);
        }

        match self.values(model) {
            Values::Bool => ValueKind::Switch,
            Values::Range(range) => ValueKind::Int {
                min: Some((*range.start()).into()),
                max: Some((*range.end()).into()),
                unit: None,
            },
            Values::List(values) => ValueKind::Choice(choices(values)),
            Values::Flags { values, min } => ValueKind::Flags { choices: choices(values), min: min as u32 },
        }
    }

    /// Value of this setting from a generic value, inverse of
    /// [`SettingValue::to_value`]. Does not check whether it is offered.
    pub fn from_value(&self, value: &Value) -> Result<SettingValue, InvalidValue> {
        let value = match (self, value) {
            (Self::AncMode, Value::Choice(n)) => SettingValue::AncMode(anc_state(*n)),
            (Self::AncGestureLoop, Value::Flags(numbers)) => {
                let mut modes = raw::AncrGestureLoop { active: false, off: false, aware: false, adaptive: false };

                for n in numbers {
                    *loop_mode(&mut modes, anc_state(*n)).ok_or(InvalidValue)? = true;
                }

                SettingValue::AncGestureLoop(modes)
            },
            (Self::HoldLeft, Value::Choice(n)) => SettingValue::HoldLeft(action(*n)),
            (Self::HoldRight, Value::Choice(n)) => SettingValue::HoldRight(action(*n)),
            (Self::Balance, Value::Int(v)) => SettingValue::Balance(i32::try_from(*v).map_err(|_| InvalidValue)?),
            (id, Value::Bool(on)) => id.with_bool(*on).ok_or(InvalidValue)?,
            _ => return Err(InvalidValue),
        };

        Ok(value)
    }
}

impl SettingValue {
    /// The value in the generic model. Choices are numbered by the value
    /// sent to the buds.
    pub fn to_value(&self) -> Value {
        match *self {
            Self::AncMode(state) => Value::Choice(i32::from(state) as u32),
            Self::AncGestureLoop(x) => Value::Flags(loop_modes(&x).map(|mode| i32::from(mode) as u32).collect()),
            Self::HoldLeft(action) | Self::HoldRight(action) => Value::Choice(i32::from(action) as u32),
            Self::Balance(value) => Value::Int(value.into()),
            Self::Gestures(on)
            | Self::HeadGestures(on)
            | Self::TapToMute(on)
            | Self::WearDetection(on)
            | Self::Multipoint(on)
            | Self::VolumeEq(on)
            | Self::Mono(on)
            | Self::SpeechDetection(on)
            | Self::CaseSounds(on)
            | Self::BudReturnSound(on)
            | Self::VolumeExposureNotifications(on)
            | Self::AutoOta(on)
            | Self::Diagnostics(on)
            | Self::BedtimeMode(on)
            | Self::BedtimeModeActive(on)
            | Self::LiveTranslateAnc(on)
            | Self::OobeMode(on)
            | Self::OobeIsFinished(on) => Value::Bool(on),
        }
    }
}

/// Choice for an offered value, e.g. an ANC mode, also for the modes of the
/// ANC gesture loop. Values without a valid name are left out.
fn choice(value: &SettingValue) -> Option<Choice> {
    let Value::Choice(number) = value.to_value() else {
        return None;
    };

    // The buds call some modes differently.
    let name = match value {
        SettingValue::AncMode(AncState::Off) => known::choice::OFF,
        SettingValue::AncMode(AncState::Active) => known::choice::ANC,
        SettingValue::AncMode(AncState::Aware) => known::choice::TRANSPARENCY,
        SettingValue::AncMode(AncState::Adaptive) => known::choice::ADAPTIVE,
        value => ChoiceName::new(value.to_string()).ok()?,
    };

    Some(Choice {
        number,
        name,
        label: value.label(),
        description: value.description().map(Into::into),
        read_only: false,
    })
}

/// Number of the noise control mode the buds report while no bud is worn.
const ANC_INACTIVE: u32 = 0;

impl SettingId {
    /// Condition under which this setting can be changed on the given model.
    fn writable_when(&self, model: Model) -> Option<Requirement> {
        let Values::List(modes) = self.values(model) else {
            return None;
        };

        match self {
            Self::AncMode => Some(Requirement {
                condition: Condition::Is {
                    property: self.id(),
                    values: modes.iter().map(SettingValue::to_value).collect(),
                },
                reason: "Requires a bud to be worn.".into(),
            }),
            _ => None,
        }
    }
}

fn anc_state(number: u32) -> AncState {
    AncState::from_primitive(number as i32)
}

fn action(number: u32) -> RegularActionTarget {
    RegularActionTarget::from_primitive(number as i32)
}


impl StateId {
    /// ID of this state, a well-known one where it applies.
    pub fn id(&self) -> PropertyId {
        match self {
            Self::LowLatency => known::property::LOW_LATENCY,
            Self::OtherDevicePlaying => known::property::OTHER_DEVICE_PLAYING,
            id => PropertyId::from_static(id.name()),
        }
    }

    /// Description of this state.
    pub fn info(&self) -> PropertyInfo {
        let info = Info {
            part: self.is_left().map(|left| if left { Part::Left } else { Part::Right }),
            prominence: self.prominence(),
            ..Info::new(self.label()).description(self.description()).group(self.group().id())
        };

        PropertyInfo::new(self.id(), info, self.kind(), Access::STATE.notify(self.notifies()))
    }

    /// How prominently to show this state.
    fn prominence(&self) -> Prominence {
        match self {
            Self::OtherDevicePlaying | Self::LeftDailyExposure | Self::RightDailyExposure => Prominence::Main,
            Self::LeftWeeklyExposure | Self::RightWeeklyExposure => Prominence::Normal,
            Self::LeftInCase | Self::RightInCase | Self::LowLatency | Self::Volume => Prominence::Detail,
            // The exposure shows it relative to the recommended limit.
            Self::LeftDailyDose | Self::LeftWeeklyDose | Self::RightDailyDose | Self::RightWeeklyDose => {
                Prominence::Internal
            },
        }
    }

    /// Type of the values of this state.
    pub fn kind(&self) -> ValueKind {
        let number = |min, unit| ValueKind::Float { min, max: None, step: None, unit: Some(unit) };

        match self {
            Self::LeftInCase | Self::RightInCase | Self::OtherDevicePlaying => ValueKind::Bool,
            Self::LowLatency => ValueKind::Switch,
            Self::Volume => number(None, Unit::Decibel),
            Self::LeftDailyExposure
            | Self::LeftWeeklyExposure
            | Self::RightDailyExposure
            | Self::RightWeeklyExposure => number(Some(0.0), Unit::Percent),
            Self::LeftDailyDose
            | Self::LeftWeeklyDose
            | Self::RightDailyDose
            | Self::RightWeeklyDose => number(Some(0.0), Unit::PascalSquaredHours),
        }
    }
}

impl StateValue {
    /// The value in the generic model.
    pub fn to_value(&self) -> Value {
        match *self {
            Self::LeftInCase(on) | Self::RightInCase(on) | Self::LowLatency(on) | Self::OtherDevicePlaying(on) => {
                Value::Bool(on)
            },
            Self::Volume(x)
            | Self::LeftDailyExposure(x)
            | Self::LeftWeeklyExposure(x)
            | Self::RightDailyExposure(x)
            | Self::RightWeeklyExposure(x)
            | Self::LeftDailyDose(x)
            | Self::LeftWeeklyDose(x)
            | Self::RightDailyDose(x)
            | Self::RightWeeklyDose(x) => Value::Float(x.into()),
        }
    }
}


impl From<Battery> for generic::Battery {
    fn from(battery: Battery) -> Self {
        let level = |part, level: Option<types::BatteryLevel>| generic::BatteryLevel {
            part,
            percent: level.map(|l| l.percent),
            charging: level.and_then(|l| match l.charging {
                ChargingState::NotCharging => Some(generic::ChargingState::NotCharging),
                ChargingState::Charging => Some(generic::ChargingState::Charging),
                ChargingState::ChargingWireless => Some(generic::ChargingState::ChargingWirelessly),
                ChargingState::Unknown => None,
            }),
            remaining: None,
        };

        let levels = vec![
            level(Part::Left, battery.left),
            level(Part::Right, battery.right),
            level(Part::Case, battery.case),
        ];

        Self { levels }
    }
}


impl Event {
    /// The event as changes in the generic model.
    pub fn to_changes(&self) -> Vec<Change> {
        let property = |id, value| Change::Property { id, value };

        let change = match self {
            Self::Setting(value) => property(value.id().id(), Some(value.to_value())),
            Self::State(value) => property(value.id().id(), Some(value.to_value())),
            Self::StateUnknown(id) => property(id.id(), None),
            Self::Battery(battery) => Change::Battery((*battery).into()),
            Self::Missed => Change::Missed,
            Self::CustomEq(gains) => return vec![
                property(Property::CustomEq.id(), Some(Value::Gains(gains.to_vec()))),
                property(Property::EqPreset.id(), Some(preset_value(gains))),
            ],
        };

        vec![change]
    }
}


/// Parameter of monitoring the mute state: the state to start with.
pub const PARAM_MUTED: FieldId = FieldId::from_static("muted");

impl ActionId {
    /// ID of this action, a well-known one where it applies.
    pub fn id(&self) -> generic::ActionId {
        match self {
            Self::TakeAudio => known::action::TAKE_AUDIO,
            Self::EartipFitTest => known::action::EARTIP_FIT_TEST,
            id => generic::ActionId::from_static(id.name()),
        }
    }

    /// Description of this action, with its parameters and result.
    pub fn info(&self) -> ActionInfo {
        let (params, result) = match self {
            Self::EartipFitTest => {
                let params = vec![FieldInfo {
                    default: Some(Value::Bool(true)),
                    info: Info::new("Play test sound").description(
                        "Play a bass-heavy sound on the default audio output for the duration of the test. \
                         Otherwise, other audio needs to be played.",
                    ),
                    ..FieldInfo::new(known::param::SOUND, "", ValueKind::Switch)
                }];

                let result = [FIT_LEFT, FIT_RIGHT].iter().map(FitFields::info).collect();

                (params, result)
            },
            _ => (Vec::new(), Vec::new()),
        };

        ActionInfo {
            id: self.id(),
            info: Info {
                prominence: match self {
                    Self::TakeAudio => Prominence::Main,
                    Self::EartipFitTest => Prominence::Normal,
                    Self::TakeAudioEnd | Self::EartipFitTestEnd | Self::HeadGesturesEnd | Self::MicMuteEnd => {
                        Prominence::Internal
                    },
                },
                relevant_when: match self {
                    Self::TakeAudio => Some(Condition::is(StateId::OtherDevicePlaying.id(), Value::Bool(true))),
                    _ => None,
                },
                ..Info::new(self.label()).description(self.description()).group(self.group().id())
            },
            params,
            result,
            duration: match self {
                Self::EartipFitTest => Some(Duration::from_secs(40)),
                _ => None,
            },
            recovery: self.recovery().map(|id| id.id()),
        }
    }
}

impl MonitorId {
    pub fn id(&self) -> generic::MonitorId {
        generic::MonitorId::from_static(self.name())
    }

    /// Description of this monitor, with its parameters and the fields of
    /// its records.
    pub fn info(&self) -> MonitorInfo {
        let (params, fields) = match self {
            Self::HeadGestures => {
                let gestures = HeadGestureKind::ALL.iter()
                    .map(|kind| Choice {
                        number: kind.to_number() as u32,
                        name: ChoiceName::from_static(kind.name()),
                        label: kind.label().into(),
                        description: None,
                        read_only: false,
                    })
                    .collect();

                let count = ValueKind::Int { min: Some(0), max: Some(u32::MAX.into()), unit: None };

                let fields = vec![
                    field("gesture", "Gesture", ValueKind::Choice(gestures)),
                    described_field(
                        "count",
                        "Count",
                        "Number of consecutive movements, where a full nod or shake counts as two.",
                        count,
                    ),
                ];

                (Vec::new(), fields)
            },
            Self::MicMute => {
                let params = vec![FieldInfo {
                    default: Some(Value::Bool(false)),
                    info: Info::new("Muted").description(
                        "State to start with if the buds do not know it, e.g. the last reported one when \
                         starting again after the connection has been lost.",
                    ),
                    ..FieldInfo::new(PARAM_MUTED, "", ValueKind::Bool)
                }];

                (params, vec![field("muted", "Muted", ValueKind::Bool)])
            },
            Self::Volume => {
                let volume = ValueKind::Float { min: None, max: None, step: None, unit: Some(Unit::Decibel) };

                (Vec::new(), vec![described_field("volume", "Volume", "Missing while nothing is played.", volume)])
            },
        };

        MonitorInfo {
            id: self.id(),
            info: Info::new(self.label())
                .description(self.description())
                .group(self.group().id())
                .prominence(Prominence::Detail),
            params,
            fields,
            recovery: self.recovery().map(|id| id.id()),
        }
    }
}

fn field(id: &'static str, label: impl Into<String>, kind: ValueKind) -> FieldInfo {
    FieldInfo::new(FieldId::from_static(id), label, kind)
}

fn described_field(id: &'static str, label: &str, description: &str, kind: ValueKind) -> FieldInfo {
    FieldInfo { info: Info::new(label).description(description), ..field(id, label, kind) }
}


/// ID and label of the results of the eartip fit test for a bud.
struct FitFields {
    id: &'static str,
    label: &'static str,
}

const FIT_LEFT: FitFields = FitFields { id: "left", label: "Left bud" };
const FIT_RIGHT: FitFields = FitFields { id: "right", label: "Right bud" };

impl FitFields {
    /// Description of the results for the bud, as record.
    fn info(&self) -> FieldInfo {
        let verdicts = FitVerdict::ALL.iter()
            .enumerate()
            .map(|(i, verdict)| Choice {
                number: i as u32,
                name: ChoiceName::from_static(verdict.name()),
                label: verdict.label().into(),
                description: Some(verdict.description().into()),
                read_only: false,
            })
            .collect();

        let score = ValueKind::Float { min: Some(0.0), max: None, step: None, unit: None };

        let fields = vec![
            field("seal", "Seal", ValueKind::Choice(verdicts)),
            described_field("fit", "Fit score", "A fit score between 80 and 200 is good.", score.clone()),
            described_field("noise", "Noise score", "A noise score of up to 40 is good.", score),
        ];

        FieldInfo::record(FieldId::from_static(self.id), self.label, fields)
    }

    /// Add the results for the bud to the record.
    fn push(&self, record: &mut Record, fit: &BudFit) {
        let verdict = FitVerdict::ALL.iter().position(|v| *v == fit.verdict).unwrap_or_default();
        let mut bud = Record::new().with(FieldId::from_static("seal"), Value::Choice(verdict as u32));

        if let Some(score) = fit.fit {
            bud.set(FieldId::from_static("fit"), Value::Float(score.into()));
        }
        if let Some(noise) = fit.noise {
            bud.set(FieldId::from_static("noise"), Value::Float(noise.into()));
        }

        record.set(FieldId::from_static(self.id), Value::Record(bud));
    }
}

impl FitTest {
    /// Result of the eartip fit test as record, see [`ActionId::info`].
    pub fn to_record(&self) -> Record {
        let mut record = Record::new();
        FIT_LEFT.push(&mut record, &self.left);
        FIT_RIGHT.push(&mut record, &self.right);
        record
    }
}

impl HeadGesture {
    /// The gesture as record, see [`MonitorId::info`].
    pub fn to_record(&self) -> Record {
        let mut record = Record::new()
            .with(FieldId::from_static("gesture"), Value::Choice(self.kind.to_number() as u32));

        if let Some(count) = self.count {
            record.set(FieldId::from_static("count"), Value::Int(count.into()));
        }

        record
    }
}

/// Mute state as record of the mute monitor, see [`MonitorId::info`].
pub fn mute_record(muted: bool) -> Record {
    Record::new().with(FieldId::from_static("muted"), Value::Bool(muted))
}

/// Volume as record of the volume monitor, see [`MonitorId::info`], without
/// value while nothing is played.
pub fn volume_record(volume: Option<f32>) -> Record {
    let mut record = Record::new();

    if let Some(volume) = volume {
        record.set(FieldId::from_static("volume"), Value::Float(volume.into()));
    }

    record
}


#[cfg(test)]
mod test {
    use super::*;

    const MODELS: [Model; 3] = [Model::PixelBudsPro, Model::PixelBudsPro2, Model::Unknown(0)];

    #[test]
    fn test_ids() {
        // IDs are the names of this crate, and valid.
        for group in Group::ALL {
            assert_eq!(group.id(), group.name());
        }

        for id in SettingId::ALL {
            assert!(PropertyId::new(id.name()).is_ok(), "{id}");
            assert_eq!(id.id(), id.name());
        }

        for id in StateId::ALL {
            assert!(PropertyId::new(id.name()).is_ok(), "{id}");
            assert_eq!(id.id(), id.name());
        }

        for id in ActionId::ALL {
            assert!(generic::ActionId::new(id.name()).is_ok(), "{id}");
        }

        for id in MonitorId::ALL {
            assert!(generic::MonitorId::new(id.name()).is_ok(), "{id}");
        }
    }

    #[test]
    fn test_descriptions() {
        // Detail fields are unique.
        let fields = details();
        for (i, field) in fields.iter().enumerate() {
            assert!(!fields[..i].iter().any(|f| f.id == field.id), "{}", field.id);
        }

        for model in MODELS {
            for id in SettingId::ALL {
                let info = id.info(model);

                // All offered values have valid names.
                let writable = |choices: &[Choice]| choices.iter().filter(|c| !c.read_only).count();
                let count = match (id.values(model), &info.kind) {
                    (Values::List(values), ValueKind::Choice(choices)) => Some((values.len(), writable(choices))),
                    (Values::Flags { values, .. }, ValueKind::Flags { choices, .. }) => Some((values.len(), writable(choices))),
                    _ => None,
                };

                if let Some((values, choices)) = count {
                    assert_eq!(values, choices, "{id}");
                }
            }

            for id in StateId::supported(model) {
                id.info();
            }

            for id in ActionId::supported(model) {
                id.info();
            }

            for id in MonitorId::supported(model) {
                id.info();
            }
        }
    }

    #[test]
    fn test_anc_inactive() {
        let info = SettingId::AncMode.info(Model::PixelBudsPro2);
        let inactive = Value::Choice(ANC_INACTIVE);

        // Reported while no bud is worn, but cannot be set.
        assert_eq!(info.kind.choice_named("inactive").map(|c| c.read_only), Some(true));
        assert!(info.kind.contains(&inactive) && !info.kind.accepts(&inactive));
        assert_eq!(info.format(&SettingValue::AncMode(AncState::Unknown(0)).to_value()), "inactive");

        // The mode cannot be changed then.
        assert_eq!(info.blocked_by(&|_| Some(inactive.clone()), None), Some("Requires a bud to be worn."));
        assert_eq!(info.blocked_by(&|_| Some(SettingValue::AncMode(AncState::Aware).to_value()), None), None);

        // It is not one of the modes the gesture switches between.
        let modes = SettingId::AncGestureLoop.kind(Model::PixelBudsPro2);
        assert!(modes.choice_named("inactive").is_none());
        assert!(SettingId::AncGestureLoop.info(Model::PixelBudsPro2).writable_when.is_none());
    }

    #[test]
    fn test_values() {
        // Offered values round-trip, and are offered in the generic model.
        for id in SettingId::ALL {
            let kind = id.kind(Model::PixelBudsPro2);

            let values = match id.values(Model::PixelBudsPro2) {
                Values::Bool => vec![id.with_bool(false).unwrap(), id.with_bool(true).unwrap()],
                Values::Range(range) => vec![SettingValue::Balance(*range.start()), SettingValue::Balance(*range.end())],
                Values::List(values) => values.to_vec(),
                Values::Flags { .. } => vec![id.from_value(&kind.parse("off,adaptive").unwrap()).unwrap()],
            };

            for value in values {
                let generic = value.to_value();
                assert!(kind.contains(&generic), "{value:?}");
                assert_eq!(id.from_value(&generic), Ok(value));
            }
        }

        // Values are parsed by their names.
        let kind = SettingId::AncMode.kind(Model::PixelBudsPro2);
        let value = SettingId::AncMode.from_value(&kind.parse("transparency").unwrap());
        assert_eq!(value, Ok(SettingValue::AncMode(AncState::Aware)));

        let kind = SettingId::HoldLeft.kind(Model::PixelBudsPro2);
        let value = SettingId::HoldLeft.from_value(&kind.parse("assistant").unwrap());
        assert_eq!(value, Ok(SettingValue::HoldLeft(RegularActionTarget::AssistantQuery)));

        // The ANC gesture loop has the modes in the order of the buds.
        let modes = raw::AncrGestureLoop { active: true, off: true, aware: false, adaptive: false };
        let value = SettingId::AncGestureLoop.from_value(&Value::Flags(vec![2, 1]));
        assert_eq!(value, Ok(SettingValue::AncGestureLoop(modes)));
        assert_eq!(SettingValue::AncGestureLoop(modes).to_value(), Value::Flags(vec![1, 2]));
        assert_eq!(SettingId::AncGestureLoop.from_value(&Value::Flags(vec![5])), Err(InvalidValue));

        // Values of the wrong type are rejected.
        assert_eq!(SettingId::Mono.from_value(&Value::Int(1)), Err(InvalidValue));
        assert_eq!(SettingId::AncMode.from_value(&Value::Bool(true)), Err(InvalidValue));
    }

    #[test]
    fn test_changes() {
        let event = Event::Setting(SettingValue::AncMode(AncState::Aware));
        let expected = Change::Property { id: PropertyId::from_static("anc-mode"), value: Some(Value::Choice(3)) };
        assert_eq!(event.to_changes(), [expected]);

        let event = Event::State(StateValue::Volume(62.5));
        let expected = Change::Property { id: PropertyId::from_static("volume"), value: Some(Value::Float(62.5)) };
        assert_eq!(event.to_changes(), [expected]);
    }

    #[test]
    fn test_eq() {
        let preset = Property::EqPreset.info(Model::PixelBudsPro2);
        let custom = Property::CustomEq.info(Model::PixelBudsPro2);

        for known in EQ_PRESETS {
            let value = preset_value(&known.gains);
            assert!(preset.kind.accepts(&value) && preset.format(&value) == known.name);
            assert!(custom.kind.accepts(&Value::Gains(known.gains.to_vec())));
        }

        let ValueKind::Gains { presets, .. } = &custom.kind else { panic!() };
        assert_eq!(presets.len(), EQ_PRESETS.len());
        assert!(presets.iter().all(|curve| preset.kind.choice_named(&curve.preset).is_some()));

        // Other gains are reported as custom, which cannot be selected.
        let gains = [1.5, 0.0, 0.0, 0.0, -3.0];
        let value = preset_value(&gains);
        assert_eq!(preset.format(&value), known::choice::CUSTOM.as_str());
        assert!(preset.kind.contains(&value) && !preset.kind.accepts(&value));

        let expected = [
            Change::Property { id: custom.id, value: Some(Value::Gains(gains.to_vec())) },
            Change::Property { id: preset.id, value: Some(value) },
        ];
        assert_eq!(Event::CustomEq(gains).to_changes(), expected);
    }

    #[test]
    fn test_relevant() {
        use RegularActionTarget as A;

        let is_relevant = |id: SettingId, gestures, left, right| {
            let values = [SettingValue::Gestures(gestures), SettingValue::HoldLeft(left), SettingValue::HoldRight(right)];
            let current = |id: &PropertyId| values.iter().find(|v| v.id().id() == *id).map(SettingValue::to_value);
            id.info(Model::PixelBudsPro2).info.is_relevant(&current, None)
        };

        // The modes to switch between matter if either side switches them.
        assert!(is_relevant(SettingId::AncGestureLoop, true, A::AssistantQuery, A::AncControl));
        assert!(is_relevant(SettingId::AncGestureLoop, true, A::AncControl, A::AssistantQuery));
        assert!(!is_relevant(SettingId::AncGestureLoop, true, A::AssistantQuery, A::AssistantQuery));
        assert!(!is_relevant(SettingId::AncGestureLoop, false, A::AncControl, A::AncControl));
        assert!(!is_relevant(SettingId::HoldLeft, false, A::AncControl, A::AncControl));
    }

    /// What frontends show, by prominence and group.
    #[test]
    fn test_layout() {
        let model = Model::PixelBudsPro2;

        let properties = Property::supported(SettingId::supported(model).unwrap(), StateId::supported(model));
        for (i, property) in properties.iter().enumerate() {
            assert!(!properties[..i].iter().any(|p| p.id() == property.id()), "{}", property.id());
            assert_eq!(Property::from_id(&property.id()), Some(*property));
        }

        let infos: Vec<_> = properties.iter().map(|p| p.info(model).info)
            .chain(ActionId::supported(model).iter().map(|a| a.info().info))
            .collect();

        // Everything has a group.
        assert!(infos.iter().all(|info| info.group.is_some()));

        let check = |prominence: Prominence, expected: &[(&str, &[&str])]| {
            let actual: Vec<_> = Group::ALL.iter()
                .map(|group| {
                    let labels = infos.iter()
                        .filter(|info| info.group == Some(group.id()) && info.prominence == prominence)
                        .map(Info::title)
                        .collect::<Vec<_>>();
                    (group.label().to_string(), labels)
                })
                .filter(|(_, labels)| !labels.is_empty())
                .collect();

            let expected: Vec<_> = expected.iter()
                .map(|(group, labels)| (group.to_string(), labels.iter().map(ToString::to_string).collect::<Vec<_>>()))
                .collect();

            assert_eq!(actual, expected);
        };

        check(Prominence::Main, &[
            ("Audio source", &["Other device playing", "Switch audio to this device"]),
            ("Noise control", &["Noise control"]),
            ("Equalizer", &["EQ preset", "Custom EQ"]),
            ("Volume exposure", &["Last 24 hours (left bud)", "Last 24 hours (right bud)"]),
        ]);

        check(Prominence::Normal, &[
            ("Sound", &["Volume EQ", "Mono", "Balance"]),
            ("Noise control", &["Conversation detection", "Noise cancelling for live translation"]),
            ("Touch controls", &[
                "Touch controls", "Touch and hold (left bud)", "Touch and hold (right bud)",
                "Noise control modes to switch between",
            ]),
            ("Calls", &["Head gestures", "Tap to mute"]),
            ("Volume exposure", &[
                "Last 7 days (left bud)", "Last 7 days (right bud)", "Volume exposure notifications",
            ]),
            ("Fit", &["In-ear detection", "Eartip fit test"]),
            ("Case", &["Case sounds", "Bud return sound"]),
            ("Other", &["Multipoint", "Bedtime mode", "Diagnostics"]),
        ]);
    }

    #[test]
    fn test_records() {
        // The volume is missing while nothing is played.
        let info = MonitorId::Volume.info();
        let record = volume_record(Some(62.5));
        assert_eq!(record.get(&FieldId::from_static("volume")), Some(&Value::Float(62.5)));
        assert!(info.fields.iter().all(|f| record.get(&f.id).is_none_or(|v| f.kind.contains(v))));
        assert!(volume_record(None).is_empty());

        let seal = BudFit { verdict: FitVerdict::Good, fit: Some(100.0), noise: None };
        let test = FitTest { left: seal, right: BudFit { verdict: FitVerdict::NoResult, fit: None, noise: None } };

        let record = test.to_record();
        let Some(Value::Record(left)) = record.get(&FieldId::from_static("left")) else {
            panic!("results of the left bud are a record");
        };

        assert_eq!(left.get(&FieldId::from_static("seal")), Some(&Value::Choice(0)));
        assert_eq!(left.get(&FieldId::from_static("fit")), Some(&Value::Float(100.0)));
        assert_eq!(left.get(&FieldId::from_static("noise")), None);

        // All fields are described.
        let info = ActionId::EartipFitTest.info();
        for (id, value) in record.iter() {
            let field = info.result.iter().find(|f| f.id == *id).unwrap();
            assert!(field.kind.contains(value), "{id}");
        }
    }
}
