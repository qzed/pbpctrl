//! High-level access to information, settings, and events.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

use futures::{Stream, StreamExt};

use gaia::{ClientHandle, CommandId, Packet, PacketKind};
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::controls::{Action, MediaControl, PlayStatus, Side, Slot, TouchControls, VoicePrompts};
use crate::settings::{InvalidValue, SettingId, SettingValue};
use crate::types::{
    AncMode, Battery, ColorInfo, EqPreset, Firmware, InvalidPayload, Model, RemainingTime, SerialNumbers,
};
use crate::{eq, FEATURE, VENDOR};


/// Commands for reading information, i.e. not settings.
mod cmd {
    pub const DEVICE_TYPE: u8 = 0x00;
    pub const REGISTER_NOTIFICATIONS: u8 = 0x01;
    pub const SERIAL_NUMBERS: u8 = 0x02;
    pub const FEATURE_VERSION: u8 = 0x03;
    pub const BATTERY: u8 = 0x06;
    pub const FIRMWARE_VERSIONS: u8 = 0x14;
    pub const COLOR: u8 = 0x15;
    pub const ADAPTIVE_ANC_LEVEL: u8 = 0x36;
    pub const REMAINING_TIME: u8 = 0x41;
    pub const MEDIA_CONTROL: u8 = 0x48;
    pub const PLAY_STATUS: u8 = 0x49;
    pub const NAME: u8 = 0x4a;
    pub const SET_NAME: u8 = 0x4b;
    pub const TOUCH_CONTROLS: u8 = 0x59;
    pub const SET_TOUCH_CONTROLS: u8 = 0x5a;
    pub const VOICE_PROMPTS: u8 = 0x66;
    pub const SET_VOICE_PROMPTS: u8 = 0x67;
}

/// Time after writing the ANC mode during which it must not be read, on
/// devices other than the AVENTHO 300.
///
/// On the AMIRON 300, reading the mode returns the new one about 2.3 seconds
/// after the write has been acknowledged, and the previous one before that.
/// Reading it within the first 0.7 to 1 second cancels the switch. The AVENTHO
/// 300 switches within 0.5 to 1 second and reports the new mode via
/// notification, and reading it early does not interfere.
pub const ANC_MODE_SETTLE_TIME: Duration = Duration::from_millis(2500);

/// Minimum time to wait for a response, see [`Service::media_control`].
const MEDIA_CONTROL_TIMEOUT: Duration = Duration::from_secs(10);


/// Error returned by [`Service`] operations.
#[derive(Debug)]
pub enum Error {
    /// Communication with the device failed.
    Gaia(gaia::Error),

    /// The device sent a payload that could not be decoded.
    InvalidPayload { command: u8, payload: Bytes },

    /// The value or command cannot be sent to the device.
    InvalidValue,

    /// RACE communication with the device failed.
    Race(airoha::race::Error),

    /// The PEQ configuration of the device could not be processed.
    Peq(airoha::peq::Error),

    /// The operation is not supported by this model or connection.
    Unsupported,

    /// Not possible while a bud cannot be reached, e.g. in the closed case.
    Unavailable,

    /// The device did not apply the value and kept the given one, e.g. the
    /// AMIRON 300 does not switch the ANC mode while a bud is not worn.
    NotApplied { current: SettingValue },

    /// The device only applies the setting in the given ANC mode, see
    /// [`SettingId::required_mode`].
    RequiresMode { required: AncMode },
}

impl Error {
    /// Whether the connection has been lost, so that no other operation can
    /// succeed either.
    pub fn is_connection_lost(&self) -> bool {
        matches!(
            self,
            Self::Gaia(gaia::Error::Disconnected | gaia::Error::Aborted | gaia::Error::Io(_))
            | Self::Race(airoha::race::Error::Disconnected)
            | Self::Peq(airoha::peq::Error::Race(airoha::race::Error::Disconnected))
        )
    }

    /// Whether the device did not respond in time. The connection may still
    /// work.
    pub fn is_timeout(&self) -> bool {
        matches!(
            self,
            Self::Gaia(gaia::Error::Timeout)
            | Self::Race(airoha::race::Error::Timeout)
            | Self::Peq(airoha::peq::Error::Race(airoha::race::Error::Timeout))
        )
    }
}

/// Used when reading several values, to not wait for each of them if the
/// device does not respond any more.
#[derive(Debug, Default)]
pub(crate) struct Silence {
    /// Number of consecutive reads without response.
    count: u32,
}

impl Silence {
    /// Number of reads without response after which others are not tried.
    const LIMIT: u32 = 2;

    /// Read something, or fail as if it timed out if the last ones did.
    pub async fn read<T>(&mut self, read: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
        if self.count >= Self::LIMIT {
            return Err(Error::Gaia(gaia::Error::Timeout));
        }

        let result = read.await;

        match &result {
            Err(err) if err.is_timeout() => self.count += 1,
            // Not even asked.
            Err(Error::Unsupported) => {},
            _ => self.count = 0,
        }

        result
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gaia(e) => write!(f, "{e}"),
            Self::InvalidPayload { command, payload } => {
                write!(f, "invalid payload for command 0x{command:02x}: {payload:02x?}")
            },
            Self::InvalidValue => write!(f, "invalid value"),
            Self::Race(e) => write!(f, "{e}"),
            Self::Peq(e) => write!(f, "{e}"),
            Self::Unsupported => write!(f, "not supported by this model or connection"),
            Self::Unavailable => write!(f, "a bud cannot be reached"),
            Self::NotApplied { current } => write!(f, "the device did not apply the value, it is still {current}"),
            Self::RequiresMode { required } => write!(f, "only applied while the ANC mode is {required}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        // These errors are shown as they are, so continue with their sources.
        match self {
            Self::Gaia(e) => e.source(),
            Self::Race(e) => e.source(),
            Self::Peq(e) => e.source(),
            _ => None,
        }
    }
}

impl From<gaia::Error> for Error {
    fn from(e: gaia::Error) -> Self {
        Self::Gaia(e)
    }
}

impl From<airoha::race::Error> for Error {
    fn from(e: airoha::race::Error) -> Self {
        Self::Race(e)
    }
}

impl From<airoha::peq::Error> for Error {
    fn from(e: airoha::peq::Error) -> Self {
        Self::Peq(e)
    }
}

impl From<InvalidValue> for Error {
    fn from(_: InvalidValue) -> Self {
        Self::InvalidValue
    }
}


/// Event sent by the device.
///
/// The AVENTHO 300 only sends notifications after registering for them, which
/// [`Service::events`] does. Devices send battery and
/// remaining time periodically, and settings when they are changed on the
/// device itself (e.g. the ANC mode via touch controls). The AVENTHO 300 also
/// reports ANC mode changes made via [`Service::set`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Battery(Battery),
    RemainingTime(RemainingTime),

    /// Current level of adaptive ANC. Changes after entering or leaving ANC
    /// mode if adaptive ANC is enabled, zero when not in ANC mode.
    AdaptiveAncLevel(u8),

    /// Playback state of the connected source, see [`PlayStatus`].
    PlayStatus(PlayStatus),

    /// A setting has been changed.
    Setting(SettingValue),

    /// Notification that could not be decoded.
    Unknown { command: u8, payload: Bytes },
}

impl Event {
    /// Decode a notification. Notifications for commands holding multiple
    /// settings produce one event for each of them.
    fn decode(command: u8, payload: Bytes) -> Vec<Self> {
        let event = match command {
            cmd::BATTERY => Battery::decode(&payload).map(Self::Battery),
            cmd::REMAINING_TIME => RemainingTime::decode(&payload).map(Self::RemainingTime),
            cmd::ADAPTIVE_ANC_LEVEL => single_byte(&payload).map(Self::AdaptiveAncLevel),
            cmd::PLAY_STATUS => PlayStatus::decode(&payload).map(Self::PlayStatus),
            _ => {
                let events: Vec<_> = SettingId::for_read_command(command)
                    .filter_map(|id| id.decode(&payload).ok())
                    .map(Self::Setting)
                    .collect();

                if !events.is_empty() {
                    return events;
                }

                Err(InvalidPayload)
            },
        };

        vec![event.unwrap_or(Self::Unknown { command, payload })]
    }
}


/// Access to a beyerdynamic device via a GAIA client.
///
/// Methods for features that the model does not support fail with
/// [`Error::Unsupported`]. The AMIRON 300 does not respond to commands it does
/// not support, so raw calls for them fail with a timeout. The AVENTHO 300
/// rejects them.
#[derive(Debug, Clone)]
pub struct Service {
    handle: ClientHandle,
    race: Option<airoha::race::Handle>,
    state: Arc<State>,
}

