//! The devices in the generic model of the `headphones-model` crate, for
//! frontends that support devices of different vendors: their description,
//! and conversions of values, battery levels, and events.
//!
//! IDs and names are the ones of this crate, e.g. [`SettingId::name`].
//! Settings that only make sense together, e.g. whether Dolby Atmos is on and
//! whether it tracks the head, are a single property, see [`Property`].

use headphones_model as generic;
use headphones_model::{
    Access, ActionInfo, Change, Choice, ChoiceName, Condition, Description, EqBandInfo, EqPresetCurve, FieldInfo,
    FormFactor, GroupId, GroupInfo, Info, Interruption, Part, Prominence, PropertyId, PropertyInfo, Record,
    Requirement, Value, ValueKind, known,
};

use num_enum::FromPrimitive;

use crate::controls::{Action, Gesture, MediaControl, PlayStatus, Side, Slot, TouchControls, VoicePrompts};
use crate::service::Silence;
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
        let used: Vec<_> = properties.iter().map(|p| &p.info.group)
            .chain(actions.iter().map(|a| &a.info.group))
            .chain(details.iter().map(|f| &f.info.group))
            .flatten()
            .collect();

        let groups = Group::ALL.iter()
            .filter(|group| used.iter().any(|g| *g == group.name()))
            .map(|group| group.info(model))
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
            properties,
            actions,
            monitors: Vec::new(),
            details,
            groups,
        })
    }

    /// Read a property.
    pub async fn read_property(&self, property: Property) -> Result<Value, Error> {
        self.read_properties(&[property]).await.pop().unwrap_or(Err(Error::Unsupported))
    }

    /// Read several properties, in the given order. Properties stored
    /// together, e.g. touch control slots, are read once. If the device does
    /// not respond any more, the remaining ones fail without asking for them.
    pub async fn read_properties(&self, properties: &[Property]) -> Vec<Result<Value, Error>> {
        let mut silence = Silence::default();

        let settings: Vec<_> = properties.iter().flat_map(Property::settings).copied().collect();
        let mut settings = self.get_many_until(&settings, &mut silence).await.into_iter();

        let mut touch_controls: Option<TouchControls> = None;
        let mut voice_prompts: Option<VoicePrompts> = None;

        let mut values = Vec::with_capacity(properties.len());

        for property in properties {
            let value = match *property {
                Property::Setting(_) | Property::AncLevel | Property::DolbyAtmos | Property::Sidetone => {
                    let results = settings.by_ref().take(property.settings().len()).collect();
                    property.combine_results(results)
                },
                Property::TouchControl(slot) => {
                    let action = match &touch_controls {
                        Some(controls) => Ok(controls.get(slot)),
                        None => silence.read(self.reachable_touch_controls()).await
                            .map(|read| touch_controls.insert(read).get(slot)),
                    };

                    action.and_then(|action| action.ok_or(Error::Unavailable))
                        .map(|action| Value::Choice(u8::from(action).into()))
                },
                Property::VoicePrompt(ty) => {
                    let on = match &voice_prompts {
                        Some(prompts) => Ok(prompts.get(ty)),
                        None => silence.read(self.voice_prompts()).await
                            .map(|read| voice_prompts.insert(read).get(ty)),
                    };

                    on.and_then(|on| on.ok_or(Error::Unsupported)).map(Value::Bool)
                },
                Property::CustomEq => silence.read(self.custom_eq()).await
                    .map(|bands| Value::Gains(bands.into_iter().map(|band| band.gain).collect())),
                Property::Name => silence.read(self.name()).await.map(Value::Text),
                Property::PlayStatus => silence.read(self.play_status()).await
                    .map(|status| Value::Choice(u8::from(status).into())),
                Property::AdaptiveAncLevel => silence.read(self.adaptive_anc_level()).await
                    .map(|level| Value::Int(level.into())),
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
            (Property::AncLevel, Value::Choice(n)) => {
                self.set_adaptive_anc_level(level_from(*n, ANC_LEVEL_ADAPTIVE)?).await
            },
            (Property::DolbyAtmos, Value::Choice(n)) => match *n {
                DOLBY_OFF => self.set_dolby(false, false).await,
                DOLBY_FIXED => self.set_dolby(true, false).await,
                DOLBY_HEAD_TRACKING => self.set_dolby(true, true).await,
                _ => Err(Error::InvalidValue),
            },
            (Property::Sidetone, Value::Choice(n)) => self.set_sidetone_level(level_from(*n, SIDETONE_OFF)?).await,
            (Property::CustomEq, Value::Gains(gains)) => self.set_custom_eq(gains).await,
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

    /// Apply a value without storing it, for properties with
    /// [`Access::preview`].
    pub async fn preview_property(&self, property: Property, value: &Value) -> Result<(), Error> {
        match (property, value) {
            (Property::CustomEq, Value::Gains(gains)) => self.preview_custom_eq(gains).await,
            _ => Err(Error::Unsupported),
        }
    }

    /// Run an action, see [`MediaControl::info`]. None of them have a result.
    pub async fn run_action(&self, id: &generic::ActionId) -> Result<Record, Error> {
        let control: MediaControl = id.parse().map_err(|_| Error::Unsupported)?;
        self.media_control(control).await?;

        Ok(Record::new())
    }

    /// Battery levels with the remaining times, if these can be read.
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
        // levels, and whether a bud can be reached is only noticed when these
        // change, so start with the current ones.
        let mut changes = Changes::new(model);
        changes.battery = optional(self.battery().await)?;
        changes.remaining = optional(self.remaining_time().await)?;

        Ok(futures::StreamExt::flat_map(events, move |event| futures::stream::iter(changes.convert(event))))
    }

    /// Firmware versions, serial numbers, and color of the device, as far
    /// as it provides them, see [`details`].
    pub async fn details(&self) -> Result<Record, Error> {
        use types::{Firmware as F, SerialNumbers as S};
        use known::detail::{firmware, serial_number, COLOR};

        let mut details = Record::new();

        if let Some(versions) = optional(self.firmware().await)? {
            let versions = match versions {
                F::Headset { version } => vec![(Part::Device, Some(version))],
                F::Earbuds { left, right, case } => vec![(Part::Left, left), (Part::Right, right), (Part::Case, case)],
            };

            for (part, version) in versions {
                if let Some(version) = version {
                    details.set(firmware(part), Value::Text(version.to_string()));
                }
            }
        }

        if let Some(serials) = optional(self.serial_numbers().await)? {
            let serials = match serials {
                S::Headset { serial } => vec![(Part::Device, Some(serial))],
                S::Earbuds { left, right } => vec![(Part::Left, left), (Part::Right, right)],
            };

            for (part, serial) in serials {
                if let Some(serial) = serial {
                    details.set(serial_number(part), Value::Text(serial));
                }
            }
        }

        let model = self.model().await?;
        if let Some(name) = optional(self.color().await)?.and_then(|info| info.color.name(model)) {
            details.set(COLOR, Value::Text(name.into()));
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

/// Property of a device in the generic model: a setting, several settings
/// that only make sense together, or one of the values with commands of their
/// own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Property {
    Setting(SettingId),

    /// Strength of the noise cancelling, on models with adaptive ANC: a level
    /// or adaptive. Combines [`SettingId::AncLevel`] and
    /// [`SettingId::AdaptiveAnc`].
    AncLevel,

    /// Dolby Atmos: off, or with or without head tracking. Combines
    /// [`SettingId::DolbyAtmos`] and [`SettingId::HeadTracking`].
    DolbyAtmos,

    /// Sidetone, on models with several levels: off or a level. Combines
    /// [`SettingId::Sidetone`] and [`SettingId::SidetoneLevel`].
    Sidetone,

    /// Gains of the custom EQ, see [`Service::custom_eq`].
    CustomEq,

    /// Name of the device, see [`Service::name`].
    Name,

    /// Action of a touch control slot, see
    /// [`Service::reachable_touch_controls`].
    TouchControl(Slot),

    /// Whether a voice prompt type is enabled, see [`VoicePrompts`].
    VoicePrompt(u8),

    /// Playback state of the connected source, see [`Service::play_status`].
    PlayStatus,

    /// Current level of adaptive ANC, see [`Service::adaptive_anc_level`].
    AdaptiveAncLevel,
}

/// Choice of [`Property::AncLevel`] for adaptive ANC. Levels are numbered by
/// themselves.
const ANC_LEVEL_ADAPTIVE: u32 = 0x100;

/// Choice of [`Property::Sidetone`] for no sidetone. Levels are numbered by
/// themselves, and start at one.
const SIDETONE_OFF: u32 = 0;

/// Choices of [`Property::DolbyAtmos`].
const DOLBY_OFF: u32 = 0;
const DOLBY_FIXED: u32 = 1;
const DOLBY_HEAD_TRACKING: u32 = 2;

/// Longest name the app allows, in bytes. The devices accept one more.
pub const NAME_MAX_BYTES: usize = 30;

impl Property {
    /// Properties of the given model, with the given supported settings, in
    /// the order to show them.
    pub fn supported(model: Model, settings: &[SettingId]) -> Vec<Property> {
        let mut properties: Vec<_> = Slot::offered(model).into_iter().map(Property::TouchControl).collect();

        properties.extend(settings.iter().filter_map(|id| Property::for_setting(*id, model)));

        if model.has_custom_eq() {
            properties.push(Property::CustomEq);
        }
        if reports_adaptive_level(model) {
            properties.push(Property::AdaptiveAncLevel);
        }

        properties.extend(VoicePrompts::offered(model).iter().copied().map(Property::VoicePrompt));
        properties.extend([Property::PlayStatus, Property::Name]);
        properties
    }

    /// The property for a setting on the given model. `None` if it is part of
    /// the property for another one.
    fn for_setting(id: SettingId, model: Model) -> Option<Property> {
        let has = |id| SettingId::supported(model).contains(&id);

        match id {
            SettingId::AncLevel if has(SettingId::AdaptiveAnc) => Some(Property::AncLevel),
            SettingId::DolbyAtmos if has(SettingId::HeadTracking) => Some(Property::DolbyAtmos),
            SettingId::Sidetone if has(SettingId::SidetoneLevel) => Some(Property::Sidetone),
            SettingId::AdaptiveAnc | SettingId::HeadTracking | SettingId::SidetoneLevel => None,
            id => Some(Property::Setting(id)),
        }
    }

    /// The settings this consists of. None if it is not based on settings.
    fn settings(&self) -> &[SettingId] {
        match self {
            Self::Setting(id) => std::slice::from_ref(id),
            Self::AncLevel => &[SettingId::AdaptiveAnc, SettingId::AncLevel],
            Self::DolbyAtmos => &[SettingId::DolbyAtmos, SettingId::HeadTracking],
            Self::Sidetone => &[SettingId::Sidetone, SettingId::SidetoneLevel],
            _ => &[],
        }
    }

    /// The value given the values of the settings this consists of, in any
    /// order. `None` if a value that matters is missing.
    fn combine(&self, values: &[SettingValue]) -> Option<Value> {
        use SettingValue as V;

        let is_on = |id: SettingId| values.iter().find(|v| v.id() == id).map(|v| v.to_value() == Value::Bool(true));

        let value = match self {
            Self::Setting(id) => return values.iter().find(|v| v.id() == *id).map(SettingValue::to_value),
            Self::AncLevel => match is_on(SettingId::AdaptiveAnc)? {
                true => ANC_LEVEL_ADAPTIVE,
                false => values.iter().find_map(|v| if let V::AncLevel(l) = v { Some((*l).into()) } else { None })?,
            },
            Self::DolbyAtmos => match is_on(SettingId::DolbyAtmos)? {
                true if is_on(SettingId::HeadTracking)? => DOLBY_HEAD_TRACKING,
                true => DOLBY_FIXED,
                false => DOLBY_OFF,
            },
            Self::Sidetone => match is_on(SettingId::Sidetone)? {
                true => values.iter().find_map(|v| if let V::SidetoneLevel(l) = v { Some((*l).into()) } else { None })?,
                false => SIDETONE_OFF,
            },
            _ => return None,
        };

        Some(Value::Choice(value))
    }

    /// The value given the results of reading the settings this consists of.
    /// Fails if a value that matters could not be read.
    fn combine_results(&self, results: Vec<Result<SettingValue, Error>>) -> Result<Value, Error> {
        let mut values = Vec::new();
        let mut error = None;

        for result in results {
            match result {
                Ok(value) => values.push(value),
                Err(err) => error = error.or(Some(err)),
            }
        }

        self.combine(&values).ok_or_else(|| error.unwrap_or(Error::Unsupported))
    }

    /// The property with the given ID on the given model.
    pub fn from_id(id: &str, model: Model) -> Option<Property> {
        let settings = SettingId::ALL.into_iter().filter_map(|setting| Property::for_setting(setting, model));

        let slots = Side::ALL.into_iter()
            .flat_map(|side| Gesture::ALL.into_iter().map(move |gesture| Slot::new(side, gesture)))
            .map(Property::TouchControl);

        let prompts = (0..0x40).map(Property::VoicePrompt);

        [Property::CustomEq, Property::Name, Property::PlayStatus, Property::AdaptiveAncLevel].into_iter()
            .chain(settings)
            .chain(slots)
            .chain(prompts)
            .find(|property| property.id(model) == id)
    }

    /// ID of this property on the given model, a well-known one where it
    /// applies. Voice prompt types are named differently per model.
    pub fn id(&self, model: Model) -> PropertyId {
        let id = match self {
            Self::Setting(id) => return id.id(),
            Self::AncLevel => return SettingId::AncLevel.id(),
            Self::DolbyAtmos => return SettingId::DolbyAtmos.id(),
            Self::Sidetone => return SettingId::Sidetone.id(),
            Self::CustomEq => return known::property::CUSTOM_EQ,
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
        let property = |info, kind, access| PropertyInfo::new(self.id(model), info, kind, access);

        let info = |label: &str, description: &str, group: Group| {
            Info::new(label).description(description).group(group.id())
        };

        match self {
            Self::Setting(id) => id.info(model),
            Self::AncLevel => {
                let auto = Choice {
                    description: Some("Adjust the level to the surroundings.".into()),
                    ..named_choice(ANC_LEVEL_ADAPTIVE, "auto", "Auto")
                };

                PropertyInfo {
                    kind: ValueKind::Choice(std::iter::once(auto).chain(levels(SettingId::AncLevel, model)).collect()),
                    affects: reports_adaptive_level(model)
                        .then(|| Property::AdaptiveAncLevel.id(model))
                        .into_iter()
                        .collect(),
                    ..SettingId::AncLevel.info(model)
                }
            },
            Self::DolbyAtmos => {
                let fixed = Choice {
                    description: Some("The sound moves along with your head.".into()),
                    ..named_choice(DOLBY_FIXED, "fixed", "Fixed")
                };

                let head_tracking = Choice {
                    description: Some("The sound stays in place when you turn your head.".into()),
                    ..named_choice(DOLBY_HEAD_TRACKING, "head-tracking", "Head tracking")
                };

                PropertyInfo {
                    kind: ValueKind::Choice(vec![named_choice(DOLBY_OFF, "off", "Off"), fixed, head_tracking]),
                    ..SettingId::DolbyAtmos.info(model)
                }
            },
            Self::Sidetone => {
                let off = named_choice(SIDETONE_OFF, "off", "Off");

                PropertyInfo {
                    kind: ValueKind::Choice(
                        std::iter::once(off).chain(levels(SettingId::SidetoneLevel, model)).collect(),
                    ),
                    ..SettingId::Sidetone.info(model)
                }
            },
            Self::CustomEq => PropertyInfo {
                affects: vec![SettingId::EqPreset.id()],
                // Each bud stores the curve.
                writable_when: (model == Model::Amiron300).then(both_buds),
                previewable_when: model.can_preview_custom_eq().then(|| Requirement {
                    condition: while_set(SettingValue::EqPreset(EqPreset::Custom)),
                    reason: "The custom EQ is not selected.".into(),
                }),
                ..property(
                    info("Custom EQ", "Gains of the custom EQ. Changing them selects it.", Group::Equalizer)
                        .prominence(Prominence::Main),
                    ValueKind::Gains {
                        bands: model.custom_eq_frequencies().unwrap_or_default().iter()
                            .copied()
                            .map(EqBandInfo::with_frequency)
                            .collect(),
                        min: *eq::GAIN_RANGE.start(),
                        max: *eq::GAIN_RANGE.end(),
                        step: Some(eq::GAIN_STEP),
                        presets: EqPreset::ALL.iter()
                            .filter_map(|preset| Some(EqPresetCurve {
                                preset: ChoiceName::from_static(preset.as_str()),
                                gains: model.eq_preset_gains(*preset)?.to_vec(),
                            }))
                            .collect(),
                    },
                    Access::SETTING.preview(model.can_preview_custom_eq()),
                )
            },
            Self::Name => PropertyInfo {
                // Refused if one of the buds cannot be reached, see
                // `Service::set_name`.
                writable_when: (model == Model::Amiron300).then(both_buds),
                interruption: (model == Model::Amiron300).then_some(Interruption::Reconnect),
                ..property(
                    info("Name", "Name of the device, as shown when connecting to it.", Group::Device),
                    ValueKind::Text { min_bytes: 1, max_bytes: Some(NAME_MAX_BYTES as u32) },
                    Access::SETTING,
                )
            },
            Self::TouchControl(slot) => {
                let actions = slot.gesture.offered_actions(model).iter()
                    .map(|action| named_choice(u8::from(*action).into(), action.as_str(), action.label()))
                    .collect();

                let info = info(slot.gesture.label(), "Action for this gesture on this side.", Group::TouchControls);

                let info = match slot.side {
                    Side::Left => info.part(Part::Left),
                    Side::Right => info.part(Part::Right),
                    Side::Unknown(_) => info,
                };

                PropertyInfo {
                    // The actions of both buds are written at once.
                    writable_when: (model == Model::Amiron300).then(both_buds),
                    ..property(info, ValueKind::Choice(actions), Access::SETTING)
                }
            },
            Self::VoicePrompt(ty) => {
                let label = VoicePrompts::label(model, *ty).map(Into::into).unwrap_or_else(|| format!("Type {ty}"));

                let info = Info {
                    heading: VoicePrompts::heading(model, *ty).map(Into::into),
                    ..info(&label, "Whether this voice prompt is played.", Group::VoicePrompts)
                };

                property(
                    info.prominence(Prominence::Detail)
                        .relevant_when(while_set(SettingValue::VoicePrompts(true))),
                    ValueKind::Switch,
                    Access::SETTING,
                )
            },
            Self::PlayStatus => {
                let states = PlayStatus::ALL.iter()
                    .map(|status| named_choice(u8::from(*status).into(), status.as_str(), status.label()))
                    .collect();

                // Only the AMIRON 300 reports the right state when reading.
                let access = Access::STATE.notify(true);
                let access = Access { read: model == Model::Amiron300, ..access };

                property(
                    info(
                        "Playback",
                        "Whether the connected source is playing, if it reports this.",
                        Group::Playback,
                    ).prominence(Prominence::Detail),
                    ValueKind::Choice(states),
                    access,
                )
            },
            Self::AdaptiveAncLevel => property(
                info(
                    "Adaptive noise cancelling level",
                    "Current level of adaptive noise cancelling, zero when not in noise cancelling mode.",
                    Group::NoiseControl,
                ).prominence(Prominence::Main).relevant_when(Condition::All(vec![
                    while_set(SettingValue::AncMode(AncMode::Anc)),
                    Condition::is(Property::AncLevel.id(model), Value::Choice(ANC_LEVEL_ADAPTIVE)),
                ])),
                ValueKind::Int { min: Some(0), max: None, unit: None },
                Access::STATE.notify(true),
            ),
        }
    }
}

/// Whether the model is known to have [`Property::AdaptiveAncLevel`].
fn reports_adaptive_level(model: Model) -> bool {
    model == Model::Amiron300
}

/// Condition that a setting has the given value.
fn while_set(value: SettingValue) -> Condition {
    Condition::is(value.id().id(), value.to_value())
}

/// Choice with a name and label fixed in this crate.
fn named_choice(number: u32, name: &'static str, label: &str) -> Choice {
    Choice { number, name: ChoiceName::from_static(name), label: label.into(), description: None, read_only: false }
}

/// The levels of a setting on the given model as choices, for combining them
/// with others.
fn levels(id: SettingId, model: Model) -> impl Iterator<Item = Choice> {
    let range = match id.values(model) {
        Values::Range(range) => Some(range),
        _ => None,
    };

    range.into_iter().flatten().map(|level| Choice {
        number: level.into(),
        name: ChoiceName::new(level.to_string()).expect("numbers are valid names"),
        label: level.to_string(),
        description: None,
        read_only: false,
    })
}

/// The level of a choice, see [`levels`], or `None` for the other one that it
/// is combined with.
fn level_from(number: u32, other: u32) -> Result<Option<u8>, Error> {
    if number == other {
        Ok(None)
    } else {
        u8::try_from(number).map(Some).map_err(|_| Error::InvalidValue)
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
            info: Info::new(self.label())
                .description(self.description())
                .group(Group::Playback.id())
                .prominence(Prominence::Detail),
            params: Vec::new(),
            result: Vec::new(),
            duration: None,
            recovery: None,
        }
    }
}


/// Requirement for settings that can only be changed on both buds at once.
fn both_buds() -> Requirement {
    Requirement { condition: Condition::both_buds(), reason: "Needs both earbuds.".into() }
}

/// Name of an ANC mode within a sentence, e.g. "noise cancelling".
fn mode_label(mode: AncMode) -> String {
    SettingValue::AncMode(mode).label().to_lowercase()
}

/// Treat information that the device does not provide, or that cannot be read,
/// as missing, which should not prevent showing the rest. Only fails if the
/// connection has been lost.
fn optional<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::Unsupported) => Ok(None),
        Err(err) if err.is_connection_lost() => Err(err),
        Err(err) => {
            tracing::warn!("skipping optional information: {err}");
            Ok(None)
        },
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
            Error::Unavailable => return Self::Unavailable,
            err if err.is_connection_lost() => Class::Lost,
            err if err.is_timeout() => Class::NoResponse,
            Error::Gaia(gaia::Error::Rejected(_))
            | Error::NotApplied { .. }
            | Error::RequiresMode { .. }
            | Error::Peq(airoha::peq::Error::NoPartner) => Class::Rejected,
            Error::Race(race) | Error::Peq(airoha::peq::Error::Race(race)) => match race {
                R::Status { .. } => Class::Rejected,
                _ => Class::Other,
            },
            Error::Gaia(_) | Error::InvalidPayload { .. } | Error::Peq(_) => Class::Other,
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
            Self::Equalizer => known::group::EQUALIZER,
            Self::Sound => known::group::SOUND,
            Self::TouchControls => known::group::TOUCH_CONTROLS,
            Self::Wearing => known::group::WEARING,
            Self::Calls => known::group::CALLS,
            Self::VoicePrompts => known::group::VOICE_PROMPTS,
            Self::Playback => known::group::PLAYBACK,
            Self::Device => known::group::DEVICE,
            Self::Firmware => known::group::FIRMWARE,
            Self::SerialNumbers => known::group::SERIAL_NUMBERS,
            Self::Hardware => known::group::HARDWARE,
        }
    }

    /// Description of this group on the given model.
    pub fn info(&self, model: Model) -> GroupInfo {
        GroupInfo { id: self.id(), label: self.label(model).into(), description: None }
    }
}


