//! High-level access to information, settings, and events.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;

use futures::{Stream, StreamExt};

use gaia::{ClientHandle, CommandId, PacketKind};
use tokio::time::Instant;

use crate::settings::{InvalidValue, SettingId, SettingValue};
use crate::types::{Battery, FirmwareVersion, InvalidPayload, Model, RemainingTime};
use crate::{FEATURE, VENDOR};


/// Commands for reading information, i.e. not settings.
mod cmd {
    pub const DEVICE_TYPE: u8 = 0x00;
    pub const SERIAL_NUMBERS: u8 = 0x02;
    pub const BATTERY: u8 = 0x06;
    pub const FIRMWARE_VERSIONS: u8 = 0x14;
    pub const ADAPTIVE_ANC_LEVEL: u8 = 0x36;
    pub const REMAINING_TIME: u8 = 0x41;
    pub const NAME: u8 = 0x4a;
}

/// Time after writing the ANC mode during which it must not be read.
///
/// On the AMIRON 300, reading the mode returns the new one about 2.3 seconds
/// after the write has been acknowledged, and the previous one before that.
/// Reading it within the first 0.7 to 1 second cancels the switch.
pub const ANC_MODE_SETTLE_TIME: Duration = Duration::from_millis(2500);


/// Error returned by [`Service`] operations.
#[derive(Debug)]
pub enum Error {
    /// Communication with the device failed.
    Gaia(gaia::Error),

    /// The device sent a payload that could not be decoded.
    InvalidPayload { command: u8, payload: Bytes },

    /// The value or command cannot be sent to the device.
    InvalidValue,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gaia(e) => write!(f, "{e}"),
            Self::InvalidPayload { command, payload } => {
                write!(f, "invalid payload for command 0x{command:02x}: {payload:02x?}")
            },
            Self::InvalidValue => write!(f, "invalid value"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Gaia(e) => Some(e),
            _ => None,
        }
    }
}

impl From<gaia::Error> for Error {
    fn from(e: gaia::Error) -> Self {
        Self::Gaia(e)
    }
}

impl From<InvalidValue> for Error {
    fn from(_: InvalidValue) -> Self {
        Self::InvalidValue
    }
}


/// Event sent by the device.
///
/// The device sends notifications without prior subscription: Battery and
/// remaining time periodically, settings when they are changed on the device
/// itself (e.g. the ANC mode via touch controls), but not when they are
/// changed via [`Service::set`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Battery(Battery),
    RemainingTime(RemainingTime),

    /// Current level of adaptive ANC. Changes after entering or leaving ANC
    /// mode if adaptive ANC is enabled, zero when not in ANC mode.
    AdaptiveAncLevel(u8),

    /// A setting has been changed on the device.
    Setting(SettingValue),

    /// Notification that could not be decoded.
    Unknown { command: u8, payload: Bytes },
}

impl Event {
    fn decode(command: u8, payload: Bytes) -> Self {
        let event = match command {
            cmd::BATTERY => Battery::decode(&payload).map(Self::Battery),
            cmd::REMAINING_TIME => RemainingTime::decode(&payload).map(Self::RemainingTime),
            cmd::ADAPTIVE_ANC_LEVEL => single_byte(&payload).map(Self::AdaptiveAncLevel),
            _ => match SettingId::ALL.into_iter().find(|id| id.read_command() == command) {
                Some(id) => id.decode(&payload).map(Self::Setting),
                None => Err(InvalidPayload),
            },
        };

        event.unwrap_or(Self::Unknown { command, payload })
    }
}


/// Access to a beyerdynamic device via a GAIA client.
///
/// Calls for commands that the device does not support fail with a timeout,
/// as the device does not respond to them at all.
#[derive(Debug, Clone)]
pub struct Service {
    handle: ClientHandle,
    anc_mode_written: Arc<Mutex<Option<Instant>>>,
}

