//! The buds in the generic model of the `headphones-model` crate, for
//! frontends that support devices of different vendors: their description,
//! and conversions of values, records, battery levels, and events.
//!
//! IDs and names are the ones of this crate, e.g. [`SettingId::name`].

use headphones_model as generic;
use headphones_model::{
    Access, ActionInfo, Change, Choice, ChoiceName, Condition, Description, EqBandInfo, EqualizerInfo, Features,
    FieldId, FieldInfo, FormFactor, GroupId, GroupInfo, MonitorInfo, Part, PropertyId, PropertyInfo, Record,
    Unit, Value, ValueKind, known,
};

use maestro::pwrpc::Status;
use maestro::service::settings::{self as raw, AncState, RegularActionTarget};
use num_enum::FromPrimitive;

use crate::extras::{ActionId, BudSeal, HeadGesture, HeadGestureKind, MonitorId, SealTest, SealVerdict};
use crate::settings::{loop_mode, loop_modes, Group, InvalidValue, SettingId, SettingValue, Values};
use crate::states::{StateId, StateValue};
use crate::types::{self, Battery, ChargingState};
use crate::{Error, Event, Model, Service};


impl Service {
    /// Description of the buds, with the settings and states they support.
    pub async fn describe(&self) -> Result<Description, Error> {
        let model = self.model().await?;

        let mut properties: Vec<_> = self.supported_settings().await?.iter()
            .map(|id| id.info(model))
            .collect();

        properties.extend(self.supported_states().await?.iter().map(StateId::info));

        let actions: Vec<_> = ActionId::supported(model).iter().map(ActionId::info).collect();
        let monitors: Vec<_> = MonitorId::supported(model).iter().map(MonitorId::info).collect();
        let details = details();

        // Groups used, in the order of this crate.
        let used: Vec<_> = properties.iter().map(|p| &p.group)
            .chain(actions.iter().map(|a| &a.group))
            .chain(monitors.iter().map(|m| &m.group))
            .chain(details.iter().map(|f| &f.group))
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
            features: Features {
                battery: true,
                equalizer: Some(EqualizerInfo {
                    bands: types::EQ_BANDS.iter()
                        .map(|name| EqBandInfo { label: (*name).into(), frequency: None })
                        .collect(),
                    min: *types::EQ_GAIN_RANGE.start(),
                    max: *types::EQ_GAIN_RANGE.end(),
                    step: None,
                    preview: false,
                    selected_by: None,
                }),
                changes: true,
            },
            properties,
            actions,
            monitors,
            details,
            groups,
        })
    }

    /// Firmware versions, serial numbers, and hardware details of the buds,
    /// as far as they provide them, see [`details`].
    pub async fn details(&self) -> Result<Record, Error> {
        let software = self.software_info().await?;
        let hardware = self.hardware_info().await?;

        let mut details = Record::new();
        let mut text = |id: FieldId, text: String| {
            if !text.is_empty() {
                details.push(id, Value::Text(text));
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


/// Field of [`Service::details`] with the SKU of the buds.
pub const DETAIL_SKU: FieldId = FieldId::from_static("sku");

/// Field of [`Service::details`] with the hardware version of the buds.
pub const DETAIL_HARDWARE_BUDS: FieldId = FieldId::from_static("hardware-version-buds");

/// Field of [`Service::details`] with the hardware version of the case.
pub const DETAIL_HARDWARE_CASE: FieldId = FieldId::from_static("hardware-version-case");

/// Fields of [`Service::details`].
pub fn details() -> Vec<FieldInfo> {
    use known::detail::{firmware_info, serial_number_info};

    let parts = [Part::Left, Part::Right, Part::Case];

    parts.into_iter().map(firmware_info)
        .chain(parts.into_iter().map(serial_number_info))
        .chain([
            FieldInfo::text(DETAIL_SKU, "SKU"),
            FieldInfo::text(DETAIL_HARDWARE_BUDS, "Hardware version (buds)"),
            FieldInfo::text(DETAIL_HARDWARE_CASE, "Hardware version (case)"),
        ].map(|field| FieldInfo { group: Some(Group::Hardware.id()), ..field }))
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
                Status::Cancelled | Status::Internal | Status::DataLoss | Status::Ok => Self::backend(err),
                _ => Self::rejected(err),
            },
            Error::NoData => Self::backend(err),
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
            Self::Hearing => known::group::HEARING,
            Self::Connection => known::group::CONNECTION,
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
        PropertyInfo {
            id: self.id(),
            label: self.label().into(),
            description: Some(self.description().into()),
            group: Some(self.group().id()),
            kind: self.kind(model),
            access: Access::SETTING.notify(self.notifies()),
            disconnects: false,
            advanced: self.is_internal(),
            writable_when: self.writable_when(model),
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
                description: Some("No bud is worn, as detected with in-ear detection (wear-detection) on.".into()),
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
            Values::Flags { values, min } => ValueKind::Flags { choices: choices(values), min },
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

    Some(Choice {
        number,
        name: ChoiceName::new(value.to_string()).ok()?,
        label: value.label(),
        description: value.description().map(Into::into),
        read_only: false,
    })
}

/// Number of the noise control mode the buds report while no bud is worn.
const ANC_INACTIVE: u32 = 0;

impl SettingId {
    /// Condition under which this setting can be changed on the given model.
    fn writable_when(&self, model: Model) -> Option<Condition> {
        let Values::List(modes) = self.values(model) else {
            return None;
        };

        match self {
            Self::AncMode => Some(Condition {
                property: self.id(),
                values: modes.iter().map(SettingValue::to_value).collect(),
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
            id => PropertyId::from_static(id.name()),
        }
    }

    /// Description of this state.
    pub fn info(&self) -> PropertyInfo {
        PropertyInfo {
            id: self.id(),
            label: self.label().into(),
            description: Some(self.description().into()),
            group: Some(self.group().id()),
            kind: self.kind(),
            access: Access::STATE.notify(self.notifies()),
            disconnects: false,
            advanced: self.is_advanced(),
            writable_when: None,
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
    /// The event as change in the generic model.
    pub fn to_change(&self) -> Change {
        match self {
            Self::Setting(value) => Change::Property { id: value.id().id(), value: Some(value.to_value()) },
            Self::State(value) => Change::Property { id: value.id().id(), value: Some(value.to_value()) },
            Self::StateUnknown(id) => Change::Property { id: id.id(), value: None },
            Self::Battery(battery) => Change::Battery((*battery).into()),
        }
    }
}


/// Parameter of the eartip seal test: whether to play the test sound.
pub const PARAM_SOUND: &str = "sound";

/// Parameter of monitoring the mute state: the state to start with.
pub const PARAM_MUTED: &str = "muted";

impl ActionId {
    pub fn id(&self) -> generic::ActionId {
        generic::ActionId::from_static(self.name())
    }

    /// Description of this action, with its parameters and result.
    pub fn info(&self) -> ActionInfo {
        let (params, result) = match self {
            Self::EartipSealTest => {
                let params = vec![FieldInfo {
                    description: Some(
                        "Play a bass-heavy sound on the default audio output for the duration of the test. \
                         Otherwise, other audio needs to be played.".into(),
                    ),
                    default: Some(Value::Bool(true)),
                    ..field(PARAM_SOUND, "Play test sound", ValueKind::Switch)
                }];

                let result = [SEAL_LEFT, SEAL_RIGHT].iter().map(SealFields::info).collect();

                (params, result)
            },
            Self::TakeAudio | Self::EartipSealTestEnd => (Vec::new(), Vec::new()),
        };

        ActionInfo {
            id: self.id(),
            label: self.label().into(),
            description: Some(self.description().into()),
            group: Some(self.group().id()),
            params,
            result,
            long_running: *self == Self::EartipSealTest,
            recovery: self.recovery().map(|id| id.id()),
            advanced: self.is_internal(),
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
                    FieldInfo {
                        description: Some("Number of consecutive movements, where a full nod or shake counts as two.".into()),
                        ..field("count", "Count", count)
                    },
                ];

                (Vec::new(), fields)
            },
            Self::MicMute => {
                let params = vec![FieldInfo {
                    description: Some(
                        "State to start with if the buds do not know it, e.g. the last reported one when \
                         starting again after the connection has been lost.".into(),
                    ),
                    default: Some(Value::Bool(false)),
                    ..field(PARAM_MUTED, "Muted", ValueKind::Bool)
                }];

                (params, vec![field("muted", "Muted", ValueKind::Bool)])
            },
            Self::Volume => {
                let volume = ValueKind::Float { min: None, max: None, step: None, unit: Some(Unit::Decibel) };

                let fields = vec![FieldInfo {
                    description: Some("Missing while nothing is played.".into()),
                    ..field("volume", "Volume", volume)
                }];

                (Vec::new(), fields)
            },
        };

        MonitorInfo {
            id: self.id(),
            label: self.label().into(),
            description: Some(self.description().into()),
            group: Some(self.group().id()),
            params,
            fields,
            advanced: false,
        }
    }
}

fn field(id: &'static str, label: impl Into<String>, kind: ValueKind) -> FieldInfo {
    FieldInfo::new(FieldId::from_static(id), label, kind)
}


/// ID and label of the results of the eartip seal test for a bud.
struct SealFields {
    id: &'static str,
    label: &'static str,
}

const SEAL_LEFT: SealFields = SealFields { id: "left", label: "Left bud" };
const SEAL_RIGHT: SealFields = SealFields { id: "right", label: "Right bud" };

impl SealFields {
    /// Description of the results for the bud, as record.
    fn info(&self) -> FieldInfo {
        let verdicts = SealVerdict::ALL.iter()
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
            field("fit", "Fit score", score.clone()),
            field("noise", "Noise score", score),
        ];

        FieldInfo::record(FieldId::from_static(self.id), self.label, fields)
    }

    /// Add the results for the bud to the record.
    fn push(&self, record: &mut Record, seal: &BudSeal) {
        let verdict = SealVerdict::ALL.iter().position(|v| *v == seal.verdict).unwrap_or_default();
        let mut bud = Record::new().with(FieldId::from_static("seal"), Value::Choice(verdict as u32));

        if let Some(fit) = seal.fit {
            bud.push(FieldId::from_static("fit"), Value::Float(fit.into()));
        }
        if let Some(noise) = seal.noise {
            bud.push(FieldId::from_static("noise"), Value::Float(noise.into()));
        }

        record.push(FieldId::from_static(self.id), Value::Record(bud));
    }
}

impl SealTest {
    /// Result of the eartip seal test as record, see [`ActionId::info`].
    pub fn to_record(&self) -> Record {
        let mut record = Record::new();
        SEAL_LEFT.push(&mut record, &self.left);
        SEAL_RIGHT.push(&mut record, &self.right);
        record
    }
}

impl HeadGesture {
    /// The gesture as record, see [`MonitorId::info`].
    pub fn to_record(&self) -> Record {
        let mut record = Record::new()
            .with(FieldId::from_static("gesture"), Value::Choice(self.kind.to_number() as u32));

        if let Some(count) = self.count {
            record.push(FieldId::from_static("count"), Value::Int(count.into()));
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
        record.push(FieldId::from_static("volume"), Value::Float(volume.into()));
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
        assert_eq!(info.blocked_by(|_| Some(inactive)), Some("Requires a bud to be worn."));
        assert_eq!(info.blocked_by(|_| Some(SettingValue::AncMode(AncState::Aware).to_value())), None);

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
        let value = SettingId::AncMode.from_value(&kind.parse("aware").unwrap());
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
        assert_eq!(event.to_change(), expected);

        let event = Event::State(StateValue::Volume(62.5));
        let expected = Change::Property { id: PropertyId::from_static("volume"), value: Some(Value::Float(62.5)) };
        assert_eq!(event.to_change(), expected);
    }

    #[test]
    fn test_records() {
        // The volume is missing while nothing is played.
        let info = MonitorId::Volume.info();
        let record = volume_record(Some(62.5));
        assert_eq!(record.get("volume"), Some(&Value::Float(62.5)));
        assert!(info.fields.iter().all(|f| record.get(&f.id).is_none_or(|v| f.kind.contains(v))));
        assert!(volume_record(None).is_empty());

        let seal = BudSeal { verdict: SealVerdict::Good, fit: Some(100.0), noise: None };
        let test = SealTest { left: seal, right: BudSeal { verdict: SealVerdict::NoResult, fit: None, noise: None } };

        let record = test.to_record();
        let Some(Value::Record(left)) = record.get("left") else {
            panic!("results of the left bud are a record");
        };

        assert_eq!(left.get("seal"), Some(&Value::Choice(0)));
        assert_eq!(left.get("fit"), Some(&Value::Float(100.0)));
        assert_eq!(left.get("noise"), None);

        // All fields are described.
        let info = ActionId::EartipSealTest.info();
        for (id, value) in &record.values {
            let field = info.result.iter().find(|f| f.id == *id).unwrap();
            assert!(field.kind.contains(value), "{id}");
        }
    }
}
