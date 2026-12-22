//! The devices in the generic model of the `headphones-model` crate, for
//! frontends that support devices of different vendors: their description,
//! and conversions of values, battery levels, and events.
//!
//! IDs and names are the ones of this crate, e.g. [`SettingId::name`].

use headphones_model as generic;
use headphones_model::{
    Access, Change, Choice, ChoiceName, Description, Details, EqBandInfo, EqualizerInfo, Features, FormFactor,
    GroupId, GroupInfo, Part, PropertyId, PropertyInfo, Value, ValueKind, known,
};

use num_enum::FromPrimitive;

use crate::settings::{AutoOff, Group, InvalidValue, Language, LedBrightness, SettingId, SettingValue, Values};
use crate::types::{self, AncMode, EqPreset, Model};
use crate::{eq, Error, Event, Service};


impl Service {
    /// Description of the device, with the settings it supports.
    pub async fn describe(&self) -> Result<Description, Error> {
        let model = self.model().await?;

        let properties: Vec<_> = self.supported_settings().await?.into_iter()
            .map(|id| id.info(model))
            .collect();

        // Groups used, in the order of this crate.
        let groups = Group::ALL.iter()
            .filter(|group| properties.iter().any(|p| p.group.as_deref() == Some(group.name())))
            .map(Group::info)
            .collect();

        let form_factor = model.is_earbuds()
            .map(|earbuds| if earbuds { FormFactor::Earbuds } else { FormFactor::Headphones });

        Ok(Description {
            vendor: "beyerdynamic".into(),
            model: match model {
                Model::Unknown(id) => generic::Model::Unknown(id.to_string()),
                model => generic::Model::Known(model.to_string()),
            },
            form_factor,
            features: Features {
                battery: true,
                details: true,
                equalizer: model.custom_eq_frequencies().map(|frequencies| EqualizerInfo {
                    bands: frequencies.iter().copied().map(EqBandInfo::with_frequency).collect(),
                    min: *eq::GAIN_RANGE.start(),
                    max: *eq::GAIN_RANGE.end(),
                    step: Some(eq::GAIN_STEP),
                    preview: model.can_preview_custom_eq(),
                }),
                changes: true,
            },
            properties,
            actions: Vec::new(),
            monitors: Vec::new(),
            groups,
        })
    }

    /// Battery levels with the remaining times, if reported.
    pub async fn battery_levels(&self) -> Result<generic::Battery, Error> {
        let battery = self.battery().await?;
        let remaining = optional(self.remaining_time().await)?;

        Ok(battery_levels(battery, remaining))
    }

    /// Name, firmware versions, serial numbers, and color of the device, as
    /// far as it provides them.
    pub async fn details(&self) -> Result<Details, Error> {
        use types::{Firmware as F, SerialNumbers as S};

        let mut details = Details {
            name: optional(self.name().await)?,
            ..Default::default()
        };

        if let Some(firmware) = optional(self.firmware().await)? {
            details.firmware = match firmware {
                F::Headset { version } => vec![(Part::Device, version.to_string())],
                F::Earbuds { left, right, case } => [(Part::Left, left), (Part::Right, right), (Part::Case, case)]
                    .into_iter()
                    .filter_map(|(part, version)| Some((part, version?.to_string())))
                    .collect(),
            };
        }

        if let Some(serials) = optional(self.serial_numbers().await)? {
            details.serial_numbers = match serials {
                S::Headset { serial } => vec![(Part::Device, serial)],
                S::Earbuds { left, right } => vec![(Part::Left, left), (Part::Right, right)],
            };
        }

        details.color = optional(self.color().await)?.map(|c| c.color.to_string());

        Ok(details)
    }
}

/// Treat information the device does not provide as missing.
fn optional<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::Unsupported) => Ok(None),
        Err(err) => Err(err),
    }
}


