# Notes

The Google Pixel Buds Pro rely on at least two different protocols apart from the standard audio profiles (HSP/HFP, A2DP, AVRCP):
- The Google Fast Pair Service (GFPS) protocol provides support for somewhat standardized events and actions (next to fast-pairing as advertised in its name).
  This includes battery status of the individual parts (left/right buds and case), multi-point audio source switching notifications, ringing for find-my-device actions, etc.
  See https://developers.google.com/nearby/fast-pair for details.
- The proprietary "Maestro" protocol is used to change settings on the buds (noise-cancelling, equalizer, balance, ...) and likely also update the firmware.

Note that while AVRCP can provide battery information, this only seems to be a single value for both buds combined and does not include the case.
Detailed battery information can only be obtained via the GFPS protocol.


## Google Fast Pair Service Protocol

See https://developers.google.com/nearby/fast-pair for a somewhat limited specification.
Unfortunately this is incomplete.
More details can be found in the Android source code, e.g. [here][gfps-android-0] and [here][gfps-android-1].
The Pixel Buds Pro, however, send additional messages with group and code numbers beyond the ones mentioned there.

The main part of this protocol is a [RFCOMM channel][gfps-rfcomm] which provides events, including battery notifications.
On the Pixel Buds Pro, this also seems to include events for changes to the ANC status (group 8, code 19).

[gfps-android-0]: https://cs.android.com/android/platform/superproject/+/master:out/soong/.intermediates/packages/modules/Connectivity/nearby/tests/multidevices/clients/test_support/fastpair_provider/proto/NearbyFastPairProviderLiteProtos/android_common/xref/srcjars.xref/android/nearby/fastpair/provider/EventStreamProtocol.java;drc=cb3bd7c37d630acb613e10f730c532128a02a3d5;l=69
[gfps-android-1]: https://cs.android.com/android/platform/superproject/+/master:packages/modules/Connectivity/nearby/tests/multidevices/clients/test_support/fastpair_provider/src/android/nearby/fastpair/provider/FastPairSimulator.java;l=1199;drc=cb3bd7c37d630acb613e10f730c532128a02a3d5?q=df21fe2c-2515-4fdb-8886-f12c4d67927c&ss=android%2Fplatform%2Fsuperproject
[gfps-rfcomm]: https://developers.google.com/nearby/fast-pair/specifications/extensions/messagestream


## Maestro Protocol

The "Maestro" protocol is a proprietary protocol for changing settings, used on the Pixel Buds Pro.
It's possible that this is targeted more generally at Google wearable devices.
The protocol not only allows for changing settings or getting hardware/firmware information, but also allows for subscribing to events, such as settings changes.

