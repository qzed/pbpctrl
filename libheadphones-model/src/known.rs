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


/// Well-known fields of device details, see `Description::details`.
pub mod detail {
    use crate::action::FieldInfo;
    use crate::id::FieldId;
    use crate::info::Part;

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

    /// Description of the color field.
    pub fn color_info() -> FieldInfo {
        FieldInfo::text(COLOR, "Color")
    }

    /// Description of the firmware version field of a part.
    pub fn firmware_info(part: Part) -> FieldInfo {
        FieldInfo::text(firmware(part), with_part("Firmware version", part))
    }

    /// Description of the serial number field of a part.
    pub fn serial_number_info(part: Part) -> FieldInfo {
        FieldInfo::text(serial_number(part), with_part("Serial number", part))
    }

    fn with_part(label: &str, part: Part) -> String {
        match part {
            Part::Device => label.into(),
            part => format!("{label} ({})", part.label().to_lowercase()),
        }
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

        assert_eq!(detail::firmware_info(Part::Left).label, "Firmware version (left bud)");
        assert_eq!(detail::serial_number_info(Part::Device).label, "Serial number");
    }
}