/// Errors classified for frontends, e.g. whether the connection has been
/// lost.
impl From<Error> for generic::Error {
    fn from(err: Error) -> Self {
        use airoha::race::Error as R;

        enum Class {
            Lost,
            NoResponse,
            Rejected,
            Other,
        }

        let class = match &err {
            Error::Unsupported => return Self::Unsupported,
            Error::InvalidValue => return Self::InvalidValue,
            Error::Peq(airoha::peq::Error::NoPartner) => return Self::Unavailable,
            Error::Gaia(gaia::Error::Disconnected | gaia::Error::Aborted | gaia::Error::Io(_)) => Class::Lost,
            Error::Gaia(gaia::Error::Timeout) => Class::NoResponse,
            Error::Gaia(gaia::Error::Rejected(_)) => Class::Rejected,
            Error::Race(race) | Error::Peq(airoha::peq::Error::Race(race)) => match race {
                R::Disconnected => Class::Lost,
                R::Timeout => Class::NoResponse,
                R::Status { .. } => Class::Rejected,
                R::InvalidResponse { .. } | R::InvalidRequest => Class::Other,
            },
            Error::InvalidPayload { .. } | Error::Peq(_) => Class::Other,
        };

        match class {
            Class::Lost => Self::connection_lost(err),
            Class::NoResponse => Self::NoResponse,
            Class::Rejected => Self::rejected(err),
            Class::Other => Self::backend(err),
        }
    }
}


impl Group {
    /// ID of this group, one of the well-known groups.
    pub fn id(&self) -> GroupId {
        match self {
            Self::NoiseControl => known::group::NOISE_CONTROL,
            Self::Sound => known::group::SOUND,
            Self::Controls => known::group::CONTROLS,
            Self::Calls => known::group::CALLS,
            Self::VoicePrompts => known::group::VOICE_PROMPTS,
            Self::Connection => known::group::CONNECTION,
            Self::Device => known::group::DEVICE,
        }
    }

    pub fn info(&self) -> GroupInfo {
        GroupInfo { id: self.id(), label: self.label().into(), description: None }
    }
}


impl SettingId {
    /// ID of this setting, a well-known one where it applies.
    pub fn id(&self) -> PropertyId {
        match self {
            Self::AncMode => known::property::ANC_MODE,
            Self::LowLatency => known::property::LOW_LATENCY,
            id => PropertyId::from_static(id.name()),
        }
    }

    /// Description of this setting on the given model.
    pub fn info(&self, model: Model) -> PropertyInfo {
        PropertyInfo {
            id: self.id(),
            label: self.label().into(),
            description: Some(self.description().into()),
            group: Some(self.group().id()),
            kind: self.kind(model),
            access: Access::SETTING.notify(self.notifies(model)),
            disconnects: self.disconnects(model),
            advanced: false,
        }
    }

    /// Type of the values of this setting and the values offered on the
    /// given model, see [`SettingId::values`].
    pub fn kind(&self, model: Model) -> ValueKind {
        match self.values(model) {
            Values::Bool => ValueKind::Bool,
            Values::Range(range) => ValueKind::Int {
                min: Some((*range.start()).into()),
                max: Some((*range.end()).into()),
                unit: None,
            },
            Values::List(values) => ValueKind::Choice(values.iter().filter_map(choice).collect()),
        }
    }

