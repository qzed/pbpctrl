//! The devices in the generic model of the `headphones-model` crate, for
//! frontends that support devices of different vendors: their description,
//! and conversions of values, battery levels, and events.
//!
//! IDs and names are the ones of this crate, e.g. [`SettingId::name`].

use headphones_model as generic;
use headphones_model::{
    Access, ActionInfo, Change, Choice, ChoiceName, Description, EqBandInfo, EqualizerInfo, Features, FieldInfo, FormFactor,
    Condition, GroupId, GroupInfo, Part, PropertyId, PropertyInfo, Record, Value, ValueKind, known,
};

use num_enum::FromPrimitive;

use crate::controls::{Action, Gesture, MediaControl, PlayStatus, Side, Slot, VoicePrompts};
use crate::settings::{AutoOff, Group, InvalidValue, Language, LedBrightness, SettingId, SettingValue, Values};
use crate::types::{self, AncMode, EqPreset, Model};
use crate::{eq, Error, Event, Service};


impl Service {
    /// Description of the device, with the properties it supports, see
    /// [`Property::supported`].
    pub async fn describe(&self) -> Result<Description, Error> {
        let model = self.model().await?;
        let settings = self.supported_settings().await?;

        let properties: Vec<_> = Property::supported(model, &settings).iter()
            .map(|property| property.info(model))
            .collect();

        let actions: Vec<_> = MediaControl::ALL.iter().map(MediaControl::info).collect();
        let details = details(model);

        // Groups used, in the order of this crate.
        let used: Vec<_> = properties.iter().map(|p| &p.group)
            .chain(actions.iter().map(|a| &a.group))
            .chain(details.iter().map(|f| &f.group))
            .flatten()
            .collect();

        let groups = Group::ALL.iter()
            .filter(|group| used.iter().any(|g| *g == group.name()))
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
                equalizer: model.custom_eq_frequencies().map(|frequencies| EqualizerInfo {
                    bands: frequencies.iter().copied().map(EqBandInfo::with_frequency).collect(),
                    min: *eq::GAIN_RANGE.start(),
                    max: *eq::GAIN_RANGE.end(),
                    step: Some(eq::GAIN_STEP),
                    preview: model.can_preview_custom_eq(),
                    selected_by: Some((
                        SettingId::EqPreset.id(),
                        SettingValue::EqPreset(types::EqPreset::Custom).to_value(),
                    )),
                }),
                changes: true,
            },
            properties,
            actions,
            monitors: Vec::new(),
            details,
            groups,
        })
    }

    /// Read a property.
    pub async fn read_property(&self, property: Property) -> Result<Value, Error> {
        let value = match property {
            Property::Setting(id) => self.get(id).await?.to_value(),
            Property::Name => Value::Text(self.name().await?),
            Property::TouchControl(slot) => {
                let action = self.touch_controls().await?.get(slot).ok_or(Error::Unsupported)?;
                Value::Choice(u8::from(action).into())
            },
            Property::VoicePrompt(ty) => Value::Bool(self.voice_prompts().await?.get(ty).ok_or(Error::Unsupported)?),
            Property::PlayStatus => Value::Choice(u8::from(self.play_status().await?).into()),
            Property::AdaptiveAncLevel => Value::Int(self.adaptive_anc_level().await?.into()),
        };

        Ok(value)
    }

    /// Read several properties, in the given order. Properties stored
    /// together, e.g. touch control slots, are read once.
    pub async fn read_properties(&self, properties: &[Property]) -> Vec<Result<Value, Error>> {
        let settings: Vec<_> = properties.iter()
            .filter_map(|p| match p {
                Property::Setting(id) => Some(*id),
                _ => None,
            })
            .collect();

        let mut settings = self.get_many(&settings).await.into_iter();
        let mut touch_controls = None;
        let mut voice_prompts = None;

        let mut values = Vec::with_capacity(properties.len());

        for property in properties {
            let value = match *property {
                Property::Setting(_) => {
                    settings.next().unwrap_or(Err(Error::Unsupported)).map(|value| value.to_value())
                },
                Property::TouchControl(slot) => {
                    if touch_controls.is_none() {
                        touch_controls = self.touch_controls().await.ok();
                    }

                    match &touch_controls {
                        Some(controls) => controls.get(slot)
                            .map(|action| Value::Choice(u8::from(action).into()))
                            .ok_or(Error::Unsupported),
                        None => self.read_property(*property).await,
                    }
                },
                Property::VoicePrompt(ty) => {
                    if voice_prompts.is_none() {
                        voice_prompts = self.voice_prompts().await.ok();
                    }

                    match &voice_prompts {
                        Some(prompts) => prompts.get(ty).map(Value::Bool).ok_or(Error::Unsupported),
                        None => self.read_property(*property).await,
                    }
                },
                property => self.read_property(property).await,
            };

            values.push(value);
        }

        values
    }

    /// Change a property. The value must have the right type, but is not
    /// checked against the offered values.
    pub async fn write_property(&self, property: Property, value: &Value) -> Result<(), Error> {
        match (property, value) {
            (Property::Setting(id), value) => {
                let value = id.from_value(value).map_err(|_| Error::InvalidValue)?;
                self.set(value).await
            },
            (Property::Name, Value::Text(name)) => self.set_name(name).await,
            (Property::TouchControl(slot), Value::Choice(n)) => {
                let action = Action::from_primitive(u8::try_from(*n).map_err(|_| Error::InvalidValue)?);
                self.set_touch_control(slot, action).await
            },
            (Property::VoicePrompt(ty), Value::Bool(on)) => self.set_voice_prompt(ty, *on).await,
            (Property::PlayStatus | Property::AdaptiveAncLevel, _) => Err(Error::Unsupported),
            _ => Err(Error::InvalidValue),
        }
    }

    /// Run an action, see [`MediaControl::info`].
    pub async fn run_action(&self, id: &generic::ActionId) -> Result<(), Error> {
        let control: MediaControl = id.parse().map_err(|_| Error::Unsupported)?;
        self.media_control(control).await
    }

    /// Battery levels with the remaining times, if reported.
    pub async fn battery_levels(&self) -> Result<generic::Battery, Error> {
        let battery = self.battery().await?;
        let remaining = optional(self.remaining_time().await)?;

        Ok(battery_levels(battery, remaining))
    }

    /// Changes reported by the device, see [`Changes`]. Ends when the
    /// connection is closed.
    pub async fn changes(&self) -> Result<impl futures::Stream<Item = Change> + Send + Unpin + use<>, Error> {
        let model = self.model().await?;

        // Subscribe first, so that no change is missed.
        let events = self.events().await?;

        // The remaining times are reported separately from the battery
        // levels, so start with the current ones.
        let mut changes = Changes::new(model);
        changes.remaining = optional(self.remaining_time().await)?;

        Ok(futures::StreamExt::filter_map(events, move |event| std::future::ready(changes.convert(event))))
    }

    /// Firmware versions, serial numbers, and color of the device, as far
    /// as it provides them, see [`details`].
    pub async fn details(&self) -> Result<Record, Error> {
        use types::{Firmware as F, SerialNumbers as S};
        use known::detail::{firmware, serial_number, COLOR};

        let mut details = Record::new();

        if let Some(versions) = detail(self.firmware().await)? {
            let versions = match versions {
                F::Headset { version } => vec![(Part::Device, Some(version))],
                F::Earbuds { left, right, case } => vec![(Part::Left, left), (Part::Right, right), (Part::Case, case)],
            };

            for (part, version) in versions {
                if let Some(version) = version {
                    details.push(firmware(part), Value::Text(version.to_string()));
                }
            }
        }

        if let Some(serials) = detail(self.serial_numbers().await)? {
            let serials = match serials {
                S::Headset { serial } => vec![(Part::Device, Some(serial))],
                S::Earbuds { left, right } => vec![(Part::Left, left), (Part::Right, right)],
            };

            for (part, serial) in serials {
                if let Some(serial) = serial {
                    details.push(serial_number(part), Value::Text(serial));
                }
            }
        }

        if let Some(color) = detail(self.color().await)? {
            details.push(COLOR, Value::Text(color.color.to_string()));
        }

        Ok(details)
    }
}