The protocol is implemented using the [pigweed RPC library](https://pigweed.dev/pw_rpc/), which is similar to [gRPC](https://grpc.io/) and relies on [protocol buffers](https://developers.google.com/protocol-buffers) for message encoding.
In addition, the RPC messages are wrapped in High-Level Data Link Control (HDLC) U-frames (an example for this is given [here](https://pigweed.dev/pw_hdlc/rpc_example/#module-pw-hdlc-rpc-example)).

### Noise Control While Not Worn

While no bud is worn, the Pixel Buds Pro 2 report the noise control mode (`current_ancr_state`) as 0, which is not one of the modes (1 to 4), and refuse to change it with the status `FailedPrecondition` (9).
With one bud worn, all modes can be set again, and with both worn, the previous mode is restored.
This depends on in-ear detection (`ohd`): With it turned off, the buds keep their mode while not worn, and it can be changed.
Taking both buds out or putting them back in closes the connection, after which the new mode can be read.

### Equalizer Presets

The buds only store the gains of the equalizer (`current_user_eq`), the presets are part of the Pixel Buds app.
It sets the following gains in dB, read from the Pixel Buds Pro while selecting each preset:

| Preset      | Low bass | Bass | Mid | Treble | Upper treble |
|-------------|---------:|-----:|----:|-------:|-------------:|
| Default     |        0 |    0 |   0 |      0 |            0 |
| Heavy bass  |        5 |    3 |   0 |      0 |            0 |
| Light bass  |       -5 | -1.5 |   0 |      0 |            0 |
| Balanced    |     -3.5 |  0.5 |   1 |     -1 |          2.5 |
| Vocal boost |       -1 |    0 |   4 |      2 |            0 |
| Clarity     |       -2 |    0 |   2 |      3 |            5 |

We have not checked whether these are the same for the Pixel Buds Pro 2.

### Differences of the Pixel Buds Pro

The first generation (firmware 5.11) uses the same protocol and settings as the Pixel Buds Pro 2, with some differences:
- There is no adaptive noise control mode.
  Setting it fails with the status `Unknown` (2), as for unsupported settings.
  In the modes for touch and hold (`ancr_gesture_loop`), it is accepted but left out.
- Settings for head gestures, tap to mute, case sounds, bedtime mode, and live translation are not supported, nor are any transient states and the head gesture service.
- Whether updates are installed automatically (`auto_ota_enable`) is a setting, in contrast to the Pixel Buds Pro 2.
- Setting the equalizer (`current_user_eq`) to an empty message is accepted, but ignored.
  Protocol buffers normally leave out zeros, so a flat equalizer has to be sent with explicit ones.
- The volume (`SubscribeToLiveDb`) is only reported while audio is played, about once a second, and once when it stops.
  The Dosimeter and eartip fit test services work the same otherwise.


## Spatial Audio and Head Tracking

Spatial audio is not a setting on the buds and not part of the Maestro protocol.
On Android, the audio is processed on the phone (see [here][android-spatial]): The buds only send motion data, which the phone uses to adapt the rendered audio to the current head orientation before sending it to the buds as normal stereo stream.
The Pixel Buds app merely toggles the respective system settings.

The motion data is provided via a separate Bluetooth HID device, implementing the [Android head tracker HID protocol][android-head-tracker] (version 1.0).
It uses the HID sensor usage page (0x20) with a custom sensor (usage 0xe1).
On Linux, this is picked up by the `hid-sensor-hub` driver and can be accessed via `hidraw`.
The HID device is not always present, even if the buds are connected.
If it is missing, it can be connected via the BlueZ `ConnectProfile` D-Bus method with the HID UUID (`00001124-0000-1000-8000-00805f9b34fb`).

On the Pixel Buds Pro 2, the HID report descriptor contains:
- Input report 1:
  - Usage 0x0544: Head orientation as rotation vector (3x 16 bit, -pi to pi rad).
  - Usage 0x0545: Angular velocity (3x 16 bit, -32 to 32 rad/s).
  - Usage 0x0546: Counter (8 bit), presumably incremented when the reference orientation is reset.
- Feature report 1 (8 bit): Reporting state (0x0316, bit 0), power state (0x0319, bit 1), and report interval (0x030e, bits 2 to 7, 0 to 63 maps to 10 to 100 ms).
  Reporting needs to be enabled via this, e.g. by writing `0x1f` for an interval of 20 ms.
- Feature report 2: Sensor description (0x0308) and unique ID (0x0302).

So far, we have not been able to get any motion data on Linux (Pixel Buds Pro 2, firmware 6.144):
The buds accept `0x1f` for feature report 1 and return it when reading the report back, but never send any input report.
According to the specification, they should do so in this state.
Bluetooth traces confirm that nothing is sent, so this is not an issue with the Linux drivers.
The following did not help:
- Different report intervals.
- Enabling power and reporting separately, in the same order as Android.
- Playing audio, with both buds worn.
- Disabling Bluetooth on the phone that is usually connected as well.

The next step would be to compare this with a trace of the Bluetooth traffic between the buds and an Android phone.

Using this for spatial audio on Linux would also require something to process the audio, taking the head orientation into account.

[android-spatial]: https://source.android.com/docs/core/audio/spatial
[android-head-tracker]: https://source.android.com/docs/core/interaction/sensors/head-tracker-hid-protocol


## Google Assistant Protocol

Touch and hold for the assistant is neither part of the Maestro protocol nor sent as standard voice recognition command via HFP.
Instead, the buds use Google's assistant protocol for headphones ("GSound", also called "Bisto"), which is also used by headphones of other manufacturers.
The basic protocol for the Pixel Buds Pro 2 has been figured out by the Prism project, see [here][gsound-prism].
The following has been verified on Linux with the Pixel Buds Pro 2 (firmware 6.144).

There are two RFCOMM services:

| UUID                                   | SDP name       | Description                    |
|----------------------------------------|----------------|--------------------------------|
| `f8d1fbe4-7966-4334-8024-ff96c9330e15` | `GSND CONTROL` | Session, gestures, and status  |
| `81c2e72a-0591-443e-a1ff-05f988593351` | `GSND AUDIO`   | Audio from the microphones     |

The buds refused connections to both services until Bluetooth was disabled on the phone that is usually connected as well.
Presumably, only one host can use them at a time and the Google app on the phone keeps them open.

Messages on both channels consist of a group byte, a command byte, the length of the payload (16 bit, big-endian), and the payload as protocol buffers message.
Below, messages are given as group and command in hexadecimal.

### Touch and Hold

This needs to be set to the assistant (`hpctl set touch-left-long-press assistant`, or `right` for the other bud), and the host needs to open a session first (see [here][gsound-prism] for the messages).
- When touching the bud, it sends `0109` with gesture 3 on the control channel and immediately starts streaming audio.
- After about 0.6 s, it sends `0109` with gesture 1, directly followed by gesture 33.
  The host accepts this via `0811`, after which the buds play a chime.
- The audio is streamed until the host ends it by sending `0806` with payload `08001001`.

### Audio

On the audio channel, the buds send `0102` at the start of the stream, `0104` for audio data, and `0103` at the end.
The audio data is contained in field 1 of `0104`, and consists of one or more SBC frames (usually four) without the 4-byte frame headers:

| Parameter         | Value                                    | Field in `0102` |
|-------------------|------------------------------------------|-----------------|
| Channels          | 2 (stereo, not joint stereo)             | 2               |
| Sampling rate     | 16 kHz                                   | 4               |
| Subbands          | 8                                        | 5               |
| Blocks            | 16                                       | 6               |
| Bitpool           | 48                                       | 7               |
| Allocation method | Loudness                                 | ?               |
| Frame size        | 104 bytes (without header), 8 ms         |                 |

The field numbers are based on matching values, so some of them could be mixed up.
The sampling rate and bitpool are also part of the `0107` message sent by the host when opening the session (fields 1 and 2).

To decode this with a standard SBC decoder, prepend `9c 39 30 <crc>` to each frame, where the CRC is the usual SBC header CRC (computed over the bytes `39 30` and the first 8 bytes of the frame, i.e. the scale factors).

The audio is quiet and needs to be amplified by about 35 to 45 dB.
The two channels are not a stereo recording:
The first one sounds like a normal microphone.
The second one is considerably worse and has barely any content at higher frequencies.
It might come from an inward-facing microphone or a bone conduction sensor.

### Battery

On the control channel, the buds send `0e01` with the battery levels, both by themselves and in response to `0e04`.
The entries contain the level (field 1) and the component (field 3; 1 for left, 2 for right, and 3 presumably for the case).
In contrast to Maestro, the third entry is present even if both buds are out of the case.
However, it is not reliable then: We have seen 78% there, while the actual level was 100% (charging) when checking via Maestro a few minutes later with a bud in the case.
If this is indeed the level of the case, it is likely the last value known to the buds.

[gsound-prism]: https://github.com/BierDav/prism/blob/main/docs/pixel-buds.md



## beyerdynamic AMIRON 300

The AMIRON 300 is based on an Airoha chip (its Device ID vendor is `0x0094`, Airoha, and via the Fast Pair message stream it reports the SDK version `IoT_SDK_for_BT_Audio_V3.10.0.AB156x`, i.e. the AB156x series), but settings are changed via a protocol that uses the framing of Qualcomm's GAIA protocol.
According to [PairFree][pairfree-beyerdynamic], which derived its information from the beyerdynamic Android app (`com.beyerdynamic.app`), the same commands are also used on other current beyerdynamic models, including the AVENTHO 300.
The latter is Qualcomm-based and uses actual GAIA v3 (see [below](#beyerdynamic-aventho-300)).
The information below has been verified on the AMIRON 300 (firmware 3.2.1), partially by capturing the traffic of the beyerdynamic app (version 3.1) via the Android HCI snoop log.

The buds advertise the following services (apart from the standard audio profiles and Device ID):
- `54943f52-bdfd-48a0-855a-3b5471a6b4ab`: Settings protocol (GAIA framing, see below).
  The buds only accept a single connection to it: While the app is connected, connecting from another host fails with "connection refused".
- `df21fe2c-2515-4fdb-8886-f12c4d67927c`: Google Fast Pair message stream, works with the `gfps` crate.
- `7b46e8de-5a7e-4512-be0d-863aeaa3312b`: Airoha's RACE protocol (see [ERNW's white paper][ernw-race]).
  RACE allows reading and writing flash and RAM, so do not send anything there unless you know what you are doing.
- `0000ff01-0000-1000-8000-00805f9b34ff` and `fa349b5f-8050-0030-0010-00001bbb231d`: Unknown.

[pairfree-beyerdynamic]: https://github.com/Omega-Destroyer/PairFree/tree/main/docs/beyerdynamic
[ernw-race]: https://static.ernw.de/whitepaper/ERNW_White_Paper_74_1.0.pdf

### Framing

Frames have the format `ff <version> <flags> <length> <vendor:u16> <command:u16> <payload> [<checksum>]`, with all multi-byte values in big endian.
The length counts only the payload.
Flag `0x01` adds a checksum byte (XOR of all preceding frame bytes), flag `0x02` makes the length 16 bits wide (version 4 and above).
The AMIRON 300 uses version 4, the AVENTHO 300 version 3.

The command word consists of a 7-bit feature ID, a 2-bit packet type (0: command, 1: notification, 2: response, 3: error), and a 7-bit command ID, from most to least significant bit.
beyerdynamic uses vendor ID `0x2e50` and feature `0x11`, so a command `cmd` has the word `0x2200 | cmd` and its response `0x2300 | cmd`.
Write commands have the ID of the corresponding read command plus one and respond by echoing the written value.

The buds do not respond to unsupported commands at all, so a timeout is needed.

The same channel also carries Airoha RACE frames, which the app uses for the custom EQ (see below), and which the buds may also send by themselves (e.g. indication `0x0d00` after the codec has been changed).
RACE frames have the format `05 <type> <length:u16> <command:u16> <payload>` in little endian, where the length includes the command ID and the type is `0x5a` (command), `0x5b` (response), `0x5c` (command without response), or `0x5d` (indication).
As RACE payloads can contain `0xff`, a decoder for this channel needs to handle both frame types.

### Commands

Commands used by the app and verified with the buds (read / write):

| Read | Write | Description | Payload |
|---|---|---|---|
| `00` | | Device type | Model ID, `02` for the AMIRON 300 (not used by the app) |
| `02` | | Serial numbers | Two strings (left, right), each prefixed by its length and terminated by NUL |
| `06` | | Battery | Left, right, and case level in percent, `ff` if not available (e.g. while restarting) |
| `14` | | Firmware versions | Left bud, right bud, and case, e.g. `03 02 01 03 02 01 02 05 00` for 3.2.1 and case 2.5.0 (as shown by the app). The case is reported as 0.0.0 while not known, e.g. before the buds have been in it. |
| `15` | | Color and connected buds | Color (0: black; the app shows a different product image for 1, presumably white, as both models are available in black and white) and connected buds (1: left, 2: right, 3: both) |
| `30` | `31` | ANC level, if not adaptive | 0 to 5 |
| `32` | `33` | Transparency level | 0 to 5 (no adaptive variant) |
| `34` | `35` | Wind noise reduction | 0 or 1 |
| `36` | | Adaptive ANC level | Read-only, also sent as notification (seen: 1, 2) |
| `37` | `38` | Adaptive ANC | 1: on, 0: off |
| `41` | | Remaining battery time | Hours and minutes for left and right bud, e.g. `09 1e 09 00` for 9:30 h and 9:00 h, `ff ff` if not available |
| | `48` | Media control | 0: play/pause, 1: previous, 2: next track |
| `44` | `45` | EQ preset | 0: off, 5: custom ("My EQ"), 6, 8, 9, 10: presets (according to PairFree bass, loudness, neutral, speech), 7: smooth treble as on the AVENTHO 300 (accepted, and returned when reading it) |
| `49` | | Play status | 0: playing, 1: paused, also sent as notification when it changes (see below) |
| `4a` | `4b` | Device name | UTF-8 string without terminator, 1 to 31 bytes (the app allows up to 30). The buds restart right after a write and close the connection, usually without responding. With one bud in the closed case, writing the name that they already have did not restart them; whether they apply a different one is not known. |
| `4c` | `4d` | Auto-off timer | Minutes: 15, 30, 60, 120, or 0 for never (as offered by the app) |
| `4e` | `4f` | Voice assistant | 0: default assistant of the phone, 1: none (according to the app) |
| `59` | `5a` | Touch controls | Pairs of slot `(side << 5) \| gesture` and action, always written as a whole (see below) |
| `5b` | `5c` | Voice prompt language | 1: Chinese, 2: English, 3: German (the app offers English and German), applied right away |
| `5e` | `5f` | Voice prompts | 0: on, 1: off |
| `60` | `61` | ANC mode | 0: off, 1: transparency, 2: ANC (see below) |
| `62` | `63` | Low latency mode | 1: on, 0: off |
| `64` | `65` | Wearing detection | List of entries `(function << 2) \| state`, state 0: on, 1: off, functions (according to the app) 0: pause and resume playback, 1: accept and end calls, 2: turn off touch controls. Written one entry at a time. |
| `66` | `67` | Voice prompt types | Read with payload `00`, response `<index> <(type << 2) \| off>...`, write `00 <(type << 2) \| off>` for a single type (see below). The meaning of the index is unknown, it changed from 0 to 2 after a write. |
| `70` | `71` | Sidetone | 0: on, 1: off (according to the app) |
| `7e` | `7f` | LDAC | 1: on, 0: off. The buds disconnect about one second after a write and reconnect a few seconds later. |

The app does not use commands `01` (notification subscription according to PairFree), `03` (feature version), `46` / `47` (custom EQ), and `72` / `73` (sidetone level), and the buds do not respond to `03`, `46`, and `72`.

Touch control slots consist of the side (0: left, 1: right) and the gesture (0: single tap, 1: double tap, 2: triple tap, 3: long press, 4: single tap followed by long press, 5: double tap followed by long press, 6: four taps), the AMIRON 300 has gestures 0 to 4 on both sides.
Actions are 0: none, 1: play/pause, 2: next track, 3: previous track, 4: voice assistant, 5: volume up, 6: volume down, 7: switch ANC mode, 8: switch transparency, 9: switch audio source.
While a bud cannot be reached, e.g. in the closed case, the other one reports all of its actions as none (seen with either bud).
As the actions are always written as a whole, changing any of them then could overwrite the ones of that bud.
The app offers none and play/pause for single taps, none, volume up, and volume down for long presses, and none, play/pause, next and previous track, voice assistant, and switch ANC mode for the others.

Voice prompt types are 0: power off, 1: power on, 2: battery low, 3: ANC on, 4: transparency, 5: ANC off, 6: pairing, 7: connected, 8: maximum volume, 9: minimum volume, 10: ringtone, 11: single tap, 12: double tap, 13: triple tap (according to the app, which offers all but the ringtone).
Disabling a single type, e.g. ANC on, only silences that prompt.

The buds only know the play status if the source reports it via AVRCP.
On Linux, BlueZ only does so if a bridge between the media players (MPRIS) and BlueZ is running, e.g. BlueZ's `mpris-proxy`.
Without it, the play status keeps its last value, and the buds respond to media control (`48`) only after about five seconds, although the command takes effect right away.
With it, they respond right away and send the new play status as notification about 1.5 seconds after it changed.

The battery levels differ from the ones reported via GFPS, e.g., 95% and 90% for the buds here versus 90% and 88% via GFPS at the same time.
The app shows the values from command `06`.

### Notifications

Notifications are sent without any subscription and have the same payload as the corresponding read command:
Battery (`06`) and remaining time (`41`) every 60 seconds, the adaptive ANC level (`36`) when it changes, and the ANC mode (`60`) when it is changed via touch controls, cycling through off, ANC, and transparency.
Changes made via write commands do not cause a notification.

With adaptive ANC enabled, the adaptive ANC level drops to 0 when leaving ANC mode, and is sent about three seconds after entering it (e.g. 2).

Sending `01 11` (subscription according to PairFree) does not receive a response, but seems to trigger battery and remaining time notifications right away.

### Changing the ANC Mode

Switching the ANC mode takes about 2.3 seconds after the write (`61`) has been acknowledged, during which reading the mode (`60`) still returns the previous one.
Reading the mode within the first 0.7 to 1 second after the write cancels the switch, even though the write has been acknowledged: The buds stay in the previous mode.
Later reads do not interfere (verified at 1.0, 1.2, 1.5, 2.0, and 2.2 seconds).
Other commands, e.g. reading the battery level, do not interfere with the switch.
After writing the mode, assume that it has been applied and do not read it back immediately.
The app also never reads the mode after writing it.

The response to the write is the mode the buds are in afterwards, i.e. the written one if they switch, and the previous one otherwise.
They do not switch while a bud is not worn (out of the ear, but not in the case), even though the write is acknowledged, while switching via touch controls still works then.
With one bud in the closed case, neither works: Writes are answered with the previous mode, and the other bud only plays the sound for the tap, without changing the mode (seen while off and in transparency mode).
Putting a bud into the case does not change the mode.
The app shows the mode of the response, so that it stays in the previous one.
Taking a bud out does not change the mode, and command `15` still reports both buds as connected.
Taking a bud out or putting it back in does not cause a notification either, apart from what seems to be an early battery and remaining time notification with unchanged values, after which the 60-second interval restarts.
There is no known way to tell whether the buds are worn.

A bud in the case with the lid open cannot be told apart from a worn one either: Its battery level is reported as usual, without charging state, and command `15` still reports both buds as connected.
Once the lid is closed, the other bud cannot reach it anymore, and reports its battery level and remaining time as unknown (`ff`), right away as notifications, together with a RACE indication `0d00 00 00` (no relay destination).
Opening the lid again reports its battery level and remaining time, and the indication `0d00 05 06` (partner reachable).
Other settings, e.g. the transparency level and wind noise reduction, are still applied then.
If the transparency level is changed while a bud is in the closed case, both buds sound the same once it is back (judged by ear), unlike for the EQ preset, see below.

The app refuses to connect while only one bud is out of the case, with the message "Only one earbud connected".
If one disconnects while the app is connected, it leaves the settings page with the message "Warning - One earbud has disconnected and the app will exit this page".
This is up to the app: Existing connections keep working then, see above, and the buds also accept new ones (verified by reading the battery levels with only the right bud reachable).
The battery level of the other bud is unknown in that case, but its remaining time may still be reported (seen: the same as the one of the reachable bud).

### ANC and Transparency Levels

Higher levels are stronger: At ANC level 5, the buds cancel more noise than at 0, with more audible hiss, and at transparency level 5 more ambient sound passes through than at 0.
The buds only accept a level while the corresponding mode is active, i.e. the ANC level in ANC mode (with adaptive ANC enabled or disabled), and the transparency level in transparency mode.
Otherwise, they acknowledge the write, and respond with the written level, but keep the previous one.
Right after disabling adaptive ANC, a written ANC level can take a moment before reading it returns it.
Like the mode, a new level takes a moment to apply, about 0.3 seconds: Reading it before that returns the previous level, but unlike for the mode, this does not cancel the change.

### Custom EQ

The custom EQ is not set via the commands above, but via RACE.
When connecting, the app reads the NVKeys (persistent configuration entries) `0xe401`, `0xe402`, `0xef00`, and `0xef10` via RACE command `0x0a00`, and the status via `0x0901`.
While a band is being changed, the app sends the EQ parameters via `0x0e2b` (same format as NVKey `0xef00`) and filter coefficients computed by the app via `0x0e03`, which are applied immediately.
To save the EQ, the app then writes the NVKeys `0xef00`, `0xef10`, `0xef20`, `0xe42c`, and `0xe402` to both buds and selects the PEQ group holding the custom curve (see below).

NVKeys are read with `0a00 <id:u16> <max-length:u16>` (the app uses 1000), the response is `<length:u16> <data>`.
All multi-byte values below are little endian.

| NVKey | Content |
|---|---|
| `0xef00` | UI data (185 bytes): auto-rescale flag (set by the app if any gain is 0 dB or above), four zero bytes, then ten bands of 18 bytes: enabled, type (2: peaking, 3: low shelf, 4: high shelf), frequency, gain, bandwidth, and Q as s32 in hundredths (Hz, dB) |
| `0xef10` | Extended UI data (18 bytes): category and index (both 101), sample rate mask (bit 1: 44.1 kHz, 2: 48 kHz, 5: 88.2 kHz, 6: 96 kHz), band count (u16), master gain (s32, in hundredths of a dB, 0) |
| `0xef20` | Rescale value, twice (s32 in hundredths of a dB, see below) |
| `0xe42c` | Coefficients: number of sample rates (u16), `00 00`, then for each rate: rate ID (as in the mask), word count, and words (see below) |

The buds use five bands: a low shelf at 150 Hz, peaking filters at 250 Hz, 1 kHz, and 4 kHz, and a high shelf at 8 kHz, all with Q 0.7.
The app labels them 150 Hz, 250 Hz, 1–4 kHz, 4–8 kHz, and 8 kHz, and offers gains from -6 to 6 dB in steps of 0.5 dB.

Each coefficient set consists of the number of sections, then five 24-bit values per section and a master gain.
Each value is stored as 32-bit value (the 24-bit value shifted left by 8) as two 16-bit words, upper half first.
The coefficients are computed by Airoha's `libnative-peq.so` in the app; the following reproduces the stored coefficients exactly, except for single least-significant bits (verified for curves with and without gains of 0 dB or above):

- Sections follow the Audio EQ Cookbook for each band, normalized to `a0 = 1`, sorted by descending gain (equal gains in band order).
- `G` is the maximum magnitude of the response over integer frequencies from 0 to `fs / 2 - 1`, and `P[j]` that of the first `j + 1` sections.
- Each section is scaled by `F = M` with `M = max(|b0|, |b1| / 2, |b2|)`, the first by `F = 1.19 · max(1, G / 4) · M`. If `P[j]` times the product of the inverse previous scales divided by `F` exceeds 4, `M` is replaced by `max(1, M)`.
- Stored are `b0 / F`, `b1 / (2F)`, `b2 / F`, `a1 / 2`, and `a2`, each rounded to 23 fractional bits and saturated to 24 bits.
- The master gain is the product of all `F` times `min(1, 1 / G)`, with 18 fractional bits.

This matches the description of the library in PairFree's notes.
Due to the master gain, the overall level drops by the maximum boost of the curve.

The realtime commands are applied right away and do not change the stored curve, and are lost when the EQ preset is changed.
`0e2b` takes the UI data followed by the rescale value twice and is not answered.
The rescale value is the maximum of the final response at 44.1 kHz in dB, in hundredths (truncated), and at most 0.
The app evaluates the response at fewer frequencies than above, so its value can be slightly lower (-3.40 instead of -3.41 dB for a curve with only negative gains).
The auto-rescale flag does not change the coefficients.
`0e03` takes the audio path (0: A2DP) followed by the coefficients in the format of NVKey `0xe42c`, and is answered with a status byte (0: success).
Realtime changes sent to the bud connected to the host are applied to both buds.

#### PEQ groups

The DSP plays one PEQ group at a time, each with its own coefficients, stored in a separate NVKey.
NVKey `0xe402` lists the groups: their count (u16), then for each group the number of entries (u16) and entries of audio path (u16) and coefficient NVKey (u16).
On the AMIRON 300, groups 1 to 6 (coefficients `0xe410` to `0xe415`) hold the presets, see below, and group 7 uses `0xe42c`, the custom curve.
Groups 1 and 2 have a second entry with more sections, for an audio path other than A2DP.
`0900 00 00 <group>` selects a group (response `00 00 <status>`), and `0901 00 00` reads it (response `00 00 00 <group>`).

The EQ preset (command `45`) also selects a group: off and custom select group 1, and the other presets the group given below.
The custom preset therefore plays a flat curve after switching presets, until group 7 is selected again.
The app does this by saving the curve again whenever a custom preset is chosen (verified by switching to off and back to a custom preset in the app, which stored the same coefficients and selected group 7).
The order of the sample rates in `0xe42c` differs between saves by the app.

The filters of the presets are the ones of the custom EQ with the following gains in dB, without the bands that have none.
Our calculation gives exactly the same coefficients at 44.1, 48, and 96 kHz.
Unlike for the custom curve, there are no coefficients for 88.2 kHz, but for sample rate ID 9, which is 192 kHz according to the filter frequencies.

| Preset | Group | 150 Hz | 250 Hz | 1 kHz | 4 kHz | 8 kHz |
|---|---|---|---|---|---|---|
| Off | 1 | 0 | 0 | 0 | 0 | 0 |
| Bass | 2 | 4.5 | 2 | 0 | 1.5 | 0 |
| Smooth treble | 3 | 2 | 2.5 | 2 | -2 | -4 |
| Loudness | 4 | 3.5 | 1.5 | -1.5 | 3 | 3 |
| Neutral | 5 | -5 | 1 | 1 | 0 | -2 |
| Speech | 6 | -3.5 | 1 | 3 | 0 | -6 |

Each bud stores the preset on its own: If it is changed while the other bud cannot be reached, e.g. in the closed case, that one keeps the previous preset, also once it is back.
The preset reported is that of the bud connected to the host, so that it may change when the buds switch roles.
Changing it while both can be reached applies to both.

#### Saving

The app writes each NVKey to the partner bud first and then to the bud connected to the host, and stops at the first failure without restoring anything:

1. The realtime commands above.
2. `0xef00`, `0xef10`, and `0xef20`. Before writing `0xef10` to the partner bud, the app reclaims the length of `0xef00` instead.
3. `0xe42c`, after reading `0xe401` and `0xe402`.
4. `0xe402`, unchanged as it already contains `0xe42c`, followed by reclaiming the length of `0xe401` without writing it.
5. `09fd 00 2c e4` on both buds (response: status), reading `0xe401` and `0xe402` again, `0900` with the group of `0xe42c` in `0xe402`, and `0901`.

Except for `0xef20`, each write is preceded by `0a03 <length:u16>`, which reclaims flash space and is answered with a status byte that is non-zero on success.
NVKeys are written with `0a01 <id:u16> <data>`, answered with a status byte (0: success).
While LDAC is off, the app stores only coefficients for 44.1 and 48 kHz (sample rate mask `0x06`), and all four rates otherwise (`0x66`).

Commands for the partner bud are relayed: `0d00` lists the possible destinations as pairs of type and ID (`05 06` on the AMIRON 300, type 5 being the partner).
`0d01 <type> <id> <frame>` relays a complete RACE frame.
The bud connected to the host answers with a response and forwards the partner's response frame as indication `0d01 <type> <id> <frame>`.

## beyerdynamic AVENTHO 300

The AVENTHO 300 is based on a Qualcomm chip and uses the same commands as the AMIRON 300 (see above), sent via GAIA version 3.
The information below has been verified on the AVENTHO 300 (firmware 1.0.24, feature version 3), apart from what is marked as taken from the beyerdynamic app (version 3.1, decompiled).

The settings protocol is available via the RFCOMM service `54943f52-bd0d-48a0-855a-3b5471a6b4ab`.
The headphones do not advertise Qualcomm's standard GAIA UUID.
Unlike the AMIRON 300, they accept several connections to it at the same time: While the app is connected, another host can connect as well, and reads settings as changed in the app (verified with the sidetone).

### Differences to the AMIRON 300

- Unsupported commands are rejected with an error response with status 1, instead of being ignored.
- The serial number (`02`) is a single plain string without length prefix and terminator.
- Battery (`06`) is a single level, remaining time (`41`) a single pair of hours and minutes.
- The auto-off timer (`4c`) is read as 16-bit value, e.g. `00 1e` for 30 minutes. The app writes one byte for values up to 255 minutes, and offers 15, 30, 60, 120, and 360 minutes, or 0 for never.
- Command `19` returns the Bluetooth address of the headphones, command `03` the feature version (`03`).
- Firmware versions (`14`) are `01 00 18 00 00 00 00 00 00`: 1.0.24 for the headphones (as shown by the app), followed by two unused entries (0.0.0).
- The color index (`15`) is `00` on black headphones, like on the AMIRON 300.
- Changing the voice prompt language (`5c`) restarts the headphones: The response to the write arrives, but afterwards, the connection stops working and new connections fail for about 25 seconds.
  Reading the language right after the write returns it with the top bit set (e.g. `83` for German).
- Renaming (`4b`) does not cause a restart.
- Touch controls (`59`) are not available.
- Media control (`48`) works, and the headphones respond right away even if the source does not report the play status.
- The play status (`49`) is sent as notification when it changes (twice), given that the source reports it (see above), but reading it kept returning `00` (playing) after playback had been paused.
- Wind noise reduction (`34`), adaptive ANC (`36`, `37`), custom EQ gains (`46`), and LDAC (`7e`) are rejected.
  Low latency mode (`62`) is accepted, but not used by the app.

### Settings

Settings only used on the AVENTHO 300, with formats from the app and values verified with the headphones:

| Read | Write | Description | Payload |
|---|---|---|---|
| `68` | `69` | LED brightness | 0: dark, 1: moderate, 2: bright |
| `72` | `73` | Sidetone level | 1 to 5 |
| `7c` | `7d` | Dolby | List of entries `(type << 2) \| state`, types 0: Atmos (stereo virtualizer), 1: head tracking, state 0: off, 1: on, 2: on with Dolby decoding on the phone (written by the app instead of 1 on phones with Dolby decoders). The app always writes both entries, but single entries work as well, and the response contains the full list. Only available from feature version (`03`) 2 on. |

The app offers ANC and transparency levels from 1 to 5 (0 to 5 on the AMIRON 300), and the EQ presets off (0), bass (6), smooth treble (7), loudness (8), neutral (9), speech (10), and custom (5).
Voice prompt types (`66` / `67`) use types 1 to 5 here: power, battery, connection, ANC mode, and codec.

### Notifications

The headphones only send notifications after registration via `01` with payload `11`.
They respond to that with an empty response for command `07` instead of `01`, and then send the current battery level, play status, ANC mode, voice prompt state, and remaining time as notifications.

### Changing the ANC Mode

Switching the ANC mode takes 0.5 to 1 second, and reading it early neither cancels the switch nor causes other problems.

While the headphones are being worn, they usually do not respond to the write (`61`) at all, but still apply the mode.
Once registered, they report the new mode as notification (`60`), twice, also when writing the current mode.
When the headphones are not being worn, they respond right away.
This does not depend on playback, voice prompts, other connections (e.g. a phone), or which host connected first.

The app handles this via the notification: It waits two seconds for a response, only logs a missing one, and updates the displayed mode from responses and notifications alike.

### Custom EQ

The custom EQ uses Qualcomm's Music Processing feature (vendor `0x001d`, feature 5) instead of commands `46` / `47`.
It is available directly, without any of Qualcomm's setup commands (e.g. getting the API version).

| Command | Description | Payload |
|---|---|---|
| `00` | EQ state | `01` (enabled) |
| `01` | Available presets | Count and IDs: `09 00 01 02 03 04 06 08 09 3f` |
| `02` | Selected preset | Same ID as the beyerdynamic EQ preset (`44`), e.g. `05` for the custom EQ |
| `04` | Number of bands | `05` |
| `05` | Read bands | Request `<first> <last>`, response `<first> <last>` followed by seven bytes per band: frequency in Hz (u16), Q (u16, in 1/4096), filter type, and gain (s16, in 1/60 dB) |
| `06` | Set gains | `<first> <last> <gain:s16>...`, empty response. The app writes one band at a time |

The bands are a low shelf (type `0a`) at 150 Hz, peaking filters (type `0d`) at 250 Hz, 1 kHz, and 4 kHz, and a high shelf (type `0b`) at 8 kHz, all with Q 0.707 (filter type names inferred).
The app labels them 80 Hz, 250 Hz, 1 kHz, 4 kHz, and 12 kHz, and offers gains from -6 to 6 dB in steps of 0.5 dB.
Gains only take effect while the custom EQ is selected (`45` with value 5).
Command `05` returns the bands of the custom EQ also while another preset is selected, so the gains of the presets cannot be read this way.

The beyerdynamic and Qualcomm preset selections are linked: Writing the beyerdynamic preset (`45`) causes an additional Music Processing response for command 3 (set selected preset), and reading either preset (`44` or Music Processing `02`) causes an additional response for the other one.
A client must not mistake these for responses to its own pending commands.

The headphones store a single custom curve.
Presets saved in the app (named "My EQ 1" and so on) are only stored in the app, per device.
When the app connects while the custom EQ is selected, it reads the curve and shows the preset it last applied if the gains match (within 0.01 dB), otherwise a saved preset with the same gains, otherwise it creates a new preset for the curve (according to the app's code).
While connected, it does not notice changes made by other clients.

### App Behavior

The app sends commands of the beyerdynamic feature at least 100 ms apart, waits two seconds for each response, and does not retry writes.
On the AMIRON 300, it additionally rejects ANC mode changes within 0.5 seconds of the previous one.
