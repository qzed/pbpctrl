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

    /// Preset of the EQ, as choices. One of them is named
    /// [`choice::CUSTOM`](super::choice::CUSTOM) if there is a
    /// [`CUSTOM_EQ`], which only applies while it is selected.
    pub const EQ_PRESET: PropertyId = PropertyId::from_static("eq-preset");

    /// Custom EQ, as gains. Changing it selects it as [`EQ_PRESET`]. Some
    /// devices keep it while another preset is selected, others only have one
    /// set of gains, which presets replace.
    pub const CUSTOM_EQ: PropertyId = PropertyId::from_static("custom-eq");

    /// All well-known properties.
    pub const ALL: [PropertyId; 5] = [ANC_MODE, LOW_LATENCY, NAME, EQ_PRESET, CUSTOM_EQ];
}

/// Names of choices of well-known properties.
pub mod choice {
    use crate::ChoiceName;

    /// The custom EQ, for the EQ preset.
    pub const CUSTOM: ChoiceName = ChoiceName::from_static("custom");
}

/// Well-known groups. The order to show them is up to the vendor crates, see
/// [`Description::groups`](crate::Description::groups).
pub mod group {
    use crate::GroupId;

    /// Which of several connected devices audio is played from.
    pub const SOURCE: GroupId = GroupId::from_static("source");

    /// Noise cancellation and transparency.
    pub const NOISE_CONTROL: GroupId = GroupId::from_static("noise-control");

    /// EQ, i.e. presets and the custom EQ.
    pub const EQUALIZER: GroupId = GroupId::from_static("equalizer");

    /// Audio, e.g. balance, spatial audio, and codecs.
    pub const SOUND: GroupId = GroupId::from_static("sound");

    /// Touch controls and what they do.
    pub const TOUCH_CONTROLS: GroupId = GroupId::from_static("touch-controls");

    /// Wearing the device: what happens when putting it on or taking it off,
    /// and how it fits.
    pub const WEARING: GroupId = GroupId::from_static("wearing");

    /// Calls, e.g. sidetone.
    pub const CALLS: GroupId = GroupId::from_static("calls");

    /// Hearing protection, e.g. volume exposure.
    pub const HEARING: GroupId = GroupId::from_static("hearing");

    /// Voice prompts and their language.
    pub const VOICE_PROMPTS: GroupId = GroupId::from_static("voice-prompts");

    /// Charging case, e.g. its sounds and whether the buds are in it.
    pub const CASE: GroupId = GroupId::from_static("case");

    /// Playback of the connected source, e.g. skipping to the next track.
    pub const PLAYBACK: GroupId = GroupId::from_static("playback");

    /// The device itself and anything else, e.g. its name and auto-off.
    pub const DEVICE: GroupId = GroupId::from_static("device");

    /// Firmware versions in the details.
    pub const FIRMWARE: GroupId = GroupId::from_static("firmware");

    /// Serial numbers in the details.
    pub const SERIAL_NUMBERS: GroupId = GroupId::from_static("serial-numbers");

    /// Hardware in the details, e.g. the color and hardware versions.
    pub const HARDWARE: GroupId = GroupId::from_static("hardware");

    /// All well-known groups.
    pub const ALL: [GroupId; 15] = [
        SOURCE, NOISE_CONTROL, EQUALIZER, SOUND, TOUCH_CONTROLS, WEARING, CALLS, HEARING, VOICE_PROMPTS,
        CASE, PLAYBACK, DEVICE, FIRMWARE, SERIAL_NUMBERS, HARDWARE,
    ];
}


/// Well-known fields of device details, see `Description::details`.
pub mod detail {
    use crate::action::FieldInfo;
    use crate::id::FieldId;
    use crate::info::{Info, Part, Prominence};

    use super::group;

    /// Color of the device, as text.
    pub const COLOR: FieldId = FieldId::from_static("color");

    /// Firmware version of a part of the device, as text.
    pub const fn firmware(part: Part) -> FieldId {
        match part {
            Part::Device => FieldId::from_static("firmware"),
            Part::Left => FieldId::from_static("firmware-left"),
            Part::Right => FieldId::from_static("firmware-right"),
            Part::Case => FieldId::from_static("firmware-case"),
        }
    }

    /// Serial number of a part of the device, as text.
    pub const fn serial_number(part: Part) -> FieldId {
        match part {
            Part::Device => FieldId::from_static("serial-number"),
            Part::Left => FieldId::from_static("serial-number-left"),
            Part::Right => FieldId::from_static("serial-number-right"),
            Part::Case => FieldId::from_static("serial-number-case"),
        }
    }

    /// Description of the color field, in the hardware group.
    pub fn color_info() -> FieldInfo {
        text(COLOR, Info::new("Color").group(group::HARDWARE))
    }

    /// Description of the firmware version field of a part, in the firmware
    /// group.
    pub fn firmware_info(part: Part) -> FieldInfo {
        text(firmware(part), Info::new("Firmware version").group(group::FIRMWARE).part(part))
    }

    /// Description of the serial number field of a part, in the serial
    /// numbers group.
    pub fn serial_number_info(part: Part) -> FieldInfo {
        text(serial_number(part), Info::new("Serial number").group(group::SERIAL_NUMBERS).part(part))
    }

    /// Field with text that is shown when asking for details.
    pub fn text(id: FieldId, info: Info) -> FieldInfo {
        FieldInfo { info: info.prominence(Prominence::Detail), ..FieldInfo::text(id, "") }
    }
}


#[cfg(test)]
mod test {
    use super::*;
    use crate::info::Part;

    #[test]
    fn test_unique() {
        for (i, id) in property::ALL.iter().enumerate() {
            assert!(!property::ALL[..i].contains(id), "{id}");
        }

        for (i, id) in group::ALL.iter().enumerate() {
            assert!(!group::ALL[..i].contains(id), "{id}");
        }

        let parts = [Part::Device, Part::Left, Part::Right, Part::Case];
        let details: Vec<_> = parts.into_iter()
            .flat_map(|part| [detail::firmware(part), detail::serial_number(part)])
            .chain([detail::COLOR])
            .collect();

        for (i, id) in details.iter().enumerate() {
            assert!(!details[..i].contains(id), "{id}");
        }

        // Detail fields are in well-known groups.
        let fields = parts.into_iter()
            .flat_map(|part| [detail::firmware_info(part), detail::serial_number_info(part)])
            .chain([detail::color_info()]);

        for field in fields {
            let group = field.info.group.expect("detail fields have a group");
            assert!(group::ALL.contains(&group), "{}", field.id);
        }

        assert_eq!(detail::firmware_info(Part::Left).info.title(), "Firmware version (left bud)");
        assert_eq!(detail::serial_number_info(Part::Device).info.title(), "Serial number");
    }
}