/// Fields of [`Service::details`] on the given model.
pub fn details(model: Model) -> Vec<FieldInfo> {
    use known::detail::{color_info, firmware_info, serial_number_info};

    let earbuds = model.is_earbuds();
    let mut fields = Vec::new();

    if earbuds != Some(true) {
        fields.extend([firmware_info(Part::Device), serial_number_info(Part::Device)]);
    }

    if earbuds != Some(false) {
        fields.extend([Part::Left, Part::Right, Part::Case].map(firmware_info));
        fields.extend([Part::Left, Part::Right].map(serial_number_info));
    }

    fields.push(color_info());
    fields
}

/// Property of a device in the generic model: a setting, or one of the
/// values with commands of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Property {
    Setting(SettingId),

    /// Name of the device, see [`Service::name`].
    Name,

    /// Action of a touch control slot, see [`Service::touch_controls`].
    TouchControl(Slot),

    /// Whether a voice prompt type is enabled, see [`VoicePrompts`].
    VoicePrompt(u8),

    /// Playback state of the connected source, see [`Service::play_status`].
    PlayStatus,

    /// Current level of adaptive ANC, see [`Service::adaptive_anc_level`].
    AdaptiveAncLevel,
}

/// Longest name the app allows, in bytes. The devices accept one more.
pub const NAME_MAX_BYTES: usize = 30;

