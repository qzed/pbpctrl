//! Well-known identifiers, which mean the same for all vendors, so that
//! frontends can refer to them, e.g. to offer the noise control mode in a
//! menu. Vendor crates use these where they apply, and may define others.

/// Well-known properties.
pub mod property {
    use crate::PropertyId;

    /// Noise control mode, as choices, e.g. noise cancellation or
    /// transparency. Vendors name their modes, but `off` always turns noise
    /// control off.
    pub const ANC_MODE: PropertyId = PropertyId::from_static("anc-mode");

    /// Whether the low latency mode is on, e.g. for games, as switch.
    pub const LOW_LATENCY: PropertyId = PropertyId::from_static("low-latency");

    /// Name of the device, as shown when connecting to it, as text.
    pub const NAME: PropertyId = PropertyId::from_static("name");

    /// All well-known properties.
    pub const ALL: [PropertyId; 3] = [ANC_MODE, LOW_LATENCY, NAME];
}

/// Well-known groups, in the order frontends should show them.
pub mod group {
    use crate::GroupId;

    /// Noise cancellation and transparency.
    pub const NOISE_CONTROL: GroupId = GroupId::from_static("noise-control");

    /// Audio, e.g. EQ, balance, and spatial audio.
    pub const SOUND: GroupId = GroupId::from_static("sound");

    /// Touch and gesture controls, and what happens when wearing the device.
    pub const CONTROLS: GroupId = GroupId::from_static("controls");

    /// Calls, e.g. sidetone.
    pub const CALLS: GroupId = GroupId::from_static("calls");

    /// Hearing protection, e.g. volume exposure.
    pub const HEARING: GroupId = GroupId::from_static("hearing");

    /// Voice prompts and their language.
    pub const VOICE_PROMPTS: GroupId = GroupId::from_static("voice-prompts");

    /// Bluetooth connections, e.g. multipoint and codecs.
    pub const CONNECTION: GroupId = GroupId::from_static("connection");

    /// The device itself, e.g. auto-off, placement in the case, and updates.
    pub const DEVICE: GroupId = GroupId::from_static("device");

    /// All well-known groups, in order.
    pub const ALL: [GroupId; 8] = [NOISE_CONTROL, SOUND, CONTROLS, CALLS, HEARING, VOICE_PROMPTS, CONNECTION, DEVICE];
}


#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_unique() {
        for (i, id) in property::ALL.iter().enumerate() {
            assert!(!property::ALL[..i].contains(id), "{id}");
        }

        for (i, id) in group::ALL.iter().enumerate() {
            assert!(!group::ALL[..i].contains(id), "{id}");
        }
    }
}