#[derive(Debug, Default)]
struct State {
    model: OnceCell<Model>,
    feature_version: OnceCell<u8>,
    registered: OnceCell<()>,

    /// When the ANC mode has last been written. Held while reading or writing
    /// it, except on the AVENTHO 300, as reading it too early cancels the
    /// switch, see [`ANC_MODE_SETTLE_TIME`].
    anc_mode_written: tokio::sync::Mutex<Option<Instant>>,

    /// Held while changing a single touch control slot, which reads and
    /// writes all of them.
    touch_controls: tokio::sync::Mutex<()>,

    /// Held while changing or previewing the custom EQ and while changing the
    /// EQ preset, which take several steps depending on each other.
    eq: tokio::sync::Mutex<()>,
}

impl Service {
    pub fn new(handle: ClientHandle) -> Self {
        Self {
            handle,
            race: None,
            state: Arc::default(),
        }
    }

    /// Use the given RACE channel, which carries the custom EQ of Airoha-based
    /// devices such as the AMIRON 300. See [`crate::Link`].
    pub fn with_race(mut self, race: airoha::race::Handle) -> Self {
        self.race = Some(race);
        self
    }

    fn race(&self) -> Result<&airoha::race::Handle, Error> {
        self.race.as_ref().ok_or(Error::Unsupported)
    }

    /// Register for notifications. Required for the AVENTHO 300 to send any,
    /// which then sends the current state of some settings right away.
    /// Harmless on the AMIRON 300, which sends notifications regardless.
    ///
    /// Only registers once per service and its clones.
    async fn register_notifications(&self) -> Result<(), Error> {
        // Do not wait for a response: The AVENTHO 300 responds with the wrong
        // command ID (0x07), the AMIRON 300 does not respond at all.
        self.state.registered.get_or_try_init(|| async {
            let command = CommandId::new(FEATURE, cmd::REGISTER_NOTIFICATIONS);
            let packet = Packet::command(VENDOR, command, Bytes::from_static(&[FEATURE]));

            self.handle.send(packet).map_err(Error::from)
        }).await?;

        Ok(())
    }

    /// Send a read command and return the response payload.
    ///
    /// Reading the ANC mode this way does not respect
    /// [`ANC_MODE_SETTLE_TIME`].
    pub async fn read_raw(&self, command: u8) -> Result<Bytes, Error> {
        self.call(command, Bytes::new()).await
    }

    /// Send a write command and return the response payload.
    ///
    /// Be careful: Some commands reset or restart the device, or change its
    /// name, and their effects are not fully known.
    pub async fn write_raw(&self, command: u8, payload: impl Into<Bytes>) -> Result<Bytes, Error> {
        self.call(command, payload.into()).await
    }

    async fn call(&self, command: u8, payload: Bytes) -> Result<Bytes, Error> {
        if command > 0x7f {
            return Err(Error::InvalidValue);
        }

        let response = self.handle.call(VENDOR, CommandId::new(FEATURE, command), payload).await?;
        Ok(response)
    }

    async fn read<T>(&self, command: u8, decode: impl FnOnce(&[u8]) -> Result<T, InvalidPayload>) -> Result<T, Error> {
        let payload = self.read_raw(command).await?;
        decode(&payload).map_err(|_| Error::InvalidPayload { command, payload })
    }

    /// Model of the device. Only read once per service and its clones.
    pub async fn model(&self) -> Result<Model, Error> {
        let model = self.state.model.get_or_try_init(|| {
            self.read(cmd::DEVICE_TYPE, Model::decode)
        }).await?;

        Ok(*model)
    }

    /// Serial numbers, one for each bud on earbuds.
    pub async fn serial_numbers(&self) -> Result<SerialNumbers, Error> {
        self.read(cmd::SERIAL_NUMBERS, SerialNumbers::decode).await
    }

    /// Battery levels.
    pub async fn battery(&self) -> Result<Battery, Error> {
        self.read(cmd::BATTERY, Battery::decode).await
    }

    /// Remaining battery time.
    pub async fn remaining_time(&self) -> Result<RemainingTime, Error> {
        self.read(cmd::REMAINING_TIME, RemainingTime::decode).await
    }

    /// Firmware versions of the device and, on earbuds, of the case.
    pub async fn firmware(&self) -> Result<Firmware, Error> {
        let model = self.model().await?;
        self.read(cmd::FIRMWARE_VERSIONS, |p| Firmware::decode(model, p)).await
    }

    /// Name of the device.
    pub async fn name(&self) -> Result<String, Error> {
        self.read(cmd::NAME, |p| Ok(String::from_utf8_lossy(p).into_owned())).await
    }