impl Property {
    /// Properties of the given model, with the given supported settings.
    pub fn supported(model: Model, settings: &[SettingId]) -> Vec<Property> {
        let mut properties: Vec<_> = settings.iter().copied().map(Property::Setting).collect();

        properties.push(Property::Name);
        properties.extend(Slot::offered(model).into_iter().map(Property::TouchControl));
        properties.extend(VoicePrompts::offered(model).iter().copied().map(Property::VoicePrompt));
        properties.push(Property::PlayStatus);

        if model == Model::Amiron300 {
            properties.push(Property::AdaptiveAncLevel);
        }

        properties
    }

    /// The property with the given ID on the given model.
    pub fn from_id(id: &str, model: Model) -> Option<Property> {
        if let Ok(setting) = id.parse() {
            return Some(Property::Setting(setting));
        }

        let slots = Side::ALL.into_iter()
            .flat_map(|side| Gesture::ALL.into_iter().map(move |gesture| Slot::new(side, gesture)))
            .map(Property::TouchControl);

        let prompts = (0..0x40).map(Property::VoicePrompt);

        [Property::Name, Property::PlayStatus, Property::AdaptiveAncLevel].into_iter()
            .chain(slots)
            .chain(prompts)
            .find(|property| property.id(model) == id)
    }

    /// ID of this property on the given model, a well-known one where it
    /// applies. Voice prompt types are named differently per model.
    pub fn id(&self, model: Model) -> PropertyId {
        let id = match self {
            Self::Setting(id) => return id.id(),
            Self::Name => return known::property::NAME,
            Self::PlayStatus => return PropertyId::from_static("play-status"),
            Self::AdaptiveAncLevel => return PropertyId::from_static("adaptive-anc-level"),
            Self::TouchControl(slot) => format!("touch-{}-{}", slot.side.as_str(), slot.gesture.as_str()),
            Self::VoicePrompt(ty) => match VoicePrompts::name(model, *ty) {
                Some(name) => format!("voice-prompt-{name}"),
                None => format!("voice-prompt-{ty}"),
            },
        };

        PropertyId::new(id).expect("names are valid IDs")
    }