    /// Value of this setting from a generic value, inverse of
    /// [`SettingValue::to_value`]. Does not check whether it is offered.
    pub fn from_value(&self, value: &Value) -> Result<SettingValue, InvalidValue> {
        let byte = |n: u32| u8::try_from(n).map_err(|_| InvalidValue);
        let level = |v: i64| u8::try_from(v).map_err(|_| InvalidValue);

        let value = match (self, value) {
            (Self::AncMode, &Value::Choice(n)) => SettingValue::AncMode(AncMode::from_primitive(byte(n)?)),
            (Self::AncLevel, &Value::Int(v)) => SettingValue::AncLevel(level(v)?),
            (Self::TransparencyLevel, &Value::Int(v)) => SettingValue::TransparencyLevel(level(v)?),
            (Self::SidetoneLevel, &Value::Int(v)) => SettingValue::SidetoneLevel(level(v)?),
            (Self::EqPreset, &Value::Choice(n)) => SettingValue::EqPreset(EqPreset::from_primitive(byte(n)?)),
            (Self::AutoOff, &Value::Choice(n)) => {
                let minutes = u16::try_from(n).map_err(|_| InvalidValue)?;
                SettingValue::AutoOff(AutoOff::from_minutes(minutes))
            },
            (Self::VoicePromptLanguage, &Value::Choice(n)) => {
                SettingValue::VoicePromptLanguage(Language::from_primitive(byte(n)?))
            },
            (Self::LedBrightness, &Value::Choice(n)) => {
                SettingValue::LedBrightness(LedBrightness::from_primitive(byte(n)?))
            },
            (Self::WindNoiseReduction, &Value::Bool(on)) => SettingValue::WindNoiseReduction(on),
            (Self::AdaptiveAnc, &Value::Bool(on)) => SettingValue::AdaptiveAnc(on),
            (Self::VoiceAssistant, &Value::Bool(on)) => SettingValue::VoiceAssistant(on),
            (Self::VoicePrompts, &Value::Bool(on)) => SettingValue::VoicePrompts(on),
            (Self::WearingPlayPause, &Value::Bool(on)) => SettingValue::WearingPlayPause(on),
            (Self::WearingCalls, &Value::Bool(on)) => SettingValue::WearingCalls(on),
            (Self::WearingTouchControls, &Value::Bool(on)) => SettingValue::WearingTouchControls(on),
            (Self::LowLatency, &Value::Bool(on)) => SettingValue::LowLatency(on),
            (Self::Sidetone, &Value::Bool(on)) => SettingValue::Sidetone(on),
            (Self::DolbyAtmos, &Value::Bool(on)) => SettingValue::DolbyAtmos(on),
            (Self::HeadTracking, &Value::Bool(on)) => SettingValue::HeadTracking(on),
            (Self::Ldac, &Value::Bool(on)) => SettingValue::Ldac(on),
            _ => return Err(InvalidValue),
        };

        Ok(value)
    }
}

impl SettingValue {
    /// The value in the generic model. Choices are numbered by the value
    /// sent to the device, i.e. minutes for the auto-off timer.
    pub fn to_value(&self) -> Value {
        match *self {
            Self::AncMode(mode) => Value::Choice(u8::from(mode).into()),
            Self::AncLevel(level)
            | Self::TransparencyLevel(level)
            | Self::SidetoneLevel(level) => Value::Int(level.into()),
            Self::EqPreset(preset) => Value::Choice(u8::from(preset).into()),
            Self::AutoOff(auto_off) => Value::Choice(auto_off.minutes().into()),
            Self::VoicePromptLanguage(language) => Value::Choice(u8::from(language).into()),
            Self::LedBrightness(brightness) => Value::Choice(u8::from(brightness).into()),
            Self::WindNoiseReduction(on)
            | Self::AdaptiveAnc(on)
            | Self::VoiceAssistant(on)
            | Self::VoicePrompts(on)
            | Self::WearingPlayPause(on)
            | Self::WearingCalls(on)
            | Self::WearingTouchControls(on)
            | Self::LowLatency(on)
            | Self::Sidetone(on)
            | Self::DolbyAtmos(on)
            | Self::HeadTracking(on)
            | Self::Ldac(on) => Value::Bool(on),
        }
    }
}

/// Choice for an offered value. Values without a valid name are left out.
fn choice(value: &SettingValue) -> Option<Choice> {
    let Value::Choice(number) = value.to_value() else {
        return None;
    };

    Some(Choice {
        number,
        name: ChoiceName::new(value.to_string()).ok()?,
        label: value.label(),
        description: value.description().map(Into::into),
    })
}


/// Battery levels with the remaining times, if known.
pub fn battery_levels(battery: types::Battery, remaining: Option<types::RemainingTime>) -> generic::Battery {
    use types::{Battery as B, RemainingTime as R};

    let level = |part, percent, remaining| generic::BatteryLevel { part, percent, charging: None, remaining };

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

    generic::Battery { levels }
}


/// Converts events to changes in the generic model, see
/// [`Service::events`]. Combines battery levels and remaining times, which
/// are reported separately.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    battery: Option<types::Battery>,
    remaining: Option<types::RemainingTime>,
}

impl Changes {
    pub fn new() -> Self {
        Self::default()
    }

