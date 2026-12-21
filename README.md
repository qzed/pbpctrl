# `pbpctrl`

Control Google Pixel Buds Pro from the command line on Linux and macOS. Might or might not work on other Pixel Buds devices.

Allows reading of battery, hardware, software, and runtime information as well as reading and changing settings (ANC state, equalizer, ...). 


## Installation

### Arch Linux

A [`pbpctrl`](https://aur.archlinux.org/packages/pbpctrl) package is provided via the AUR.
Alternatively, the [`pbpctrl-git`](https://aur.archlinux.org/packages/pbpctrl-git) package can be used to directly build from the latest state on the `main` branch.

### Debian/Ubuntu

A [`pbpctrl`](https://mpr.makedeb.org/packages/pbpctrl) package is provided via the MPR.

### Installation via `cargo`

You will need to install the following dependencies:

- Ubuntu: `libasound2-dev libdbus-1-dev pkg-config protobuf-compiler`
- Fedora: `alsa-lib-devel dbus-devel gcc pkgconf-pkg-config protobuf-compiler protobuf-devel`
- Arch Linux: Please refer to the dependencies (`depends` and `makedepends` fields) in [this PKGBUILD](https://aur.archlinux.org/cgit/aur.git/tree/PKGBUILD?h=pbpctrl).
- macOS: `protobuf` (e.g. via Homebrew: `brew install protobuf`)

To build install the binary via cargo, run
```sh
cargo install pbpctrl --git https://github.com/qzed/pbpctrl/
```
Building with sound support (used for the eartip seal check) requires ALSA on Linux.
Use the `--no-default-features` option to build without it.
Use the `--tag` option if you want to install a specific tag instead of the latest `main` branch.


## Instructions

Pair and connect your Pixel Buds Pro before use.
Run `pbpctrl help` for more information.

On macOS, the terminal app you run `pbpctrl` from needs permission to use Bluetooth.
macOS asks for this when you first run it.
You can change this later in System Settings under Privacy & Security → Bluetooth.


## Scripting

Use the `--json` option to get machine-readable output for any command:
```sh
$ pbpctrl --json get anc
{"anc":"active"}
$ pbpctrl --json show battery
{"case":null,"left":{"level":64,"state":"not-charging"},"right":{"level":55,"state":"not-charging"}}
```
Values that are unknown or not available are `null`.
If a command fails, an object with an `error` field is printed instead and the exit code is non-zero.
Commands without any output, such as `set`, do not print anything if successful.

The `monitor` commands print one object per line for each event.
For example, use the following to get updates whenever the battery level, placement, or noise-cancelling mode changes:
```sh
$ pbpctrl --json monitor runtime
{"anc":"active","battery":{"case":null,"left":{"level":64,"state":"not-charging"},"right":{"level":55,"state":"not-charging"}},"in_case":{"left":false,"right":false},"low_latency_mode":false}
```
Each line contains the full state, with values being `null` until they have been reported for the first time.


## Tap to Mute

On Pixel phones, tapping a bud during a call mutes the microphone.
The buds only report the tap, muting has to be done by the connected device.
Use `pbpctrl monitor mic-mute` during a call to get these reports, for example to mute the default microphone via PulseAudio or PipeWire:
```sh
pbpctrl monitor mic-mute | while read -r state; do
    case "$state" in
        muted) pactl set-source-mute @DEFAULT_SOURCE@ 1 ;;
        unmuted) pactl set-source-mute @DEFAULT_SOURCE@ 0 ;;
    esac
done
```
Note that call apps may still show you as unmuted, and that the microphone stays muted if you stop this while muted.
This requires the `tap-to-mute` setting to be enabled (`pbpctrl set tap-to-mute true`).


## Notes on Battery Information

The Pixel Buds Pro support basic battery information via the AVCPR standard.
On Linux, support for this is still experimental in BlueZ and needs to be enabled manually by editing `/etc/bluetooth/main.conf` and setting
```
[General]
Experimental = true
```
or by starting BlueZ with the `--experimental` flag.
After this, battery status should be provided via UPower.

Note that this, however, will only provide a single battery meter for both buds combined, and none for the case.
For more detailed information, use `pbpctrl show battery`.
Use `pbpctrl monitor runtime` to continuously print changes, including whether the buds are in the case and the noise-cancelling mode.
This also allows reading of the case battery as long as one bud is placed in the case (note that the case does not have a Bluetooth receiver itself).


## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or https://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or https://opensource.org/licenses/MIT)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
