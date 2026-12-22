//! Touch controls, voice prompts, and media control.
//!
//! Value tables and the actions offered per gesture are taken from the
//! beyerdynamic app (version 3.1).

use std::fmt;

use num_enum::{FromPrimitive, IntoPrimitive};

use crate::types::{InvalidPayload, Model};


/// Side or button a touch control belongs to.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoPrimitive, FromPrimitive)]
pub enum Side {
    Left = 0,
    Right = 1,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl Side {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Unknown(_) => "unknown",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(value) => write!(f, "unknown ({value})"),
            _ => write!(f, "{}", self.as_str()),
        }
    }
}


/// Touch gesture.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoPrimitive, FromPrimitive)]
pub enum Gesture {
    SingleTap = 0,
    DoubleTap = 1,
    TripleTap = 2,
    LongPress = 3,
    SingleTapLongPress = 4,
    DoubleTapLongPress = 5,
    FourTaps = 6,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl Gesture {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SingleTap => "single-tap",
            Self::DoubleTap => "double-tap",
            Self::TripleTap => "triple-tap",
            Self::LongPress => "long-press",
            Self::SingleTapLongPress => "single-tap-long-press",
            Self::DoubleTapLongPress => "double-tap-long-press",
            Self::FourTaps => "four-taps",
            Self::Unknown(_) => "unknown",
        }
    }

    /// Actions the app offers for this gesture on the given model. The
    /// device does not necessarily reject others.
    pub fn offered_actions(&self, model: Model) -> &'static [Action] {
        use Action::*;

        match (model, self) {
            (Model::Amiron300, Gesture::SingleTap) => &[None, PlayPause],
            (Model::Amiron300, Gesture::DoubleTap)
            | (Model::Amiron300, Gesture::TripleTap)
            | (Model::Amiron300, Gesture::SingleTapLongPress) => {
                &[None, PlayPause, NextTrack, PreviousTrack, VoiceAssistant, SwitchAncMode]
            },
            (Model::Amiron300, Gesture::LongPress) => &[None, VolumeUp, VolumeDown],
            _ => &[],
        }
    }
}

impl fmt::Display for Gesture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(value) => write!(f, "unknown ({value})"),
            _ => write!(f, "{}", self.as_str()),
        }
    }
}


/// Action of a touch control.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoPrimitive, FromPrimitive)]
pub enum Action {
    None = 0,
    PlayPause = 1,
    NextTrack = 2,
    PreviousTrack = 3,
    VoiceAssistant = 4,
    VolumeUp = 5,
    VolumeDown = 6,
    SwitchAncMode = 7,
    SwitchTransparency = 8,
    SwitchAudioSource = 9,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl Action {
    pub const ALL: [Action; 10] = [
        Action::None,
        Action::PlayPause,
        Action::NextTrack,
        Action::PreviousTrack,
        Action::VoiceAssistant,
        Action::VolumeUp,
        Action::VolumeDown,
        Action::SwitchAncMode,
        Action::SwitchTransparency,
        Action::SwitchAudioSource,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::PlayPause => "play-pause",
            Self::NextTrack => "next-track",
            Self::PreviousTrack => "previous-track",
            Self::VoiceAssistant => "voice-assistant",
            Self::VolumeUp => "volume-up",
            Self::VolumeDown => "volume-down",
            Self::SwitchAncMode => "switch-anc-mode",
            Self::SwitchTransparency => "switch-transparency",
            Self::SwitchAudioSource => "switch-audio-source",
            Self::Unknown(_) => "unknown",
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(value) => write!(f, "unknown ({value})"),
            _ => write!(f, "{}", self.as_str()),
        }
    }
}


/// Gesture on one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Slot {
    pub side: Side,
    pub gesture: Gesture,
}

impl Slot {
    pub fn new(side: Side, gesture: Gesture) -> Self {
        Self { side, gesture }
    }

    fn decode(value: u8) -> Self {
        Self {
            side: Side::from_primitive(value >> 5),
            gesture: Gesture::from_primitive(value & 0x1f),
        }
    }

    fn encode(&self) -> u8 {
        (u8::from(self.side) << 5) | (u8::from(self.gesture) & 0x1f)
    }
}

impl fmt::Display for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.side, self.gesture)
    }
}


/// Touch control configuration: the action of each slot.
///
/// The AMIRON 300 has the single tap, double tap, triple tap, long press, and
/// single tap followed by long press gestures on both sides. The
/// configuration is always written as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchControls {
    pub slots: Vec<(Slot, Action)>,
}

impl TouchControls {
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        let (pairs, rest) = payload.as_chunks::<2>();
        if pairs.is_empty() || !rest.is_empty() {
            return Err(InvalidPayload);
        }

        let slots = pairs.iter()
            .map(|&[slot, action]| (Slot::decode(slot), Action::from_primitive(action)))
            .collect();

        Ok(Self { slots })
    }

    pub fn encode(&self) -> Vec<u8> {
        self.slots.iter()
            .flat_map(|(slot, action)| [slot.encode(), u8::from(*action)])
            .collect()
    }

    /// Action of the given slot, if the device has it.
    pub fn get(&self, slot: Slot) -> Option<Action> {
        self.slots.iter().find(|(s, _)| *s == slot).map(|(_, a)| *a)
    }

    /// Change the action of the given slot. Returns `false` if the device
    /// does not have it.
    pub fn set(&mut self, slot: Slot, action: Action) -> bool {
        match self.slots.iter_mut().find(|(s, _)| *s == slot) {
            Some((_, a)) => {
                *a = action;
                true
            },
            None => false,
        }
    }
}