    /// The change for an event, if any.
    pub fn convert(&mut self, event: Event) -> Option<Change> {
        let change = match event {
            Event::Battery(battery) => {
                self.battery = Some(battery);
                Change::Battery(battery_levels(battery, self.remaining))
            },
            Event::RemainingTime(remaining) => {
                self.remaining = Some(remaining);
                Change::Battery(battery_levels(self.battery?, self.remaining))
            },
            Event::Setting(value) => Change::Property { id: value.id().id(), value: Some(value.to_value()) },
            Event::AdaptiveAncLevel(level) => Change::Other {
                label: "Adaptive noise cancelling level".into(),
                value: level.to_string(),
            },
            Event::PlayStatus(status) => Change::Other { label: "Playback".into(), value: status.to_string() },
            Event::Unknown { .. } => return None,
        };

        Some(change)
    }
}


#[cfg(test)]
mod test {
    use std::time::Duration;

    use super::*;

    const MODELS: [Model; 3] = [Model::Amiron300, Model::Aventho300, Model::Unknown(0)];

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
    }

    #[test]
    fn test_descriptions() {

        for model in MODELS {
            for id in SettingId::ALL {
                let info = id.info(model);

                // All offered values have valid names.
                if let (Values::List(values), ValueKind::Choice(choices)) = (id.values(model), &info.kind) {
                    assert_eq!(choices.len(), values.len(), "{id}");
                }
            }
        }
    }

    #[test]
    fn test_values() {
        // Offered values round-trip, and are offered in the generic model.
        for model in [Model::Amiron300, Model::Aventho300] {
            for id in SettingId::supported(model) {
                let kind = id.kind(model);

                let values = match id.values(model) {
                    Values::Bool => vec![Value::Bool(false), Value::Bool(true)],
                    Values::Range(range) => vec![Value::Int((*range.start()).into()), Value::Int((*range.end()).into())],
                    Values::List(values) => values.iter().map(SettingValue::to_value).collect(),
                };

                for generic in values {
                    assert!(kind.contains(&generic), "{id}: {generic:?}");

                    let value = id.from_value(&generic).unwrap();
                    assert_eq!(value.id(), *id);
                    assert_eq!(value.to_value(), generic);
                }
            }
        }

        // The auto-off timer is numbered by minutes and named by its display
        // form.
        let kind = SettingId::AutoOff.kind(Model::Aventho300);
        let value = SettingId::AutoOff.from_value(&kind.parse("360min").unwrap());
        assert_eq!(value, Ok(SettingValue::AutoOff(AutoOff::After { minutes: 360 })));
        assert_eq!(SettingId::AutoOff.from_value(&kind.parse("never").unwrap()), Ok(SettingValue::AutoOff(AutoOff::Never)));

        // Values of the wrong type or out of range are rejected.
        assert_eq!(SettingId::Ldac.from_value(&Value::Int(1)), Err(InvalidValue));
        assert_eq!(SettingId::AncLevel.from_value(&Value::Int(-1)), Err(InvalidValue));
        assert_eq!(SettingId::AncMode.from_value(&Value::Choice(256)), Err(InvalidValue));
    }

    #[test]
    fn test_errors() {
        let lost = generic::Error::from(Error::Gaia(gaia::Error::Disconnected));
        assert!(lost.is_connection_lost());

        let timeout = generic::Error::from(Error::Race(airoha::race::Error::Timeout));
        assert!(matches!(timeout, generic::Error::NoResponse));

        let rejected = generic::Error::from(Error::Race(airoha::race::Error::Status { command: 1, status: 2 }));
        assert!(matches!(rejected, generic::Error::Rejected(Some(_))));
    }

    #[test]
    fn test_changes() {
        let mut changes = Changes::new();

        // Remaining times are only reported with battery levels.
        let remaining = types::RemainingTime::Headset { time: Duration::from_secs(3600) };
        assert_eq!(changes.convert(Event::RemainingTime(remaining)), None);

        let battery = changes.convert(Event::Battery(types::Battery::Headset { level: 80 }));
        let Some(Change::Battery(battery)) = battery else { panic!() };
        assert_eq!(battery.levels[0].percent, Some(80));
        assert_eq!(battery.levels[0].remaining, Some(Duration::from_secs(3600)));

        let change = changes.convert(Event::Setting(SettingValue::AncMode(AncMode::Anc)));
        let expected = Change::Property { id: PropertyId::from_static("anc-mode"), value: Some(Value::Choice(2)) };
        assert_eq!(change, Some(expected));
    }
}
