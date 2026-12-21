//! Transient state of the buds.
//!
//! In contrast to [settings][`super::settings`], this describes what the buds
//! are currently doing and is not stored persistently. It is accessed via the
//! same RPCs, and changes are reported together with settings changes.

use num_enum::{FromPrimitive, IntoPrimitive};

use crate::protocol::types;
use crate::protocol::types::transient_state::ValueOneof;


#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive)]
pub enum StateId {
    LiveTranslate = 1,
    BedtimeMode = 2,
    MicMute = 3,
    PhoneBooth = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateValue {
    LiveTranslate(LiveTranslateStatus),
    BedtimeMode(bool),
    MicMute(MicMuteState),
    PhoneBooth(PhoneBoothMode),
}

impl StateValue {
    pub fn id(&self) -> StateId {
        match self {
            StateValue::LiveTranslate(_) => StateId::LiveTranslate,
            StateValue::BedtimeMode(_) => StateId::BedtimeMode,
            StateValue::MicMute(_) => StateId::MicMute,
            StateValue::PhoneBooth(_) => StateId::PhoneBooth,
        }
    }
}

impl From<ValueOneof> for StateValue {
    fn from(value: ValueOneof) -> Self {
        match value {
            ValueOneof::LiveTranslate(x) => StateValue::LiveTranslate(LiveTranslateStatus::from_primitive(x.status)),
            ValueOneof::BedtimeMode(x) => StateValue::BedtimeMode(x),
            ValueOneof::MicMute(x) => StateValue::MicMute(MicMuteState {
                call_controllable: x.call_controllable,
                muted: x.muted,
                reason: MicMuteReason::from_primitive(x.reason),
            }),
            ValueOneof::PhoneBooth(x) => StateValue::PhoneBooth(PhoneBoothMode::from_primitive(x)),
        }
    }
}

impl From<StateValue> for ValueOneof {
    fn from(value: StateValue) -> Self {
        match value {
            StateValue::LiveTranslate(x) => ValueOneof::LiveTranslate(types::LiveTranslateState {
                status: x.into(),
                ..Default::default()
            }),
            StateValue::BedtimeMode(x) => ValueOneof::BedtimeMode(x),
            StateValue::MicMute(x) => ValueOneof::MicMute(types::MicMuteState {
                call_controllable: x.call_controllable,
                muted: x.muted,
                reason: x.reason.into(),
            }),
            StateValue::PhoneBooth(x) => ValueOneof::PhoneBooth(x.into()),
        }
    }
}

/// Message for requesting the current value of the given state.
///
/// State is selected by which field is set. The value of the field is ignored.
impl From<StateId> for types::TransientState {
    fn from(id: StateId) -> Self {
        let value = match id {
            StateId::LiveTranslate => ValueOneof::LiveTranslate(Default::default()),
            StateId::BedtimeMode => ValueOneof::BedtimeMode(Default::default()),
            StateId::MicMute => ValueOneof::MicMute(Default::default()),
            StateId::PhoneBooth => ValueOneof::PhoneBooth(Default::default()),
        };

        Self { value_oneof: Some(value) }
    }
}


#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum LiveTranslateStatus {
    Inactive = 1,
    StartPending = 2,
    Paused = 3,
    Running = 4,

    #[num_enum(catch_all)]
    Unknown(i32),
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MicMuteState {
    /// Whether the phone can mute and unmute the current call.
    pub call_controllable: bool,
    pub muted: bool,
    pub reason: MicMuteReason,
}

/// Reason for the last change of the microphone mute state.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum MicMuteReason {
    App = 1,
    Gesture = 2,
    Ohd = 3,

    #[num_enum(catch_all)]
    Unknown(i32),
}


#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoPrimitive, FromPrimitive)]
pub enum PhoneBoothMode {
    Enable = 1,
    EnableWithHeartbeat = 2,
    Disable = 3,
    Heartbeat = 4,

    #[num_enum(catch_all)]
    Unknown(i32),
}


pub trait State {
    type Type;

    fn id(&self) -> StateId;
    fn from_var(var: StateValue) -> Option<Self::Type>;
}

impl State for StateId {
    type Type = StateValue;

    fn id(&self) -> StateId {
        *self
    }

    fn from_var(var: StateValue) -> Option<Self::Type> {
        Some(var)
    }
}


pub mod id {
    use super::*;

    pub struct LiveTranslate;
    pub struct BedtimeMode;
    pub struct MicMute;
    pub struct PhoneBooth;

    impl State for LiveTranslate {
        type Type = LiveTranslateStatus;

        fn id(&self) -> StateId {
            StateId::LiveTranslate
        }

        fn from_var(var: StateValue) -> Option<Self::Type> {
            match var {
                StateValue::LiveTranslate(x) => Some(x),
                _ => None,
            }
        }
    }

    impl State for BedtimeMode {
        type Type = bool;

        fn id(&self) -> StateId {
            StateId::BedtimeMode
        }

        fn from_var(var: StateValue) -> Option<Self::Type> {
            match var {
                StateValue::BedtimeMode(x) => Some(x),
                _ => None,
            }
        }
    }

    impl State for MicMute {
        type Type = MicMuteState;

        fn id(&self) -> StateId {
            StateId::MicMute
        }

        fn from_var(var: StateValue) -> Option<Self::Type> {
            match var {
                StateValue::MicMute(x) => Some(x),
                _ => None,
            }
        }
    }

    impl State for PhoneBooth {
        type Type = PhoneBoothMode;

        fn id(&self) -> StateId {
            StateId::PhoneBooth
        }

        fn from_var(var: StateValue) -> Option<Self::Type> {
            match var {
                StateValue::PhoneBooth(x) => Some(x),
                _ => None,
            }
        }
    }
}


#[cfg(test)]
mod test {
    use prost::Message;

    use super::*;

    #[test]
    fn decode_state() {
        // Values sent by the Pixel Buds Pro 2.
        let messages: [(&[u8], StateValue); 5] = [
            (&[0x0a, 0x02, 0x08, 0x01], StateValue::LiveTranslate(LiveTranslateStatus::Inactive)),
            (&[0x10, 0x00], StateValue::BedtimeMode(false)),
            (&[0x10, 0x01], StateValue::BedtimeMode(true)),
            (&[0x1a, 0x00], StateValue::MicMute(MicMuteState {
                call_controllable: false,
                muted: false,
                reason: MicMuteReason::Unknown(0),
            })),
            (&[0x20, 0x03], StateValue::PhoneBooth(PhoneBoothMode::Disable)),
        ];

        for (data, expected) in messages {
            let state = types::TransientState::decode(data).unwrap();
            assert_eq!(StateValue::from(state.value_oneof.unwrap()), expected);

            // Everything we decode needs to be encoded the same way.
            let state = types::TransientState { value_oneof: Some(expected.into()) };
            assert_eq!(state.encode_to_vec(), data);
        }
    }

    #[test]
    fn request_selects_state() {
        for id in [StateId::LiveTranslate, StateId::BedtimeMode, StateId::MicMute, StateId::PhoneBooth] {
            let data = types::TransientState::from(id).encode_to_vec();

            // Even if the value is empty, the field itself needs to be sent.
            assert_eq!(i32::from(data[0] >> 3), i32::from(id));
        }
    }
}