/// Voice prompt types and whether they are enabled.
///
/// The types differ between models, see [`VoicePrompts::name`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoicePrompts {
    /// Leading byte of the payload, meaning unknown. Seen as 0 and 2 on the
    /// AMIRON 300, and 0 on the AVENTHO 300.
    pub index: u8,

    /// Type and whether it is enabled.
    pub prompts: Vec<(u8, bool)>,
}

impl VoicePrompts {
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        let (index, entries) = payload.split_first().ok_or(InvalidPayload)?;

        let prompts = entries.iter()
            .map(|e| match e & 0x03 {
                0 => Ok((e >> 2, true)),
                1 => Ok((e >> 2, false)),
                _ => Err(InvalidPayload),
            })
            .collect::<Result<_, _>>()?;

        Ok(Self { index: *index, prompts })
    }

    /// Payload for enabling or disabling a single type.
    pub fn encode_single(ty: u8, enabled: bool) -> Option<[u8; 2]> {
        (ty < 0x40).then_some([0x00, (ty << 2) | !enabled as u8])
    }

    /// Whether the given type is enabled, if the device has it.
    pub fn get(&self, ty: u8) -> Option<bool> {
        self.prompts.iter().find(|(t, _)| *t == ty).map(|(_, e)| *e)
    }

    /// Name of a voice prompt type on the given model.
    pub fn name(model: Model, ty: u8) -> Option<&'static str> {
        const AMIRON_300: [&str; 17] = [
            "power-off", "power-on", "battery-low", "anc-on", "transparency",
            "anc-off", "pairing", "connected", "volume-max", "volume-min",
            "ringtone", "single-tap", "double-tap", "triple-tap", "ear-connected",
            "double-tap-hold", "ear-disconnected",
        ];

        const AVENTHO_300: [&str; 10] = [
            "", "power", "battery", "bluetooth-connection", "anc-mode",
            "audio-codec", "connection", "transparency", "sidetone", "microphone",
        ];

        let names: &[&str] = match model {
            Model::Amiron300 => &AMIRON_300,
            Model::Aventho300 => &AVENTHO_300,
            Model::Unknown(_) => &[],
        };

        names.get(ty as usize).copied().filter(|n| !n.is_empty())
    }

    /// Types the app offers on the given model.
    pub fn offered(model: Model) -> &'static [u8] {
        match model {
            Model::Amiron300 => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13],
            Model::Aventho300 => &[1, 2, 3, 4, 5],
            Model::Unknown(_) => &[],
        }
    }
}


/// Playback state of the connected source.
///
/// The device only knows this if the source reports it via AVRCP. On Linux,
/// this requires a bridge between the media players and BlueZ, such as
/// BlueZ's `mpris-proxy`. Otherwise, the value stays at the last known state.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum PlayStatus {
    Playing = 0,
    Paused = 1,

    #[num_enum(catch_all)]
    Unknown(u8),
}

impl PlayStatus {
    pub fn decode(payload: &[u8]) -> Result<Self, InvalidPayload> {
        match *payload {
            [value] => Ok(Self::from_primitive(value)),
            _ => Err(InvalidPayload),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Unknown(_) => "unknown",
        }
    }
}

impl fmt::Display for PlayStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(value) => write!(f, "unknown ({value})"),
            _ => write!(f, "{}", self.as_str()),
        }
    }
}


/// Media control command.
///
/// Without a playback state reported by the source (see [`PlayStatus`]), the
/// AMIRON 300 responds only after about five seconds.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive)]
pub enum MediaControl {
    PlayPause = 0,
    PreviousTrack = 1,
    NextTrack = 2,
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_touch_controls() {
        // As read from an AMIRON 300.
        let payload = [
            0x00, 0x01, 0x01, 0x07, 0x02, 0x03, 0x03, 0x00, 0x04, 0x04,
            0x20, 0x01, 0x21, 0x07, 0x22, 0x02, 0x23, 0x00, 0x24, 0x00,
        ];

        let mut controls = TouchControls::decode(&payload).unwrap();
        assert_eq!(controls.slots.len(), 10);
        assert_eq!(controls.encode(), payload);

        let slot = Slot::new(Side::Left, Gesture::TripleTap);
        assert_eq!(controls.get(slot), Some(Action::PreviousTrack));

        let slot = Slot::new(Side::Right, Gesture::LongPress);
        assert_eq!(controls.get(slot), Some(Action::None));
        assert!(controls.set(slot, Action::VolumeUp));
        assert_eq!(controls.encode()[16..18], [0x23, 0x05]);

        assert!(!controls.set(Slot::new(Side::Left, Gesture::FourTaps), Action::None));

        assert_eq!(TouchControls::decode(&[0x00]), Err(InvalidPayload));
        assert_eq!(TouchControls::decode(&[]), Err(InvalidPayload));
    }

    #[test]
    fn test_voice_prompts() {
        let prompts = VoicePrompts::decode(&[0x00, 0x04, 0x08, 0x0c, 0x11, 0x14]).unwrap();
        assert_eq!(prompts.index, 0);
        assert_eq!(prompts.get(3), Some(true));
        assert_eq!(prompts.get(4), Some(false));
        assert_eq!(prompts.get(6), None);

        assert_eq!(VoicePrompts::encode_single(4, false), Some([0x00, 0x11]));
        assert_eq!(VoicePrompts::encode_single(3, true), Some([0x00, 0x0c]));

        assert_eq!(VoicePrompts::name(Model::Amiron300, 3), Some("anc-on"));
        assert_eq!(VoicePrompts::name(Model::Aventho300, 4), Some("anc-mode"));
        assert_eq!(VoicePrompts::name(Model::Aventho300, 0), None);

        assert_eq!(VoicePrompts::decode(&[]), Err(InvalidPayload));
        assert_eq!(VoicePrompts::decode(&[0x00, 0x02]), Err(InvalidPayload));
    }
}