    /// Change the name of the device: UTF-8, 1 to 31 bytes (the app allows up
    /// to 30).
    ///
    /// The AMIRON 300 restarts right after changing the name and closes the
    /// connection, usually without responding. So on the AMIRON 300, this
    /// succeeds if the connection is closed after sending the name, and the
    /// connection must be opened again afterwards, see
    /// [`Service::name_disconnects`].
    ///
    /// On the AMIRON 300, this also fails with [`Error::Unavailable`] if one of
    /// the buds cannot be reached: They have been seen to not restart in this
    /// case, and it is not known whether they apply the name.
    pub async fn set_name(&self, name: &str) -> Result<(), Error> {
        if name.is_empty() || name.len() > 31 {
            return Err(Error::InvalidValue);
        }

        let disconnects = self.name_disconnects().await?;
        if self.model().await? == Model::Amiron300 {
            let battery = self.battery().await?;
            if !Side::ALL.into_iter().all(|side| battery.is_reachable(side)) {
                return Err(Error::Unavailable);
            }
        }

        let result = self.write_raw(cmd::SET_NAME, Bytes::copy_from_slice(name.as_bytes())).await;

        match result {
            Ok(_) => Ok(()),
            Err(Error::Gaia(gaia::Error::Disconnected)) if disconnects => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Whether the device closes the connection after changing its name,
    /// which the AMIRON 300 does as it restarts.
    pub async fn name_disconnects(&self) -> Result<bool, Error> {
        Ok(self.model().await? == Model::Amiron300)
    }

    /// Feature version, which determines the features available on the
    /// AVENTHO 300 (e.g. Dolby from version 2 on). Not supported by the
    /// AMIRON 300. Only read once per service and its clones.
    pub async fn feature_version(&self) -> Result<u8, Error> {
        self.require_model(Model::Aventho300).await?;

        let version = self.state.feature_version.get_or_try_init(|| {
            self.read(cmd::FEATURE_VERSION, single_byte)
        }).await?;

        Ok(*version)
    }

    /// Color and connected buds.
    pub async fn color(&self) -> Result<ColorInfo, Error> {
        self.read(cmd::COLOR, ColorInfo::decode).await
    }

    /// Control media playback on the connected source.
    ///
    /// This takes effect right away, but the AMIRON 300 only responds after
    /// about five seconds if the source does not report its play status. The
    /// next one is sent after that, or not at all if it is dropped until then.
    pub async fn media_control(&self, control: MediaControl) -> Result<(), Error> {
        let timeout = self.handle.timeout().max(MEDIA_CONTROL_TIMEOUT);
        let handle = self.handle.clone().with_timeout(timeout);

        handle.call(VENDOR, CommandId::new(FEATURE, cmd::MEDIA_CONTROL), vec![control.into()]).await?;
        Ok(())
    }

    /// Playback state of the connected source, see [`PlayStatus`].
    ///
    /// Not supported by the AVENTHO 300, which keeps responding with
    /// [`PlayStatus::Playing`] after playback has been paused. Use
    /// [`Event::PlayStatus`] instead, which works on both models.
    pub async fn play_status(&self) -> Result<PlayStatus, Error> {
        self.require_model(Model::Amiron300).await?;
        self.read(cmd::PLAY_STATUS, PlayStatus::decode).await
    }

    /// Touch control configuration. Only supported by the AMIRON 300.
    ///
    /// While a bud cannot be reached, its slots are wrongly reported as
    /// [`Action::None`], see [`Service::reachable_touch_controls`].
    pub async fn touch_controls(&self) -> Result<TouchControls, Error> {
        self.require_model(Model::Amiron300).await?;
        self.read(cmd::TOUCH_CONTROLS, TouchControls::decode).await
    }

    /// Touch control configuration, without the slots of a bud that cannot be
    /// reached. Only supported by the AMIRON 300.
    pub async fn reachable_touch_controls(&self) -> Result<TouchControls, Error> {
        self.require_model(Model::Amiron300).await?;

        // A bud may become reachable or unreachable while reading its slots.
        let before = self.battery().await?;
        let mut controls = self.touch_controls().await?;
        let after = self.battery().await?;

        controls.slots.retain(|(slot, _)| before.is_reachable(slot.side) && after.is_reachable(slot.side));
        Ok(controls)
    }

    /// Change the touch control configuration. Should contain all slots, as
    /// returned by [`Service::touch_controls`] while both buds can be
    /// reached. Prefer [`Service::set_touch_control`], which checks that.
    pub async fn set_touch_controls(&self, controls: &TouchControls) -> Result<(), Error> {
        self.require_model(Model::Amiron300).await?;
        self.write_raw(cmd::SET_TOUCH_CONTROLS, controls.encode()).await?;
        Ok(())
    }

    /// Change the action of a single touch control slot, keeping the others.
    /// Fails with [`Error::Unsupported`] if the device does not have the
    /// slot.
    ///
    /// Also fails with [`Error::Unavailable`] if one of the buds cannot be
    /// reached, no matter which one the slot belongs to: The actions of both
    /// are written at once, and the ones of that bud are not known.
    pub async fn set_touch_control(&self, slot: Slot, action: Action) -> Result<(), Error> {
        let _lock = self.state.touch_controls.lock().await;

        let mut controls = self.reachable_touch_controls().await?;
        if !Side::ALL.into_iter().all(|side| controls.slots.iter().any(|(slot, _)| slot.side == side)) {
            return Err(Error::Unavailable);
        }

        if !controls.set(slot, action) {
            return Err(Error::Unsupported);
        }

        self.set_touch_controls(&controls).await
    }

    /// Voice prompt types and whether they are enabled.
    pub async fn voice_prompts(&self) -> Result<VoicePrompts, Error> {
        let command = cmd::VOICE_PROMPTS;
        let payload = self.call(command, Bytes::from_static(&[0x00])).await?;

        VoicePrompts::decode(&payload).map_err(|_| Error::InvalidPayload { command, payload })
    }

    /// Enable or disable a voice prompt type, see [`VoicePrompts::name`].
    pub async fn set_voice_prompt(&self, ty: u8, enabled: bool) -> Result<(), Error> {
        let payload = VoicePrompts::encode_single(ty, enabled).ok_or(Error::InvalidValue)?;

        self.write_raw(cmd::SET_VOICE_PROMPTS, payload.to_vec()).await?;
        Ok(())
    }

    /// Bands of the custom EQ. On the AMIRON 300, this requires a RACE
    /// channel (see [`Service::with_race`]) and returns the stored curve, not
    /// one applied via [`Service::preview_custom_eq`].
    pub async fn custom_eq(&self) -> Result<Vec<eq::Band>, Error> {
        match self.model().await? {
            Model::Aventho300 => self.custom_eq_qualcomm().await,
            Model::Amiron300 => self.custom_eq_airoha().await,
            Model::Unknown(_) => Err(Error::Unsupported),
        }
    }

    async fn custom_eq_airoha(&self) -> Result<Vec<eq::Band>, Error> {
        let ui = self.peq_ui_data().await?;

        let bands = ui.enabled()
            .map(|b| eq::Band {
                frequency: b.frequency as f32 / 100.0,
                q: b.q as f32 / 100.0,
                filter: eq::FilterType::from_airoha(b.filter),
                gain: b.gain as f32 / 100.0,
            })
            .collect();

        Ok(bands)
    }

    async fn peq_ui_data(&self) -> Result<airoha::peq::UiData, Error> {
        use airoha::{nvkey, peq};

        let data = nvkey::read(self.race()?, peq::NVKEY_UI_DATA).await?;
        Ok(peq::UiData::decode(&data)?)
    }

    /// Apply the given gains to the custom EQ without storing them, in dB,
    /// see [`eq::GAIN_RANGE`]. Only supported by the AMIRON 300, which
    /// requires a RACE channel (see [`Service::with_race`]).
    ///
    /// The custom EQ must be selected (see
    /// [`EqPreset::Custom`](crate::types::EqPreset::Custom)). The curve is
    /// lost when the EQ preset is changed. Takes one gain for each band of
    /// [`Service::custom_eq`], and keeps their other parameters.
    ///
    /// Filter coefficients are calculated like the beyerdynamic app does.
    pub async fn preview_custom_eq(&self, gains: &[f32]) -> Result<(), Error> {
        self.require_model(Model::Amiron300).await?;

        let _guard = self.state.eq.lock().await;

        let curve = self.airoha_curve(gains).await?;
        self.apply_airoha_curve(&curve).await
    }

    /// Store the given gains of the custom EQ, in dB, see
    /// [`eq::GAIN_RANGE`], and select the custom EQ. Takes one gain for each
    /// band of [`Service::custom_eq`], and keeps their other parameters.
    ///
    /// On the AVENTHO 300, this changes the gains of bands that differ, one
    /// band at a time.
    ///
    /// On the AMIRON 300, this requires a RACE channel (see
    /// [`Service::with_race`]) and both buds to be connected. It follows the
    /// sequence the beyerdynamic app uses whenever a custom preset is chosen,
    /// which writes the curve to both buds. If this fails midway, the buds may
    /// hold different or incomplete curves until the next successful call.
    /// Nothing is changed if only one bud is connected.
    pub async fn set_custom_eq(&self, gains: &[f32]) -> Result<(), Error> {
        let _guard = self.state.eq.lock().await;

        match self.model().await? {
            Model::Aventho300 => self.set_custom_eq_qualcomm(gains).await,
            Model::Amiron300 => self.set_custom_eq_airoha(gains).await,
            Model::Unknown(_) => Err(Error::Unsupported),
        }
    }

    async fn set_custom_eq_qualcomm(&self, gains: &[f32]) -> Result<(), Error> {
        if gains.iter().any(|g| !eq::GAIN_RANGE.contains(g)) {
            return Err(Error::InvalidValue);
        }

        let bands = self.custom_eq_qualcomm().await?;
        if bands.len() != gains.len() {
            return Err(Error::InvalidValue);
        }

        for (index, (band, gain)) in bands.iter().zip(gains).enumerate() {
            // Gains are stored in steps of 1/60 dB.
            if (band.gain - gain).abs() < 0.01 {
                continue;
            }

            let index = u8::try_from(index).map_err(|_| Error::InvalidValue)?;
            let payload = eq::encode_gain(index, *gain).ok_or(Error::InvalidValue)?;
            self.eq_call(eq::cmd::SET_GAINS, Bytes::from(payload)).await?;
        }

        self.set_setting(SettingValue::EqPreset(EqPreset::Custom)).await
    }

    async fn set_custom_eq_airoha(&self, gains: &[f32]) -> Result<(), Error> {
        use airoha::peq::{self, Stored};

        let race = self.race()?;

        // Saving fails without the partner bud, but only after the preset has
        // been changed. So check this first to not change anything.
        if race.partner().await?.is_none() {
            return Err(peq::Error::NoPartner.into());
        }

        let curve = self.airoha_curve(gains).await?;

        // Selecting the preset selects the flat group, so do it first. Saving
        // selects the group of the stored curve.
        self.set_setting(SettingValue::EqPreset(EqPreset::Custom)).await?;
        self.apply_airoha_curve(&curve).await?;

        let stored = Stored {
            ui_data: curve.ui.encode().into(),
            ui_ext: curve.ui_ext,
            rescale: peq::encode_rescale(curve.rescale).into(),
            coefficients: peq::encode_table(&curve.sets).into(),
        };

        stored.save(race).await?;
        Ok(())
    }

    async fn airoha_curve(&self, gains: &[f32]) -> Result<AirohaCurve, Error> {
        use airoha::peq::{self, Coefficients, SampleRate, UiBand, UiExt};
        use airoha::nvkey;

        let race = self.race()?;

        if gains.iter().any(|g| !eq::GAIN_RANGE.contains(g)) {
            return Err(Error::InvalidValue);
        }

        let mut ui = self.peq_ui_data().await?;
        let ui_ext = nvkey::read(race, peq::NVKEY_UI_EXT).await?;
        let ext = UiExt::decode(&ui_ext)?;

        // The app reads the master gain from the device, but its effect on
        // the coefficients has not been verified. It is zero in practice.
        if ext.master_gain != 0 {
            return Err(Error::Unsupported);
        }

        let gains: Vec<f64> = gains.iter().map(|g| *g as f64).collect();
        if !ui.set_gains(&gains) {
            return Err(Error::InvalidValue);
        }

        // Unlike the app, which uses only 44.1 and 48 kHz while LDAC is off,
        // keep the sample rates configured on the device.
        let filters: Vec<_> = ui.enabled().map(UiBand::filter).collect();
        let sets = ext.sample_rates().into_iter()
            .map(|rate| Coefficients::generate(&filters, rate))
            .collect::<Result<Vec<_>, _>>()?;

        let Some(reference) = sets.iter().find(|s| s.rate == SampleRate::R44_1) else {
            return Err(Error::Peq(peq::Error::InvalidData));
        };
        let rescale = reference.rescale();

        Ok(AirohaCurve { ui, ui_ext, sets, rescale })
    }

    async fn apply_airoha_curve(&self, curve: &AirohaCurve) -> Result<(), Error> {
        use airoha::peq;

        let race = self.race()?;

        // Like the app: UI data first (not answered), then the coefficients.
        race.send(peq::CMD_REALTIME_UI, peq::realtime_ui_payload(&curve.ui, curve.rescale))?;

        let command = peq::CMD_REALTIME_COEFFICIENTS;
        let payload = peq::realtime_coefficients_payload(peq::PATH_A2DP, &curve.sets);
        let response = race.call(command, payload).await?;

        match response[..] {
            [0] => Ok(()),
            [status] => Err(airoha::race::Error::Status { command, status }.into()),
            _ => Err(airoha::race::Error::InvalidResponse { command, payload: response }.into()),
        }
    }

    async fn custom_eq_qualcomm(&self) -> Result<Vec<eq::Band>, Error> {
        let count = self.eq_call(eq::cmd::BAND_COUNT, Bytes::new()).await?;
        let count = match count[..] {
            [count] if count > 0 => count,
            _ => return Err(Error::InvalidPayload { command: eq::cmd::BAND_COUNT, payload: count }),
        };

        let payload = self.eq_call(eq::cmd::BANDS, Bytes::from(vec![0, count - 1])).await?;
        eq::Band::decode_list(&payload)
            .map_err(|_| Error::InvalidPayload { command: eq::cmd::BANDS, payload })
    }

    async fn eq_call(&self, command: u8, payload: Bytes) -> Result<Bytes, Error> {
        let command = CommandId::new(eq::FEATURE, command);
        Ok(self.handle.call(eq::VENDOR, command, payload).await?)
    }

    async fn require_model(&self, model: Model) -> Result<(), Error> {
        if self.model().await? != model {
            return Err(Error::Unsupported);
        }

        Ok(())
    }

    /// Current level of adaptive ANC, see [`Event::AdaptiveAncLevel`]. Only
    /// supported by the AMIRON 300.
    pub async fn adaptive_anc_level(&self) -> Result<u8, Error> {
        self.require_model(Model::Amiron300).await?;
        self.read(cmd::ADAPTIVE_ANC_LEVEL, single_byte).await
    }

    /// Settings supported by the device, see [`SettingId::supported`].
    ///
    /// On the AVENTHO 300, this also depends on the feature version: Dolby
    /// Atmos and head tracking are only available from version 2 on.
    pub async fn supported_settings(&self) -> Result<Vec<SettingId>, Error> {
        let model = self.model().await?;

        let dolby = match model {
            Model::Aventho300 => self.feature_version().await? >= 2,
            _ => true,
        };

        let settings = SettingId::supported(model).iter()
            .copied()
            .filter(|id| dolby || !matches!(id, SettingId::DolbyAtmos | SettingId::HeadTracking))
            .collect();

        Ok(settings)
    }

    /// Fail for settings that the device does not support, instead of
    /// waiting for a response that the AMIRON 300 never sends.
    async fn require_setting(&self, id: SettingId) -> Result<(), Error> {
        let model = self.model().await?;

        if !SettingId::supported(model).contains(&id) {
            return Err(Error::Unsupported);
        }

        let dolby = matches!(id, SettingId::DolbyAtmos | SettingId::HeadTracking);
        if dolby && model == Model::Aventho300 && self.feature_version().await? < 2 {
            return Err(Error::Unsupported);
        }

        Ok(())
    }

    /// Read a setting.
    ///
    /// Reading the ANC mode waits until [`ANC_MODE_SETTLE_TIME`] has passed
    /// since it has last been written via this service or one of its clones,
    /// except on the AVENTHO 300.
    pub async fn get(&self, id: SettingId) -> Result<SettingValue, Error> {
        self.require_setting(id).await?;

        let read = self.read(id.read_command(), |p| id.decode(p));

        if id == SettingId::AncMode && self.model().await? != Model::Aventho300 {
            let written = self.state.anc_mode_written.lock().await;

            if let Some(written) = *written {
                tokio::time::sleep_until(written + ANC_MODE_SETTLE_TIME).await;
            }

            return read.await;
        }

        read.await
    }

    /// Read several settings, in the given order. Settings sharing a
    /// command, e.g. the functions of the wearing detection, are read once.
    /// If the device does not respond any more, the remaining ones fail
    /// without asking for them.
    pub async fn get_many(&self, ids: &[SettingId]) -> Vec<Result<SettingValue, Error>> {
        self.get_many_until(ids, &mut Silence::default()).await
    }

    pub(crate) async fn get_many_until(
        &self,
        ids: &[SettingId],
        silence: &mut Silence,
    ) -> Vec<Result<SettingValue, Error>> {
        let mut read: Vec<(u8, Bytes)> = Vec::new();
        let mut results = Vec::with_capacity(ids.len());

        for id in ids {
            let command = id.read_command();
            let shared = SettingId::for_read_command(command).count() > 1;

            if !shared {
                results.push(silence.read(self.get(*id)).await);
                continue;
            }

            if let Err(err) = self.require_setting(*id).await {
                results.push(Err(err));
                continue;
            }

            let payload = match read.iter().find(|(c, _)| *c == command) {
                Some((_, payload)) => Ok(payload.clone()),
                None => silence.read(self.read_raw(command)).await.inspect(|p| read.push((command, p.clone()))),
            };

            let value = payload.and_then(|payload| {
                id.decode(&payload).map_err(|_| Error::InvalidPayload { command, payload })
            });

            results.push(value);
        }

        results
    }

    /// Change a setting.
    ///
    /// The device responds with the new value, which does not necessarily
    /// mean that it has been applied yet. Some settings make the device close
    /// the connection afterwards, see [`SettingId::disconnects`].
    ///
    /// Changing the ANC mode returns once the device reports the new mode,
    /// after [`ANC_MODE_SETTLE_TIME`], except on the AVENTHO 300, which
    /// reports it right away.
    ///
    /// Selecting the custom EQ on the AMIRON 300 also selects the stored
    /// curve if a RACE channel is available (see [`Service::with_race`]), like
    /// the beyerdynamic app does. Without it, the buds play a flat curve.
    pub async fn set(&self, value: SettingValue) -> Result<(), Error> {
        let _guard = match value {
            SettingValue::EqPreset(_) => Some(self.state.eq.lock().await),
            _ => None,
        };

        self.set_setting(value).await?;

        if value == SettingValue::EqPreset(EqPreset::Custom)
            && self.race.is_some()
            && self.model().await? == Model::Amiron300
        {
            self.select_stored_custom_eq().await?;
        }

        Ok(())
    }

    async fn set_setting(&self, value: SettingValue) -> Result<(), Error> {
        let id = value.id();
        let payload = Bytes::from(value.encode()?);

        self.require_setting(id).await?;

        if let Some(required) = id.required_mode(self.model().await?)
            && self.get(SettingId::AncMode).await? != SettingValue::AncMode(required)
        {
            return Err(Error::RequiresMode { required });
        }

        if id == SettingId::AncMode {
            self.set_anc_mode(value, payload).await?;
        } else {
            self.write_raw(id.write_command(), payload).await?;
        }

        Ok(())
    }

    /// Change the strength of the noise cancelling to the given level, or to
    /// adapt to the surroundings if `None`. Only for models with adaptive ANC,
    /// use [`SettingValue::AncLevel`] on others.
    pub async fn set_adaptive_anc_level(&self, level: Option<u8>) -> Result<(), Error> {
        let Some(level) = level else {
            return self.set(SettingValue::AdaptiveAnc(true)).await;
        };

        // The level is accepted while adaptive ANC is on. Changing it first
        // makes sure that adaptive ANC stays on if it is rejected, e.g. in
        // another mode.
        self.set(SettingValue::AncLevel(level)).await?;
        self.set(SettingValue::AdaptiveAnc(false)).await
    }

    /// Turn Dolby Atmos and head tracking on or off together, with a single
    /// command like the app does.
    pub async fn set_dolby(&self, atmos: bool, head_tracking: bool) -> Result<(), Error> {
        self.require_setting(SettingId::DolbyAtmos).await?;
        self.require_setting(SettingId::HeadTracking).await?;

        let mut payload = SettingValue::DolbyAtmos(atmos).encode()?;
        payload.extend(SettingValue::HeadTracking(head_tracking).encode()?);

        self.write_raw(SettingId::DolbyAtmos.write_command(), payload).await?;
        Ok(())
    }

    /// Turn on the sidetone with the given level, or turn it off if `None`.
    /// Only for models with sidetone levels, use [`SettingValue::Sidetone`] on
    /// others.
    pub async fn set_sidetone_level(&self, level: Option<u8>) -> Result<(), Error> {
        if let Some(level) = level {
            self.set(SettingValue::SidetoneLevel(level)).await?;
        }

        self.set(SettingValue::Sidetone(level.is_some())).await
    }

    /// Select the PEQ group of the stored custom EQ on the AMIRON 300. The
    /// EQ preset selects a flat group for the custom EQ.
    async fn select_stored_custom_eq(&self) -> Result<(), Error> {
        use airoha::{nvkey, peq};

        let race = self.race()?;

        let groups = nvkey::read(race, peq::NVKEY_GROUPS).await?;
        let group = peq::group_index(&groups, peq::NVKEY_COEFFICIENTS)?
            .ok_or(peq::Error::MissingGroup)?;

        peq::set_group(race, group).await?;
        Ok(())
    }

    /// Change the ANC mode.
    ///
    /// While being worn, the AVENTHO 300 usually does not respond to this, but
    /// still applies the mode and reports it via notification (twice). So
    /// accept either.
    async fn set_anc_mode(&self, value: SettingValue, payload: Bytes) -> Result<(), Error> {
        let id = SettingId::AncMode;

        self.register_notifications().await?;

        let settles = self.model().await? != Model::Aventho300;

        // Also set before sending the command, in case that we get dropped or
        // the response is lost.
        let mut written = None;
        if settles {
            let mut guard = self.state.anc_mode_written.lock().await;
            *guard = Some(Instant::now());
            written = Some(guard);
        }

        let command = CommandId::new(FEATURE, id.write_command());
        let notification = (CommandId::new(FEATURE, id.read_command()), payload.clone());
        let packet = self.handle.call_or_notified(VENDOR, command, payload, notification).await?;

        // The AMIRON 300 responds with the mode it is in afterwards, which is
        // the previous one if it does not switch, e.g. while a bud is not
        // worn. It still switches by touch then.
        if packet.kind == PacketKind::Response
            && self.model().await? == Model::Amiron300
        {
            let current = id.decode(&packet.payload).map_err(|_| Error::InvalidPayload {
                command: id.write_command(),
                payload: packet.payload.clone(),
            })?;

            if current != value {
                if let Some(written) = &mut written {
                    **written = None;
                }
                return Err(Error::NotApplied { current });
            }
        }

        // Return once the device reports the new mode, so that whatever comes
        // next, e.g. changing the level of the new mode via another
        // connection, sees it. Waiting does not read the mode, which would
        // cancel the switch.
        if let Some(written) = &mut written {
            let now = Instant::now();
            **written = Some(now);
            tokio::time::sleep_until(now + ANC_MODE_SETTLE_TIME).await;
        }

        Ok(())
    }

    /// Subscribe to events sent by the device.
    ///
    /// Registers for notifications if not done yet, after which the AVENTHO
    /// 300 sends the current state of some settings right away.
    pub async fn events(&self) -> Result<impl Stream<Item = Event> + Unpin + use<>, Error> {
        // Subscribe first so that no event sent after registering is missed.
        let notifications = self.handle.notifications()?;
        self.register_notifications().await?;

        let events = notifications
            .filter(|packet| {
                std::future::ready(packet.vendor == VENDOR
                    && packet.command.feature() == FEATURE
                    && packet.kind == PacketKind::Notification)
            })
            .flat_map(|packet| {
                futures::stream::iter(Event::decode(packet.command.id(), packet.payload))
            });

        Ok(events)
    }
}

fn single_byte(payload: &[u8]) -> Result<u8, InvalidPayload> {
    match *payload {
        [value] => Ok(value),
        _ => Err(InvalidPayload),
    }
}


/// Custom EQ curve of the AMIRON 300, see [`airoha::peq`].
struct AirohaCurve {
    ui: airoha::peq::UiData,
    ui_ext: Bytes,
    sets: Vec<airoha::peq::Coefficients>,
    rescale: f64,
}


#[cfg(test)]
mod test {
    use super::*;
    use crate::codec::Codec;

    use futures::SinkExt;
    use gaia::{Client, Packet};
    use tokio::io::DuplexStream;
    use tokio_util::codec::Framed;

    type Device = Framed<DuplexStream, gaia::Codec>;

    fn setup() -> (Service, Device) {
        let (host, device) = tokio::io::duplex(1024);

        let (link, race) = crate::Link::new(host, Codec::new(4));
        let mut client = Client::new(link);
        let service = Service::new(client.handle()).with_race(race);
        tokio::spawn(async move { client.run().await });

        (service, gaia::Codec::new(4).wrap(device))
    }

    /// Each error is only told once when showing it with its sources.
    #[test]
    fn test_error_sources() {
        use std::error::Error as _;

        let err = Error::Gaia(gaia::Error::Timeout);
        assert_eq!(err.to_string(), gaia::Error::Timeout.to_string());
        assert!(err.source().is_none());

        let err = Error::Peq(airoha::peq::Error::Race(airoha::race::Error::Timeout));
        assert!(err.source().is_none());

        let err = Error::Gaia(std::io::Error::other("reset by the system").into());
        assert_eq!(err.source().unwrap().to_string(), "reset by the system");
    }

    fn packet(kind: PacketKind, id: u8, payload: &[u8]) -> Packet {
        Packet {
            vendor: VENDOR,
            command: CommandId::new(FEATURE, id),
            kind,
            payload: Bytes::copy_from_slice(payload),
        }
    }

    /// Receive a command.
    async fn receive(device: &mut Device, id: u8) -> Packet {
        let packet = device.next().await.unwrap().unwrap();
        assert_eq!(packet.command, CommandId::new(FEATURE, id));
        packet
    }

    /// Receive a command and respond with the given payload.
    async fn respond(device: &mut Device, id: u8, response: &[u8]) -> Packet {
        let packet = receive(device, id).await;
        device.send(self::packet(PacketKind::Response, id, response)).await.unwrap();
        packet
    }

    /// The AMIRON 300 restarts after renaming it, usually without responding.
    #[tokio::test(start_paused = true)]
    async fn test_set_name() {
        use futures::FutureExt;

        let (service, mut device) = setup();
        let _ = tokio::join!(service.model(), respond(&mut device, 0x00, &[0x02]));

        // The left bud is in the case, so the name is not sent.
        let battery = respond(&mut device, 0x06, &[0xff, 0x5a, 0x19]);
        let (result, _) = tokio::join!(service.set_name("Test"), battery);
        assert!(matches!(result, Err(Error::Unavailable)));
        assert!(device.next().now_or_never().is_none());

        // Neither responds nor restarts, so it has probably not been changed.
        let (result, _) = tokio::join!(service.set_name("Test"), async {
            respond(&mut device, 0x06, &[0x5f, 0x5a, 0x19]).await;
            receive(&mut device, 0x4b).await
        });
        assert!(result.unwrap_err().is_timeout());

        let (result, ()) = tokio::join!(service.set_name("Test"), async {
            respond(&mut device, 0x06, &[0x5f, 0x5a, 0x19]).await;
            assert_eq!(receive(&mut device, 0x4b).await.payload, &b"Test"[..]);
            drop(device);
        });
        result.unwrap();

        // The connection is closed already, so the name is not sent.
        assert!(service.set_name("Test").await.unwrap_err().is_connection_lost());
    }

    /// The response may take longer than usual, also if there are several.
    #[tokio::test(start_paused = true)]
    async fn test_media_control() {
        let (service, mut device) = setup();

        let device_side = async {
            loop {
                receive(&mut device, 0x48).await;
                tokio::time::sleep(gaia::client::DEFAULT_TIMEOUT * 3 / 2).await;
                device.send(packet(PacketKind::Response, 0x48, &[])).await.unwrap();
            }
        };
        let next = || service.media_control(MediaControl::NextTrack);

        tokio::select! {
            results = async { tokio::join!(next(), next(), next()) } => {
                assert!(matches!(results, (Ok(()), Ok(()), Ok(()))), "{results:?}");
            },
            () = device_side => unreachable!(),
        }
    }

    #[tokio::test]
    async fn test_read() {
        let (service, mut device) = setup();

        let (battery, _) = tokio::join!(service.battery(), respond(&mut device, 0x06, &[0x5f, 0x5a, 0x19]));
        assert_eq!(battery.unwrap(), Battery::Earbuds { left: Some(95), right: Some(90), case: Some(25) });

        let (result, _) = tokio::join!(service.battery(), respond(&mut device, 0x06, &[0x01, 0x02]));
        assert!(matches!(result, Err(Error::InvalidPayload { command: 0x06, .. })));

        // Settings require the model, which is only read once.
        let device_side = async {
            respond(&mut device, 0x00, &[0x02]).await;
            respond(&mut device, 0x44, &[0x09]).await;
        };
        let (setting, _) = tokio::join!(service.get(SettingId::EqPreset), device_side);
        assert_eq!(setting.unwrap(), SettingValue::EqPreset(crate::types::EqPreset::Neutral));
        assert_eq!(service.model().await.unwrap(), Model::Amiron300);

        // Settings and features the model does not support are not sent.
        let result = service.get(SettingId::LedBrightness).await;
        assert!(matches!(result, Err(Error::Unsupported)));
        let result = service.feature_version().await;
        assert!(matches!(result, Err(Error::Unsupported)));
    }

    /// The battery levels do not depend on the remaining times.
    #[tokio::test]
    async fn test_battery_levels() {
        let (service, mut device) = setup();

        let device_side = async {
            respond(&mut device, 0x06, &[0x5f, 0x5a, 0x19]).await;
            respond(&mut device, 0x41, &[0x01]).await;
        };
        let (battery, _) = tokio::join!(service.battery_levels(), device_side);

        let battery = battery.unwrap();
        assert_eq!(battery.levels[0].percent, Some(95));
        assert!(battery.levels.iter().all(|l| l.remaining.is_none()));

        // Fails if the connection is lost, even if only while reading these.
        let device_side = async {
            respond(&mut device, 0x06, &[0x5f, 0x5a, 0x19]).await;
            receive(&mut device, 0x41).await;
            drop(device);
        };
        let (battery, _) = tokio::join!(service.battery_levels(), device_side);
        assert!(battery.unwrap_err().is_connection_lost());
    }

    #[tokio::test]
    async fn test_read_many() {
        let (service, mut device) = setup();

        let ids = [SettingId::WearingPlayPause, SettingId::EqPreset, SettingId::WearingCalls, SettingId::LedBrightness];

        // The functions of the wearing detection are read once, the LED
        // brightness is not supported by the AMIRON 300.
        let device_side = async {
            respond(&mut device, 0x00, &[0x02]).await;
            respond(&mut device, 0x64, &[0x00, 0x05, 0x08]).await;
            respond(&mut device, 0x44, &[0x09]).await;
        };
        let (values, _) = tokio::join!(service.get_many(&ids), device_side);

        assert_eq!(values.len(), 4);
        assert_eq!(*values[0].as_ref().unwrap(), SettingValue::WearingPlayPause(true));
        assert_eq!(*values[1].as_ref().unwrap(), SettingValue::EqPreset(crate::types::EqPreset::Neutral));
        assert_eq!(*values[2].as_ref().unwrap(), SettingValue::WearingCalls(false));
        assert!(matches!(values[3], Err(Error::Unsupported)));
    }

    #[tokio::test]
    async fn test_write() {
        let (service, mut device) = setup();

        // AVENTHO 300 with Dolby (feature version 3).
        let value = SettingValue::TransparencyLevel(3);
        let device_side = async {
            respond(&mut device, 0x00, &[0x03]).await;
            respond(&mut device, 0x33, &[0x03]).await
        };
        let (result, packet) = tokio::join!(service.set(value), device_side);

        result.unwrap();
        assert_eq!(packet.payload, Bytes::from_static(&[0x03]));

        // Single entries of a list, the device responds with the full list.
        let value = SettingValue::DolbyAtmos(true);
        let device_side = async {
            respond(&mut device, 0x03, &[0x03]).await;
            respond(&mut device, 0x7d, &[0x01, 0x04]).await
        };
        let (result, packet) = tokio::join!(service.set(value), device_side);

        result.unwrap();
        assert_eq!(packet.payload, Bytes::from_static(&[0x01]));

        // invalid values must not be sent
        let result = service.set(SettingValue::TransparencyLevel(6)).await;
        assert!(matches!(result, Err(Error::InvalidValue)));
    }

    #[tokio::test(start_paused = true)]
    async fn test_anc_mode_settle_time() {
        let (service, mut device) = setup();

        // Model, then registration without response.
        let value = SettingValue::AncMode(AncMode::Anc);
        let device_side = async {
            respond(&mut device, 0x00, &[0x02]).await;
            receive(&mut device, 0x01).await;
            respond(&mut device, 0x61, &[0x02]).await;
        };
        let start = Instant::now();
        let (result, _) = tokio::join!(service.set(value), device_side);
        result.unwrap();

        // Writing returns once the device reports the new mode.
        assert!(start.elapsed() >= ANC_MODE_SETTLE_TIME);
        let settled = Instant::now();

        // Reading it is not delayed any further, nor are other commands.
        let (result, _) = tokio::join!(service.battery(), respond(&mut device, 0x06, &[0x5f, 0x5a, 0x19]));
        result.unwrap();

        let (result, _) = tokio::join!(service.get(SettingId::AncMode), respond(&mut device, 0x60, &[0x02]));
        assert_eq!(result.unwrap(), SettingValue::AncMode(AncMode::Anc));
        assert!(settled.elapsed() < Duration::from_millis(100));
    }

    /// Reading the mode too early cancels the switch, so this also has to wait
    /// while the command has not been acknowledged yet.
    #[tokio::test(start_paused = true)]
    async fn test_anc_mode_read_while_writing() {
        let (service, mut device) = setup();
        let value = SettingValue::AncMode(AncMode::Anc);

        let read = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            service.get(SettingId::AncMode).await
        };

        let device_side = async {
            respond(&mut device, 0x00, &[0x02]).await;
            receive(&mut device, 0x01).await;
            receive(&mut device, 0x61).await;

            tokio::time::sleep(Duration::from_millis(100)).await;
            device.send(packet(PacketKind::Response, 0x61, &[0x02])).await.unwrap();
            let acknowledged = Instant::now();

            respond(&mut device, 0x60, &[0x02]).await;
            assert!(acknowledged.elapsed() >= ANC_MODE_SETTLE_TIME);
        };

        let (written, read, ()) = tokio::join!(service.set(value), read, device_side);
        written.unwrap();
        assert_eq!(read.unwrap(), value);

        // Also if changing it is aborted after sending the command.
        let start = Instant::now();
        let set = tokio::time::timeout(Duration::from_millis(100), service.set(value));
        let (result, _) = tokio::join!(set, receive(&mut device, 0x61));
        assert!(result.is_err());

        let (read, _) = tokio::join!(service.get(SettingId::AncMode), respond(&mut device, 0x60, &[0x02]));
        read.unwrap();
        assert!(start.elapsed() >= ANC_MODE_SETTLE_TIME);
    }

    /// Does not wait for each value if the device does not respond at all.
    #[tokio::test(start_paused = true)]
    async fn test_read_many_silent() {
        use crate::generic::Property;

        let (service, mut device) = setup();
        let _ = tokio::join!(service.model(), respond(&mut device, 0x00, &[0x02]));

        let properties = Property::supported(Model::Amiron300, SettingId::supported(Model::Amiron300));
        let start = Instant::now();
        let values = service.read_properties(&properties).await;

        assert_eq!(values.len(), properties.len());
        assert!(values.iter().all(|v| v.as_ref().is_err_and(|err| err.is_timeout())));
        assert!(start.elapsed() <= Silence::LIMIT * gaia::client::DEFAULT_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn test_anc_mode_not_applied() {
        let (service, mut device) = setup();

        // The AMIRON 300 with a bud not worn responds with the current mode.
        let value = SettingValue::AncMode(AncMode::Anc);
        let device_side = async {
            respond(&mut device, 0x00, &[0x02]).await;
            receive(&mut device, 0x01).await;
            respond(&mut device, 0x61, &[0x01]).await;
        };
        let (result, _) = tokio::join!(service.set(value), device_side);

        let current = SettingValue::AncMode(AncMode::Transparency);
        assert!(matches!(result, Err(Error::NotApplied { current: c }) if c == current));

        // Nothing has been switched, so reading the mode is not delayed.
        let start = Instant::now();
        let (result, _) = tokio::join!(service.get(SettingId::AncMode), respond(&mut device, 0x60, &[0x01]));
        assert_eq!(result.unwrap(), current);
        assert!(start.elapsed() < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn test_required_mode() {
        let (service, mut device) = setup();

        // The AMIRON 300 only applies the transparency level in transparency
        // mode, so it is not written in ANC mode.
        let value = SettingValue::TransparencyLevel(3);
        let device_side = async {
            respond(&mut device, 0x00, &[0x02]).await;
            respond(&mut device, 0x60, &[0x02]).await;
        };
        let (result, _) = tokio::join!(service.set(value), device_side);
        assert!(matches!(result, Err(Error::RequiresMode { required: AncMode::Transparency })));

        let device_side = async {
            respond(&mut device, 0x60, &[0x01]).await;
            respond(&mut device, 0x33, &[0x03]).await
        };
        let (result, packet) = tokio::join!(service.set(value), device_side);
        result.unwrap();
        assert_eq!(packet.payload, Bytes::from_static(&[0x03]));
    }

    #[tokio::test(start_paused = true)]
    async fn test_anc_mode_notification() {
        let (service, mut device) = setup();

        // Like the AVENTHO 300 while being worn: no response, but a
        // notification. An unrelated notification must not count.
        let value = SettingValue::AncMode(AncMode::Transparency);
        let device_side = async {
            respond(&mut device, 0x00, &[0x03]).await;
            receive(&mut device, 0x01).await;
            receive(&mut device, 0x61).await;

            device.send(packet(PacketKind::Notification, 0x60, &[0x02])).await.unwrap();
            device.send(packet(PacketKind::Notification, 0x60, &[0x01])).await.unwrap();
        };

        let start = Instant::now();
        let (result, _) = tokio::join!(service.set(value), device_side);
        result.unwrap();
        assert!(start.elapsed() < Duration::from_millis(100));

        // Registration is only sent once, and reading the mode is not delayed
        // on the AVENTHO 300.
        let value = SettingValue::AncMode(AncMode::Off);
        let device_side = async {
            respond(&mut device, 0x61, &[0x00]).await;
            respond(&mut device, 0x60, &[0x00]).await;
        };

        let start = Instant::now();
        let (result, value, _) = tokio::join!(
            service.set(value),
            async {
                // Read only after the write.
                tokio::time::sleep(Duration::from_millis(10)).await;
                service.get(SettingId::AncMode).await
            },
            device_side,
        );
        result.unwrap();
        assert_eq!(value.unwrap(), SettingValue::AncMode(AncMode::Off));
        assert!(start.elapsed() < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn test_set_custom_eq_preset() {
        use airoha::race::{self, FrameKind};
        use crate::types::EqPreset;

        let (host, device) = tokio::io::duplex(1024);
        let mut client = Client::new(gaia::Codec::new(4).wrap(host));
        let (race, mut port) = race::channel();
        let service = Service::new(client.handle()).with_race(race);
        tokio::spawn(async move { client.run().await });
        let mut device = gaia::Codec::new(4).wrap(device);

        // Group table of the AMIRON 300: the custom curve is in group 7.
        let groups = [
            "07000200000010e401002ae402000000",
            "11e401002be40100000012e401000000",
            "13e40100000014e40100000015e40100",
            "00002ce4",
        ].concat();
        let groups: Vec<u8> = (0..groups.len()).step_by(2)
            .map(|i| u8::from_str_radix(&groups[i..i + 2], 16).unwrap())
            .collect();

        // Other presets do not use RACE.
        let device_side = async {
            respond(&mut device, 0x00, &[0x02]).await;
            respond(&mut device, 0x45, &[0x00]).await;
        };
        let (result, _) = tokio::join!(service.set(SettingValue::EqPreset(EqPreset::Off)), device_side);
        result.unwrap();
        assert!(port.outgoing.try_recv().is_err());

        let fake = async {
            respond(&mut device, 0x45, &[0x05]).await;

            let read = port.outgoing.recv().await.unwrap();
            assert_eq!((read.command, &read.payload[..]), (0x0a00, &[0x02, 0xe4, 0xe8, 0x03][..]));
            let mut payload = (groups.len() as u16).to_le_bytes().to_vec();
            payload.extend_from_slice(&groups);
            port.incoming.send(race::Frame::new(FrameKind::Response, 0x0a00, payload)).unwrap();

            let select = port.outgoing.recv().await.unwrap();
            assert_eq!((select.command, &select.payload[..]), (0x0900, &[0x00, 0x00, 0x07][..]));
            port.incoming.send(race::Frame::new(FrameKind::Response, 0x0900, &[0x00, 0x00, 0x00][..])).unwrap();
        };

        let (result, _) = tokio::join!(service.set(SettingValue::EqPreset(EqPreset::Custom)), fake);
        result.unwrap();
    }

    #[tokio::test]
    async fn test_set_custom_eq_aventho() {
        let (service, mut device) = setup();

        let eq_packet = |id: u8, payload: &[u8]| Packet {
            vendor: eq::VENDOR,
            command: CommandId::new(eq::FEATURE, id),
            kind: PacketKind::Response,
            payload: Bytes::copy_from_slice(payload),
        };

        // Bands as read from an AVENTHO 300: +6 dB and -1.5 dB.
        let bands = [
            0x00, 0x04,
            0x00, 0x96, 0x0b, 0x4f, 0x0a, 0x01, 0x68,
            0x00, 0xfa, 0x0b, 0x4f, 0x0d, 0x00, 0x00,
            0x03, 0xe8, 0x0b, 0x4f, 0x0d, 0x00, 0x00,
            0x0f, 0xa0, 0x0b, 0x4f, 0x0d, 0x00, 0x00,
            0x1f, 0x40, 0x0b, 0x4f, 0x0b, 0xff, 0xa6,
        ];

        let device_side = async {
            respond(&mut device, 0x00, &[0x03]).await;

            let count = device.next().await.unwrap().unwrap();
            assert_eq!(count.command, CommandId::new(eq::FEATURE, eq::cmd::BAND_COUNT));
            device.send(eq_packet(eq::cmd::BAND_COUNT, &[0x05])).await.unwrap();

            let read = device.next().await.unwrap().unwrap();
            assert_eq!(read.command, CommandId::new(eq::FEATURE, eq::cmd::BANDS));
            device.send(eq_packet(eq::cmd::BANDS, &bands)).await.unwrap();

            // Only bands that differ are written.
            let mut written = Vec::new();
            for _ in 0..2 {
                let set = device.next().await.unwrap().unwrap();
                assert_eq!(set.command, CommandId::new(eq::FEATURE, eq::cmd::SET_GAINS));
                device.send(eq_packet(eq::cmd::SET_GAINS, &[])).await.unwrap();
                written.push(set.payload.to_vec());
            }

            respond(&mut device, 0x45, &[0x05]).await;
            written
        };

        let (result, written) = tokio::join!(service.set_custom_eq(&[6.0, 2.0, 0.0, 0.0, 0.0]), device_side);
        result.unwrap();
        assert_eq!(written, [vec![0x01, 0x01, 0x00, 0x78], vec![0x04, 0x04, 0x00, 0x00]]);

        // Wrong number of gains or out of range: nothing is written.
        let device_side = async {
            device.next().await.unwrap().unwrap();
            device.send(eq_packet(eq::cmd::BAND_COUNT, &[0x05])).await.unwrap();
            device.next().await.unwrap().unwrap();
            device.send(eq_packet(eq::cmd::BANDS, &bands)).await.unwrap();
        };
        let (result, _) = tokio::join!(service.set_custom_eq(&[0.0; 4]), device_side);
        assert!(matches!(result, Err(Error::InvalidValue)));

        let result = service.set_custom_eq(&[7.0, 0.0, 0.0, 0.0, 0.0]).await;
        assert!(matches!(result, Err(Error::InvalidValue)));

        // Preview is not supported.
        let result = service.preview_custom_eq(&[0.0; 5]).await;
        assert!(matches!(result, Err(Error::Unsupported)));
    }

    /// The actions of a bud that cannot be reached are reported as none.
    #[tokio::test]
    async fn test_touch_controls_unreachable() {
        use crate::controls::Gesture;
        use futures::FutureExt;

        let (service, mut device) = setup();
        let left = Slot::new(Side::Left, Gesture::DoubleTap);
        let right = Slot::new(Side::Right, Gesture::DoubleTap);

        let _ = tokio::join!(service.model(), respond(&mut device, 0x00, &[0x02]));

        // Battery levels with the left bud in the case, and with both buds.
        const ONE: [u8; 3] = [0xff, 0x5a, 0x19];
        const BOTH: [u8; 3] = [0x5f, 0x5a, 0x19];

        // It may also be put into the case, or taken out, in the meantime.
        for (before, after) in [(ONE, ONE), (ONE, BOTH), (BOTH, ONE)] {
            let device_side = async |device: &mut Device| {
                respond(device, 0x06, &before).await;
                respond(device, 0x59, &[0x01, 0x00, 0x21, 0x02]).await;
                respond(device, 0x06, &after).await;
            };

            let (controls, ()) = tokio::join!(service.reachable_touch_controls(), device_side(&mut device));
            assert_eq!(controls.unwrap().slots, [(right, Action::NextTrack)]);

            // Changing the ones of the other bud would write these as well.
            let result = service.set_touch_control(right, Action::PlayPause);
            let (result, ()) = tokio::join!(result, device_side(&mut device));
            assert!(matches!(result, Err(Error::Unavailable)));
            assert!(device.next().now_or_never().is_none());
        }

        // Both buds can be reached.
        let device_side = async {
            respond(&mut device, 0x06, &BOTH).await;
            respond(&mut device, 0x59, &[0x01, 0x07, 0x21, 0x02]).await;
            respond(&mut device, 0x06, &BOTH).await;
            respond(&mut device, 0x5a, &[]).await
        };
        let (result, written) = tokio::join!(service.set_touch_control(left, Action::PlayPause), device_side);
        result.unwrap();
        assert_eq!(&written.payload[..], [0x01, 0x01, 0x21, 0x02]);
    }

    #[tokio::test]
    async fn test_set_custom_eq_no_partner() {
        use airoha::race::{self, FrameKind};
        use futures::FutureExt;

        let (host, device) = tokio::io::duplex(1024);
        let mut client = Client::new(gaia::Codec::new(4).wrap(host));
        let (race, mut port) = race::channel();
        let service = Service::new(client.handle()).with_race(race);
        tokio::spawn(async move { client.run().await });
        let mut device = gaia::Codec::new(4).wrap(device);

        let fake = async {
            respond(&mut device, 0x00, &[0x02]).await;

            let destinations = port.outgoing.recv().await.unwrap();
            assert_eq!(destinations.command, race::CMD_RELAY_DESTINATIONS);
            port.incoming.send(race::Frame::new(FrameKind::Response, 0x0d00, &[0x00, 0x00][..])).unwrap();
        };

        let (result, ()) = tokio::join!(service.set_custom_eq(&[1.0, 0.0, 0.0, 0.0, 0.0]), fake);
        assert!(matches!(result, Err(Error::Peq(airoha::peq::Error::NoPartner))));

        // Neither the preset nor the curve has been changed.
        assert!(device.next().now_or_never().is_none());
        assert!(port.outgoing.try_recv().is_err());
    }

    #[tokio::test]
    async fn test_preview_custom_eq() {
        use airoha::peq::{self, FilterType, UiBand, UiData};
        use airoha::race::{self, FrameKind};

        let (host, device) = tokio::io::duplex(1024);
        let mut client = Client::new(gaia::Codec::new(4).wrap(host));
        let (race, mut port) = race::channel();
        let service = Service::new(client.handle()).with_race(race);
        tokio::spawn(async move { client.run().await });
        let mut device = gaia::Codec::new(4).wrap(device);

        // UI data like on the AMIRON 300: five enabled bands.
        let band = |filter, frequency| UiBand {
            enabled: true, filter, frequency, gain: 0, bandwidth: frequency * 100 / 70, q: 70,
        };
        let disabled = UiBand { enabled: false, filter: FilterType::Peaking, frequency: 0, gain: 0, bandwidth: 0, q: 0 };
        let ui = UiData {
            auto_rescale: true,
            reserved: [0; 4],
            bands: [
                band(FilterType::LowShelf, 15000), band(FilterType::Peaking, 25000),
                band(FilterType::Peaking, 100000), band(FilterType::Peaking, 400000),
                band(FilterType::HighShelf, 800000),
                disabled, disabled, disabled, disabled, disabled,
            ],
        };
        let ext = [0x65, 0, 0, 0, 0x65, 0, 0, 0, 0x06, 0, 0, 0, 0x05, 0, 0, 0, 0, 0];

        let nvkey_response = |data: &[u8]| {
            let mut payload = (data.len() as u16).to_le_bytes().to_vec();
            payload.extend_from_slice(data);
            race::Frame::new(FrameKind::Response, 0x0a00, payload)
        };

        let fake = async {
            respond(&mut device, 0x00, &[0x02]).await;

            let read = port.outgoing.recv().await.unwrap();
            assert_eq!((read.command, &read.payload[..]), (0x0a00, &[0x00, 0xef, 0xe8, 0x03][..]));
            port.incoming.send(nvkey_response(&ui.encode())).unwrap();

            let read = port.outgoing.recv().await.unwrap();
            assert_eq!(&read.payload[..2], &[0x10, 0xef]);
            port.incoming.send(nvkey_response(&ext)).unwrap();

            let ui_frame = port.outgoing.recv().await.unwrap();
            let coefficients = port.outgoing.recv().await.unwrap();

            // The preset is only changed after that, as the curve would replace
            // it otherwise.
            let early = tokio::time::timeout(Duration::from_millis(20), device.next()).await;
            assert!(early.is_err());
            port.incoming.send(race::Frame::new(FrameKind::Response, 0x0e03, &[0x00][..])).unwrap();
            respond(&mut device, 0x45, &[0x00]).await;

            (ui_frame, coefficients)
        };

        let (result, preset, (ui_frame, coefficients)) = tokio::join!(
            service.preview_custom_eq(&[6.0, 0.0, 0.0, 0.0, -1.5]),
            async {
                tokio::time::sleep(Duration::from_millis(1)).await;
                service.set(SettingValue::EqPreset(crate::types::EqPreset::Off)).await
            },
            fake,
        );
        result.unwrap();
        preset.unwrap();

        // UI data with the new gains and a rescale value of 0, twice.
        assert_eq!(ui_frame.command, 0x0e2b);
        assert_eq!(&ui_frame.payload[185..], &[0; 8]);
        let sent = UiData::decode(&ui_frame.payload[..185]).unwrap();
        let gains: Vec<i32> = sent.enabled().map(|b| b.gain).collect();
        assert_eq!(gains, [600, 0, 0, 0, -150]);
        assert_eq!(sent.bands[0].bandwidth, ui.bands[0].bandwidth);

        // Coefficients for the A2DP path and the sample rates of the device
        // (44.1 and 48 kHz).
        assert_eq!(coefficients.command, 0x0e03);
        assert_eq!(coefficients.payload[0], peq::PATH_A2DP);
        let sets = peq::decode_table(&coefficients.payload[1..]).unwrap();
        let rates: Vec<_> = sets.iter().map(|s| s.rate).collect();
        assert_eq!(rates, [peq::SampleRate::R44_1, peq::SampleRate::R48]);
        assert_eq!(sets[0].stages.len(), 5);

        // Out of range.
        let result = service.preview_custom_eq(&[7.0, 0.0, 0.0, 0.0, 0.0]).await;
        assert!(matches!(result, Err(Error::InvalidValue)));
    }

    #[tokio::test]
    async fn test_events() {
        let (service, mut device) = setup();
        let mut events = service.events().await.unwrap();

        // Registration for notifications, not answered.
        let registration = receive(&mut device, 0x01).await;
        assert_eq!(&registration.payload[..], &[FEATURE]);

        // Only registers once.
        let _events = service.events().await.unwrap();
        let (result, _) = tokio::join!(service.model(), respond(&mut device, 0x00, &[0x02]));
        assert_eq!(result.unwrap(), Model::Amiron300);

        device.send(packet(PacketKind::Notification, 0x60, &[0x01])).await.unwrap();
        device.send(packet(PacketKind::Notification, 0x36, &[0x02])).await.unwrap();
        device.send(packet(PacketKind::Notification, 0x41, &[0x09, 0x1e, 0x09, 0x00])).await.unwrap();
        device.send(packet(PacketKind::Notification, 0x7c, &[0x01, 0x04])).await.unwrap();
        device.send(packet(PacketKind::Notification, 0x49, &[0x00])).await.unwrap();
        device.send(packet(PacketKind::Notification, 0x7a, &[0x42])).await.unwrap();

        assert_eq!(events.next().await, Some(Event::Setting(SettingValue::AncMode(AncMode::Transparency))));
        assert_eq!(events.next().await, Some(Event::AdaptiveAncLevel(2)));
        assert_eq!(events.next().await, Some(Event::RemainingTime(RemainingTime::Earbuds {
            left: Some(Duration::from_secs(9 * 3600 + 30 * 60)),
            right: Some(Duration::from_secs(9 * 3600)),
        })));
        assert_eq!(events.next().await, Some(Event::Setting(SettingValue::DolbyAtmos(true))));
        assert_eq!(events.next().await, Some(Event::Setting(SettingValue::HeadTracking(false))));
        assert_eq!(events.next().await, Some(Event::PlayStatus(PlayStatus::Playing)));
        assert_eq!(events.next().await, Some(Event::Unknown { command: 0x7a, payload: Bytes::from_static(&[0x42]) }));
    }
}