impl Service {
    pub fn new(handle: ClientHandle) -> Self {
        Self {
            handle,
            anc_mode_written: Arc::new(Mutex::new(None)),
        }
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

    /// Model of the device.
    pub async fn model(&self) -> Result<Model, Error> {
        self.read(cmd::DEVICE_TYPE, Model::decode).await
    }

    /// Serial numbers, one for each bud on earbuds.
    pub async fn serial_numbers(&self) -> Result<Vec<String>, Error> {
        self.read(cmd::SERIAL_NUMBERS, crate::types::decode_serial_numbers).await
    }

    /// Battery levels.
    pub async fn battery(&self) -> Result<Battery, Error> {
        self.read(cmd::BATTERY, Battery::decode).await
    }

    /// Remaining battery time.
    pub async fn remaining_time(&self) -> Result<RemainingTime, Error> {
        self.read(cmd::REMAINING_TIME, RemainingTime::decode).await
    }

    /// Firmware versions, see [`FirmwareVersion::decode_list`].
    pub async fn firmware_versions(&self) -> Result<Vec<FirmwareVersion>, Error> {
        self.read(cmd::FIRMWARE_VERSIONS, FirmwareVersion::decode_list).await
    }

    /// Name of the device.
    pub async fn name(&self) -> Result<String, Error> {
        self.read(cmd::NAME, |p| Ok(String::from_utf8_lossy(p).into_owned())).await
    }

    /// Current level of adaptive ANC, see [`Event::AdaptiveAncLevel`].
    pub async fn adaptive_anc_level(&self) -> Result<u8, Error> {
        self.read(cmd::ADAPTIVE_ANC_LEVEL, single_byte).await
    }

    /// Read a setting.
    ///
    /// Reading the ANC mode waits until [`ANC_MODE_SETTLE_TIME`] has passed
    /// since it has last been written via this service or one of its clones.
    pub async fn get(&self, id: SettingId) -> Result<SettingValue, Error> {
        if id == SettingId::AncMode {
            let written = *self.anc_mode_written.lock().unwrap();

            if let Some(written) = written {
                tokio::time::sleep_until(written + ANC_MODE_SETTLE_TIME).await;
            }
        }

        self.read(id.read_command(), |p| id.decode(p)).await
    }

    /// Change a setting.
    pub async fn set(&self, value: SettingValue) -> Result<(), Error> {
        let id = value.id();
        let payload = value.encode()?;

        let response = self.write_raw(id.write_command(), payload.clone()).await?;

        if id == SettingId::AncMode {
            *self.anc_mode_written.lock().unwrap() = Some(Instant::now());
        }

        // The device echoes the value. That does not necessarily mean that it
        // has been applied though.
        if response[..] != payload[..] {
            tracing::warn!(setting=%id, ?payload, ?response, "device did not echo written value");
        }

        Ok(())
    }

    /// Subscribe to events sent by the device.
    pub fn events(&self) -> Result<impl Stream<Item = Event> + Unpin + use<>, Error> {
        let notifications = self.handle.notifications()?;

        let events = notifications.filter_map(|packet| {
            let event = (packet.vendor == VENDOR
                    && packet.command.feature() == FEATURE
                    && packet.kind == PacketKind::Notification)
                .then(|| Event::decode(packet.command.id(), packet.payload));

            std::future::ready(event)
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


#[cfg(test)]
mod test {
    use super::*;
    use crate::codec::Codec;
    use crate::types::AncMode;

    use futures::SinkExt;
    use gaia::{Client, Packet};
    use tokio::io::DuplexStream;
    use tokio_util::codec::Framed;

    type Device = Framed<DuplexStream, Codec>;

    fn setup() -> (Service, Device) {
        let (host, device) = tokio::io::duplex(1024);

        let mut client = Client::new(Codec::new(4).wrap(host));
        let service = Service::new(client.handle());
        tokio::spawn(async move { client.run().await });

        (service, Codec::new(4).wrap(device))
    }

    fn packet(kind: PacketKind, id: u8, payload: &[u8]) -> Packet {
        Packet {
            vendor: VENDOR,
            command: CommandId::new(FEATURE, id),
            kind,
            payload: Bytes::copy_from_slice(payload),
        }
    }

    /// Receive a command and respond with the given payload.
    async fn respond(device: &mut Device, id: u8, response: &[u8]) -> Packet {
        let packet = device.next().await.unwrap().unwrap();
        assert_eq!(packet.command, CommandId::new(FEATURE, id));

        device.send(self::packet(PacketKind::Response, id, response)).await.unwrap();
        packet
    }

    #[tokio::test]
    async fn test_read() {
        let (service, mut device) = setup();

        let (battery, _) = tokio::join!(service.battery(), respond(&mut device, 0x06, &[0x5f, 0x5a, 0x19]));
        assert_eq!(battery.unwrap(), Battery::Earbuds { left: 95, right: 90, case: 25 });

        let (setting, _) = tokio::join!(service.get(SettingId::EqPreset), respond(&mut device, 0x44, &[0x09]));
        assert_eq!(setting.unwrap(), SettingValue::EqPreset(crate::types::EqPreset::Neutral));

        let (result, _) = tokio::join!(service.battery(), respond(&mut device, 0x06, &[0x01, 0x02]));
        assert!(matches!(result, Err(Error::InvalidPayload { command: 0x06, .. })));
    }

    #[tokio::test]
    async fn test_write() {
        let (service, mut device) = setup();

        let value = SettingValue::TransparencyLevel(3);
        let (result, packet) = tokio::join!(service.set(value), respond(&mut device, 0x33, &[0x03]));

        result.unwrap();
        assert_eq!(packet.payload, Bytes::from_static(&[0x03]));

        // invalid values must not be sent
        let result = service.set(SettingValue::TransparencyLevel(6)).await;
        assert!(matches!(result, Err(Error::InvalidValue)));
    }

    #[tokio::test(start_paused = true)]
    async fn test_anc_mode_settle_time() {
        let (service, mut device) = setup();

        let value = SettingValue::AncMode(AncMode::Anc);
        let (result, _) = tokio::join!(service.set(value), respond(&mut device, 0x61, &[0x02]));
        result.unwrap();

        let written = Instant::now();

        // Other commands are not delayed.
        let (result, _) = tokio::join!(service.battery(), respond(&mut device, 0x06, &[0x5f, 0x5a, 0x19]));
        result.unwrap();
        assert!(written.elapsed() < Duration::from_millis(100));

        // Reading the ANC mode is.
        let (result, _) = tokio::join!(service.get(SettingId::AncMode), respond(&mut device, 0x60, &[0x02]));
        assert_eq!(result.unwrap(), SettingValue::AncMode(AncMode::Anc));
        assert!(written.elapsed() >= ANC_MODE_SETTLE_TIME);
    }

    #[tokio::test]
    async fn test_events() {
        let (service, mut device) = setup();
        let mut events = service.events().unwrap();

        // make sure the subscription is registered before the device sends anything
        let (result, _) = tokio::join!(service.model(), respond(&mut device, 0x00, &[0x02]));
        assert_eq!(result.unwrap(), Model::Amiron300);

        device.send(packet(PacketKind::Notification, 0x60, &[0x01])).await.unwrap();
        device.send(packet(PacketKind::Notification, 0x36, &[0x02])).await.unwrap();
        device.send(packet(PacketKind::Notification, 0x41, &[0x09, 0x1e, 0x09, 0x00])).await.unwrap();
        device.send(packet(PacketKind::Notification, 0x7a, &[0x42])).await.unwrap();

        assert_eq!(events.next().await, Some(Event::Setting(SettingValue::AncMode(AncMode::Transparency))));
        assert_eq!(events.next().await, Some(Event::AdaptiveAncLevel(2)));
        assert_eq!(events.next().await, Some(Event::RemainingTime(RemainingTime::Earbuds {
            left: Duration::from_secs(9 * 3600 + 30 * 60),
            right: Duration::from_secs(9 * 3600),
        })));
        assert_eq!(events.next().await, Some(Event::Unknown { command: 0x7a, payload: Bytes::from_static(&[0x42]) }));
    }
}