    /// Description of this property on the given model.
    pub fn info(&self, model: Model) -> PropertyInfo {
        let info = |label: String, description: &str, group: Option<Group>, kind, access| PropertyInfo {
            id: self.id(model),
            label,
            description: Some(description.into()),
            group: group.map(|g| g.id()),
            kind,
            access,
            disconnects: false,
            advanced: false,
            writable_when: None,
        };

        match self {
            Self::Setting(id) => id.info(model),
            Self::Name => PropertyInfo {
                disconnects: model == Model::Amiron300,
                ..info(
                    "Name".into(),
                    "Name of the device, as shown when connecting to it.",
                    Some(Group::Device),
                    ValueKind::Text { min_bytes: 1, max_bytes: Some(NAME_MAX_BYTES) },
                    Access::SETTING,
                )
            },
            Self::TouchControl(slot) => {
                let actions = slot.gesture.offered_actions(model).iter()
                    .map(|action| Choice {
                        number: u8::from(*action).into(),
                        name: ChoiceName::from_static(action.as_str()),
                        label: action.label().into(),
                        description: None,
                        read_only: false,
                    })
                    .collect();

                info(
                    format!("{}: {}", slot.side.label(), slot.gesture.label()),
                    "Action for this gesture on this side.",
                    Some(Group::Controls),
                    ValueKind::Choice(actions),
                    Access::SETTING,
                )
            },
            Self::VoicePrompt(ty) => info(
                VoicePrompts::label(model, *ty).map(Into::into).unwrap_or_else(|| format!("Type {ty}")),
                "Whether this voice prompt is played.",
                Some(Group::VoicePrompts),
                ValueKind::Switch,
                Access::SETTING,
            ),
            Self::PlayStatus => {
                let states = PlayStatus::ALL.iter()
                    .map(|status| Choice {
                        number: u8::from(*status).into(),
                        name: ChoiceName::from_static(status.as_str()),
                        label: status.label().into(),
                        description: None,
                        read_only: false,
                    })
                    .collect();

                // Only the AMIRON 300 reports the right state when reading.
                let access = match model {
                    Model::Amiron300 => Access::STATE.notify(true),
                    _ => Access { read: false, write: false, notify: true },
                };

                info(
                    "Playback".into(),
                    "Whether the connected source is playing, if it reports this.",
                    None,
                    ValueKind::Choice(states),
                    access,
                )
            },
            Self::AdaptiveAncLevel => info(
                "Adaptive noise cancelling level".into(),
                "Current level of adaptive noise cancelling, zero when not in noise cancelling mode.",
                Some(Group::NoiseControl),
                ValueKind::Int { min: Some(0), max: None, unit: None },
                Access::STATE.notify(true),
            ),
        }
    }
}


impl MediaControl {
    pub fn id(&self) -> generic::ActionId {
        generic::ActionId::from_static(self.name())
    }

    /// Description of this command as action.
    pub fn info(&self) -> ActionInfo {
        ActionInfo {
            id: self.id(),
            label: self.label().into(),
            description: Some(self.description().into()),
            group: Some(Group::Controls.id()),
            params: Vec::new(),
            result: Vec::new(),
            long_running: false,
            recovery: None,
            advanced: false,
        }
    }
}


/// Name of an ANC mode within a sentence, e.g. "noise cancelling".
fn mode_label(mode: AncMode) -> String {
    SettingValue::AncMode(mode).label().to_lowercase()
}