impl SettingId {
    /// ID of this setting, a well-known one where it applies.
    pub fn id(&self) -> PropertyId {
        match self {
            Self::AncMode => known::property::ANC_MODE,
            Self::LowLatency => known::property::LOW_LATENCY,
            Self::EqPreset => known::property::EQ_PRESET,
            id => PropertyId::from_static(id.name()),
        }
    }

    /// Description of this setting on the given model.
    pub fn info(&self, model: Model) -> PropertyInfo {
        let access = Access::SETTING.notify(self.notifies(model));

        let info = Info {
            prominence: self.prominence(),
            relevant_when: self.relevant_when(),
            ..Info::new(self.label()).description(self.description()).group(self.group(model).id())
        };

        PropertyInfo {
            interruption: self.disconnects(model).then_some(match self {
                Self::VoicePromptLanguage => Interruption::Restart,
                _ => Interruption::Reconnect,
            }),
            writable_when: match (self, model) {
                // The device does not switch while a bud cannot be reached.
                (Self::AncMode, Model::Amiron300) => Some(both_buds()),
                // Otherwise, a bud that cannot be reached keeps the previous
                // one, also once it is back.
                (Self::EqPreset, Model::Amiron300) => Some(both_buds()),
                _ => self.required_mode(model).map(|mode| Requirement {
                    condition: while_set(SettingValue::AncMode(mode)),
                    reason: format!("Only applied in {} mode.", mode_label(mode)),
                }),
            },
            ..PropertyInfo::new(self.id(), info, self.kind(model), access)
        }
    }

    /// How prominently to show this setting.
    fn prominence(&self) -> Prominence {
        match self {
            Self::AncMode
            | Self::AncLevel
            | Self::AdaptiveAnc
            | Self::TransparencyLevel
            | Self::WindNoiseReduction
            | Self::EqPreset => Prominence::Main,
            _ => Prominence::Normal,
        }
    }

    /// Condition under which this setting is of any use.
    fn relevant_when(&self) -> Option<Condition> {
        let value = match self {
            Self::AncLevel | Self::AdaptiveAnc | Self::WindNoiseReduction => SettingValue::AncMode(AncMode::Anc),
            Self::TransparencyLevel => SettingValue::AncMode(AncMode::Transparency),
            Self::VoicePromptLanguage => SettingValue::VoicePrompts(true),
            _ => return None,
        };

        Some(while_set(value))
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


/// Battery levels with the remaining times, if known. The AMIRON 300 may
/// report a time for a bud that cannot be reached, which is left out.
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
                level(Part::Left, left, left.and(left_time)),
                level(Part::Right, right, right.and(right_time)),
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

    /// The changes for an event, if any.
    ///
    /// Some values cannot be read, or are different, while a bud cannot be
    /// reached. The device does not report them, so everything has to be read
    /// again when that changes.
    pub fn convert(&mut self, event: Event) -> Vec<Change> {
        let reachable = |battery: types::Battery| Side::ALL.map(|side| battery.is_reachable(side));

        let before = self.battery.map(reachable);
        let change = self.change(event);
        let after = self.battery.map(reachable);

        let missed = (before.is_some() && before != after).then_some(Change::Missed);
        change.into_iter().chain(missed).collect()
    }

    fn change(&mut self, event: Event) -> Option<Change> {
        let change = match event {
            Event::Battery(battery) => {
                self.battery = Some(battery);
                Change::Battery(battery_levels(battery, self.remaining))
            },
            Event::RemainingTime(remaining) => {
                self.remaining = Some(remaining);
                Change::Battery(battery_levels(self.battery?, self.remaining))
            },
            Event::Setting(value) => return self.setting(value),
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

    /// The change of the property that a setting belongs to. If the property
    /// consists of several settings and this one alone does not tell its
    /// value, that is not known any more.
    fn setting(&self, value: SettingValue) -> Option<Change> {
        let property = SettingId::ALL.into_iter()
            .filter_map(|id| Property::for_setting(id, self.model))
            .find(|property| property.settings().contains(&value.id()))?;

        Some(Change::Property { id: property.id(self.model), value: property.combine(&[value]) })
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

        // The custom EQ can be selected.
        let custom = SettingId::EqPreset.info(Model::Amiron300).kind.choice_named(&known::choice::CUSTOM).unwrap().number;
        assert_eq!(Value::Choice(custom), SettingValue::EqPreset(EqPreset::Custom).to_value());

        // The custom EQ can be set to the curve of each preset.
        for (model, count) in [(Model::Amiron300, 6), (Model::Aventho300, 0)] {
            let preset = SettingId::EqPreset.info(model).kind;
            let custom = Property::CustomEq.info(model).kind;
            let ValueKind::Gains { presets, .. } = &custom else { panic!() };

            assert_eq!(presets.len(), count);
            for curve in presets {
                assert!(preset.choice_named(&curve.preset).is_some(), "{}", curve.preset);
                assert!(custom.accepts(&Value::Gains(curve.gains.clone())), "{}", curve.preset);
            }
        }

        // The noise control mode can be used without knowing the vendor.
        for model in MODELS {
            use known::choice::{ANC, OFF, TRANSPARENCY};

            let kind = SettingId::AncMode.info(model).kind;
            for (name, mode) in [(OFF, AncMode::Off), (ANC, AncMode::Anc), (TRANSPARENCY, AncMode::Transparency)] {
                let number = kind.choice_named(&name).unwrap().number;
                assert_eq!(Value::Choice(number), SettingValue::AncMode(mode).to_value());
            }
        }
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

        // Changing touch controls of one bud also writes those of the other.
        let touch = Property::from_id("touch-left-double-tap", Model::Amiron300).unwrap().info(Model::Amiron300);
        assert_eq!(touch.writable_when.unwrap().condition, Condition::both_buds());

        // The EQ preset is only applied to the buds that can be reached, and
        // the ANC mode not at all if one of them cannot.
        for id in [SettingId::EqPreset, SettingId::AncMode] {
            assert_eq!(id.info(Model::Amiron300).writable_when.unwrap().condition, Condition::both_buds());
            assert!(id.info(Model::Aventho300).writable_when.is_none());
        }

        // The many voice prompts are split up, keeping related ones together.
        let mut headings: Vec<_> = amiron.iter()
            .filter(|p| matches!(p, Property::VoicePrompt(_)))
            .map(|p| p.info(Model::Amiron300).info.heading.expect("no heading"))
            .collect();
        headings.dedup();
        assert_eq!(headings, ["Power", "Noise control", "Connection", "Volume", "Touches"]);

        // The name is limited to what the app allows, and restarts the AMIRON 300.
        let name = Property::Name.info(Model::Amiron300);
        assert_eq!(name.interruption, Some(Interruption::Reconnect));
        assert_eq!(name.writable_when.unwrap().condition, Condition::both_buds());
        assert_eq!(Property::Name.info(Model::Aventho300).writable_when, None);
        assert!(!name.kind.contains(&Value::Text("x".repeat(31))));

        // The levels of the AMIRON 300 can only be changed in their mode.
        let mode = |mode| move |id: &PropertyId| (*id == known::property::ANC_MODE).then(|| SettingValue::AncMode(mode).to_value());

        let level = Property::AncLevel.info(Model::Amiron300);
        assert_eq!(level.blocked_by(&mode(AncMode::Anc), None), None);
        assert_eq!(level.blocked_by(&mode(AncMode::Off), None), Some("Only applied in noise cancelling mode."));
        assert!(level.info.is_relevant(&mode(AncMode::Anc), None) && !level.info.is_relevant(&mode(AncMode::Off), None));

        let transparency = SettingId::TransparencyLevel.info(Model::Amiron300);
        assert_eq!(transparency.blocked_by(&mode(AncMode::Anc), None), Some("Only applied in transparency mode."));

        // Its custom EQ is stored on both buds.
        let battery = |left| {
            let battery = types::Battery::Earbuds { left, right: Some(100), case: Some(70) };
            battery_levels(battery, None)
        };
        let eq = Property::CustomEq.info(Model::Amiron300);
        assert_eq!(eq.blocked_by(&|_| None, Some(&battery(None))), Some("Needs both earbuds."));
        assert_eq!(eq.blocked_by(&|_| None, Some(&battery(Some(80)))), None);
        assert_eq!(Property::CustomEq.info(Model::Aventho300).writable_when, None);

        // The levels of the AVENTHO 300 can always be changed, but only matter in
        // their mode.
        let level = SettingId::AncLevel.info(Model::Aventho300);
        assert_eq!(level.writable_when, None);
        assert!(!level.info.is_relevant(&mode(AncMode::Off), None));

        // The AVENTHO 300 only reports the play status.
        let play_status = Property::PlayStatus.info(Model::Aventho300);
        assert!(!play_status.access.read && play_status.access.notify);

        assert_eq!(Property::from_id("touch-left-four-taps", Model::Amiron300), Some(Property::TouchControl(Slot::new(Side::Left, Gesture::FourTaps))));
        assert_eq!(Property::from_id("touch-up-single-tap", Model::Amiron300), None);
    }

    /// Conditions and side effects refer to properties of the same model, and
    /// to values these offer.
    #[test]
    fn test_references() {
        fn check(condition: &Condition, properties: &[PropertyInfo]) {
            match condition {
                Condition::Is { property, values } => {
                    let property = properties.iter().find(|p| p.id == *property).unwrap();
                    assert!(values.iter().all(|v| property.kind.contains(v)), "{}", property.id);
                },
                Condition::Available(_) => {},
                Condition::All(conditions) | Condition::Any(conditions) => {
                    conditions.iter().for_each(|c| check(c, properties));
                },
            }
        }

        for model in MODELS {
            let properties: Vec<_> = Property::supported(model, SettingId::supported(model)).iter()
                .map(|p| p.info(model))
                .collect();

            for property in &properties {
                let conditions = property.info.relevant_when.iter()
                    .chain(property.writable_when.iter().map(|r| &r.condition));

                conditions.for_each(|c| check(c, &properties));
                assert!(property.affects.iter().all(|id| properties.iter().any(|p| p.id == *id)), "{}", property.id);
            }
        }
    }

    /// What frontends show, by prominence and group.
    #[test]
    fn test_layout() {
        fn layout(model: Model, prominence: Prominence) -> Vec<(&'static str, Vec<String>)> {
            let properties = Property::supported(model, SettingId::supported(model));
            let properties: Vec<_> = properties.iter().map(|p| p.info(model)).collect();

            // Everything has a group.
            assert!(properties.iter().all(|p| p.info.group.is_some()));

            Group::ALL.iter()
                .map(|group| {
                    let labels = properties.iter()
                        .filter(|p| p.info.group == Some(group.id()) && p.info.prominence == prominence)
                        .map(|p| p.info.title())
                        .collect::<Vec<_>>();
                    (group.label(model), labels)
                })
                .filter(|(_, labels)| !labels.is_empty())
                .collect()
        }

        fn check(actual: Vec<(&str, Vec<String>)>, expected: &[(&str, &[&str])]) {
            let actual: Vec<_> = actual.iter()
                .map(|(group, labels)| (*group, labels.iter().map(String::as_str).collect::<Vec<_>>()))
                .collect();
            let expected: Vec<_> = expected.iter().map(|(group, labels)| (*group, labels.to_vec())).collect();
            assert_eq!(actual, expected);
        }

        const WEARING: (&str, &[&str]) = (
            "Wear detection",
            &["Auto play/pause", "Auto answer/end calls", "Disable touch controls when not worn"],
        );

        check(layout(Model::Amiron300, Prominence::Main), &[
            ("Noise control", &[
                "Noise control", "Noise cancelling level", "Transparency level", "Wind noise reduction",
                "Adaptive noise cancelling level",
            ]),
            ("Equalizer", &["EQ preset", "Custom EQ"]),
        ]);

        check(layout(Model::Amiron300, Prominence::Normal), &[
            ("Sound", &["Low latency mode", "LDAC"]),
            ("Touch controls", &[
                "Tap (left bud)", "Double tap (left bud)", "Triple tap (left bud)", "Touch and hold (left bud)",
                "Tap, then hold (left bud)", "Tap (right bud)", "Double tap (right bud)", "Triple tap (right bud)",
                "Touch and hold (right bud)", "Tap, then hold (right bud)", "Voice assistant",
            ]),
            WEARING,
            ("Calls", &["Sidetone"]),
            ("Voice prompts", &["Voice prompts", "Language"]),
            ("Earbuds", &["Auto power-off", "Name"]),
        ]);

        check(layout(Model::Aventho300, Prominence::Main), &[
            ("Noise control", &["Noise control", "Noise cancelling level", "Transparency level"]),
            ("Equalizer", &["EQ preset", "Custom EQ"]),
        ]);

        check(layout(Model::Aventho300, Prominence::Normal), &[
            ("Sound", &["Dolby Atmos"]),
            WEARING,
            ("Calls", &["Sidetone"]),
            ("Voice prompts", &["Voice prompts", "Language"]),
            ("Headphones", &["Voice assistant", "LED brightness", "Auto power-off", "Name"]),
        ]);
    }

    #[test]
    fn test_combined() {
        use SettingValue as V;

        let format = |property: Property, model, values: &[SettingValue]| {
            let info = property.info(model);
            property.combine(values).map(|value| {
                assert!(info.kind.accepts(&value), "{value:?}");
                info.format(&value)
            })
        };

        let anc = |values: &[SettingValue]| format(Property::AncLevel, Model::Amiron300, values);
        assert_eq!(anc(&[V::AdaptiveAnc(true), V::AncLevel(3)]).as_deref(), Some("auto"));
        assert_eq!(anc(&[V::AncLevel(3), V::AdaptiveAnc(false)]).as_deref(), Some("3"));
        assert_eq!(anc(&[V::AdaptiveAnc(false), V::AncLevel(0)]).as_deref(), Some("0"));

        // The level does not matter while adaptive, but does otherwise.
        assert_eq!(anc(&[V::AdaptiveAnc(true)]).as_deref(), Some("auto"));
        assert_eq!(anc(&[V::AdaptiveAnc(false)]), None);
        assert_eq!(anc(&[V::AncLevel(3)]), None);

        let dolby = |values: &[SettingValue]| format(Property::DolbyAtmos, Model::Aventho300, values);
        assert_eq!(dolby(&[V::DolbyAtmos(false), V::HeadTracking(true)]).as_deref(), Some("off"));
        assert_eq!(dolby(&[V::DolbyAtmos(true), V::HeadTracking(false)]).as_deref(), Some("fixed"));
        assert_eq!(dolby(&[V::DolbyAtmos(true), V::HeadTracking(true)]).as_deref(), Some("head-tracking"));

        let sidetone = |values: &[SettingValue]| format(Property::Sidetone, Model::Aventho300, values);
        assert_eq!(sidetone(&[V::Sidetone(false), V::SidetoneLevel(3)]).as_deref(), Some("off"));
        assert_eq!(sidetone(&[V::Sidetone(true), V::SidetoneLevel(3)]).as_deref(), Some("3"));

        // Only combined on models that have both, and not available on their own.
        let ids = |model| {
            let properties = Property::supported(model, SettingId::supported(model));
            properties.iter().map(|p| p.id(model).to_string()).collect::<Vec<_>>()
        };
        for id in ["adaptive-anc", "head-tracking", "sidetone-level"] {
            assert!(MODELS.iter().all(|model| !ids(*model).iter().any(|i| i == id)), "{id}");
            assert_eq!(Property::from_id(id, Model::Unknown(0)), None);
        }
        assert_eq!(Property::from_id("sidetone", Model::Amiron300), Some(Property::Setting(SettingId::Sidetone)));
        assert_eq!(Property::from_id("sidetone", Model::Aventho300), Some(Property::Sidetone));
        assert_eq!(Property::from_id("anc-level", Model::Aventho300), Some(Property::Setting(SettingId::AncLevel)));

        // Errors only matter if the value depends on them.
        let result = Property::Sidetone.combine_results(vec![Ok(V::Sidetone(false)), Err(Error::Unsupported)]);
        assert!(matches!(result, Ok(Value::Choice(SIDETONE_OFF))));
        let result = Property::Sidetone.combine_results(vec![Ok(V::Sidetone(true)), Err(Error::InvalidValue)]);
        assert!(matches!(result, Err(Error::InvalidValue)));

        assert!(matches!(level_from(3, ANC_LEVEL_ADAPTIVE), Ok(Some(3))));
        assert!(matches!(level_from(ANC_LEVEL_ADAPTIVE, ANC_LEVEL_ADAPTIVE), Ok(None)));
        assert!(matches!(level_from(300, ANC_LEVEL_ADAPTIVE), Err(Error::InvalidValue)));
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

    /// As reported when connecting while the left bud is in the closed case.
    #[test]
    fn test_battery_unreachable() {
        let time = Some(Duration::from_secs(10 * 3600));
        let battery = types::Battery::Earbuds { left: None, right: Some(100), case: Some(70) };
        let battery = battery_levels(battery, Some(types::RemainingTime::Earbuds { left: time, right: time }));

        let remaining: Vec<_> = battery.levels.iter().map(|l| (l.part, l.remaining)).collect();
        assert_eq!(remaining, [(Part::Left, None), (Part::Right, time), (Part::Case, None)]);
    }

    #[test]
    fn test_changes() {
        let mut changes = Changes::new(Model::Aventho300);

        // Remaining times are only reported with battery levels.
        let remaining = types::RemainingTime::Headset { time: Duration::from_secs(3600) };
        assert_eq!(changes.convert(Event::RemainingTime(remaining)), []);

        let battery = changes.convert(Event::Battery(types::Battery::Headset { level: 80 }));
        let [Change::Battery(battery)] = &battery[..] else { panic!() };
        assert_eq!(battery.levels[0].percent, Some(80));
        assert_eq!(battery.levels[0].remaining, Some(Duration::from_secs(3600)));

        let change = changes.convert(Event::PlayStatus(PlayStatus::Paused));
        let expected = Change::Property { id: PropertyId::from_static("play-status"), value: Some(Value::Choice(1)) };
        assert_eq!(change, [expected]);

        let change = changes.convert(Event::Setting(SettingValue::AncMode(AncMode::Anc)));
        let expected = Change::Property { id: PropertyId::from_static("anc-mode"), value: Some(Value::Choice(2)) };
        assert_eq!(change, [expected]);

        // One of several settings only tells the value in some cases.
        let sidetone = |value| [Change::Property { id: PropertyId::from_static("sidetone"), value }];
        let change = changes.convert(Event::Setting(SettingValue::Sidetone(false)));
        assert_eq!(change, sidetone(Some(Value::Choice(SIDETONE_OFF))));
        let change = changes.convert(Event::Setting(SettingValue::Sidetone(true)));
        assert_eq!(change, sidetone(None));
    }

    /// Everything is read again when a bud is put into the case, or taken out.
    #[test]
    fn test_changes_unreachable() {
        let mut changes = Changes::new(Model::Amiron300);
        let mut missed = |left, right| {
            let event = Event::Battery(types::Battery::Earbuds { left, right, case: Some(70) });
            let changes = changes.convert(event);
            assert!(matches!(changes[0], Change::Battery(_)));
            changes[1..] == [Change::Missed]
        };

        // Not known before.
        assert!(!missed(Some(100), None));
        assert!(!missed(Some(90), None));

        assert!(missed(Some(90), Some(100)));
        assert!(!missed(Some(80), Some(90)));
        assert!(missed(None, Some(90)));
    }
}