/// A detail, unless the device does not provide it or sent something that
/// cannot be decoded, which should not prevent showing the others.
fn detail<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Err(err @ Error::InvalidPayload { .. }) => {
            tracing::warn!("skipping detail: {err}");
            Ok(None)
        },
        result => optional(result),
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
            Error::Gaia(gaia::Error::Rejected(_)) | Error::NotApplied { .. } | Error::RequiresMode { .. } => {
                Class::Rejected
            },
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
            writable_when: self.required_mode(model).map(|mode| Condition {
                property: SettingId::AncMode.id(),
                values: vec![SettingValue::AncMode(mode).to_value()],
                reason: format!("Only applied in {} mode.", mode_label(mode)),
            }),
        }
    }

    /// Type of the values of this setting and the values offered on the
    /// given model, see [`SettingId::values`].
    pub fn kind(&self, model: Model) -> ValueKind {
        match self.values(model) {
            Values::Bool => ValueKind::Switch,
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
        read_only: false,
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
#[derive(Debug, Clone)]
pub struct Changes {
    model: Model,
    battery: Option<types::Battery>,
    remaining: Option<types::RemainingTime>,
}

impl Changes {
    pub fn new(model: Model) -> Self {
        Self { model, battery: None, remaining: None }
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
            Event::AdaptiveAncLevel(level) => Change::Property {
                id: Property::AdaptiveAncLevel.id(self.model),
                value: Some(Value::Int(level.into())),
            },
            Event::PlayStatus(status) => Change::Property {
                id: Property::PlayStatus.id(self.model),
                value: Some(Value::Choice(u8::from(status).into())),
            },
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

            // Detail fields are unique.
            let fields = details(model);
            for (i, field) in fields.iter().enumerate() {
                assert!(!fields[..i].iter().any(|f| f.id == field.id), "{}", field.id);
            }
        }

        assert_eq!(details(Model::Aventho300).len(), 3);
        assert_eq!(details(Model::Amiron300).len(), 6);

        // The custom EQ is selected by an offered value of the EQ preset.
        let (id, value) = (SettingId::EqPreset.id(), SettingValue::EqPreset(types::EqPreset::Custom).to_value());
        assert!(SettingId::EqPreset.info(Model::Amiron300).kind.contains(&value), "{id}");
    }

    #[test]
    fn test_properties() {
        for model in MODELS {
            let properties = Property::supported(model, SettingId::supported(model));
            let ids: Vec<_> = properties.iter().map(|p| p.id(model)).collect();

            for (i, (property, id)) in properties.iter().zip(&ids).enumerate() {
                // IDs are unique and lead back to the property.
                assert!(!ids[..i].contains(id), "{id}");
                assert_eq!(Property::from_id(id, model), Some(*property), "{id}");

                let info = property.info(model);
                assert_eq!(info.id, *id);

                // Touch controls offer actions.
                if let Property::TouchControl(_) = property {
                    assert!(matches!(&info.kind, ValueKind::Choice(c) if !c.is_empty()), "{id}");
                }
            }
        }

        let amiron = Property::supported(Model::Amiron300, SettingId::supported(Model::Amiron300));
        let ids: Vec<_> = amiron.iter().map(|p| p.id(Model::Amiron300)).collect();
        assert!(ids.contains(&PropertyId::from_static("touch-left-double-tap")));
        assert!(ids.contains(&PropertyId::from_static("voice-prompt-anc-on")));
        assert!(ids.contains(&known::property::NAME));

        // The name is limited to what the app allows, and restarts the AMIRON 300.
        let name = Property::Name.info(Model::Amiron300);
        assert!(name.disconnects);
        assert!(!name.kind.contains(&Value::Text("x".repeat(31))));

        // The levels of the AMIRON 300 can only be changed in their mode, and
        // the mode they depend on is offered.
        let level = SettingId::AncLevel.info(Model::Amiron300);
        let condition = level.writable_when.as_ref().unwrap();
        assert_eq!(condition.property, PropertyId::from_static("anc-mode"));
        assert_eq!(condition.reason, "Only applied in noise cancelling mode.");
        let mode = SettingId::AncMode.info(Model::Amiron300);
        assert!(condition.values.iter().all(|v| mode.kind.accepts(v)));
        assert_eq!(level.blocked_by(|_| Some(SettingValue::AncMode(AncMode::Anc).to_value())), None);
        assert!(level.blocked_by(|_| Some(SettingValue::AncMode(AncMode::Off).to_value())).is_some());

        let transparency = SettingId::TransparencyLevel.info(Model::Amiron300);
        assert_eq!(transparency.writable_when.unwrap().reason, "Only applied in transparency mode.");
        assert_eq!(SettingId::AncLevel.info(Model::Aventho300).writable_when, None);

        // The AVENTHO 300 only reports the play status.
        let play_status = Property::PlayStatus.info(Model::Aventho300);
        assert!(!play_status.access.read && play_status.access.notify);

        assert_eq!(Property::from_id("touch-left-four-taps", Model::Amiron300), Some(Property::TouchControl(Slot::new(Side::Left, Gesture::FourTaps))));
        assert_eq!(Property::from_id("touch-up-single-tap", Model::Amiron300), None);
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
        let mut changes = Changes::new(Model::Aventho300);

        // Remaining times are only reported with battery levels.
        let remaining = types::RemainingTime::Headset { time: Duration::from_secs(3600) };
        assert_eq!(changes.convert(Event::RemainingTime(remaining)), None);

        let battery = changes.convert(Event::Battery(types::Battery::Headset { level: 80 }));
        let Some(Change::Battery(battery)) = battery else { panic!() };
        assert_eq!(battery.levels[0].percent, Some(80));
        assert_eq!(battery.levels[0].remaining, Some(Duration::from_secs(3600)));

        let change = changes.convert(Event::PlayStatus(PlayStatus::Paused));
        let expected = Change::Property { id: PropertyId::from_static("play-status"), value: Some(Value::Choice(1)) };
        assert_eq!(change, Some(expected));

        let change = changes.convert(Event::Setting(SettingValue::AncMode(AncMode::Anc)));
        let expected = Change::Property { id: PropertyId::from_static("anc-mode"), value: Some(Value::Choice(2)) };
        assert_eq!(change, Some(expected));
    }
}
