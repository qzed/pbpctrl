# `hpctl`

Control headphones and earbuds from the command line on Linux and macOS.
Formerly named `pbpctrl`, as it started out with the Pixel Buds Pro only.

Supported devices:
- Google Pixel Buds Pro and Pixel Buds Pro 2. Might or might not work on other Pixel Buds.
- beyerdynamic AMIRON 300 and AVENTHO 300.

Allows reading of battery levels, device details, and the state of the device, as well as reading and changing settings (noise control, equalizer, touch controls, ...), running actions such as the eartip fit test of the Pixel Buds, and monitoring changes.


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
cargo install hpctl --git https://github.com/qzed/hpctl/
```
Building with sound support (used for the eartip fit test of the Pixel Buds) requires ALSA on Linux.
Use the `--no-default-features` option to build without it.
Use the `--tag` option if you want to install a specific tag instead of the latest `main` branch.


## Instructions

Pair and connect your device before use.
Run `hpctl help` for more information.

On macOS, the terminal app you run `hpctl` from needs permission to use Bluetooth.
macOS asks for this when you first run it.
You can change this later in System Settings under Privacy & Security → Bluetooth.

Some devices, such as the AMIRON 300, only accept a single connection for accessing settings.
If `hpctl` cannot connect, close other apps for the device, e.g. the one of the vendor on your phone.

By default, `hpctl` uses the first connected supported device.
Use `hpctl devices` to list the paired supported devices, and `--device <address>` to choose one.

Settings, values, actions, and monitors are named by IDs, which differ between devices:
```sh
$ hpctl settings              # settings with their values and the values offered
$ hpctl status                # battery levels and values reported by the device
$ hpctl actions               # actions and monitors
$ hpctl describe anc-mode     # what a setting is and the values it takes
```

Read and change settings:
```sh
$ hpctl get anc-mode
anc
$ hpctl set anc-mode transparency
$ hpctl cycle anc-mode        # switch to the next mode, e.g. for key bindings
$ hpctl eq                    # gains of the custom EQ
$ hpctl eq -- -2 0 0 1 3      # set the gains, one for each band
$ hpctl set eq-preset flat    # select a preset
$ hpctl eq --presets          # gains of the presets, as far as known
```
The noise control modes have the same names on all devices: `off`, `anc`, `transparency`, and, if supported, `adaptive`.
Other values are named like the vendor names them.
Settings only take the values offered by the vendor.
Use `set --force` to send other values, or while a setting is not available, at your own risk.
Some settings still cannot be changed then, e.g. the name of the AMIRON 300 needs both earbuds.

What belongs together is a single setting, e.g. on beyerdynamic devices:
```sh
$ hpctl set anc-level auto              # adaptive noise cancelling, or 0 to 5 (AMIRON 300)
$ hpctl set dolby-atmos head-tracking   # or off, fixed (AVENTHO 300)
$ hpctl set sidetone 3                  # or off, 1 to 5 (AVENTHO 300)
```

Run actions, e.g. to skip to the next track, or the eartip fit test of the Pixel Buds:
```sh
$ hpctl run next-track
$ hpctl test eartip-fit
```


## Scripting

Use the `--json` option to get machine-readable output for any command:
```sh
$ hpctl --json get anc-mode
{"anc-mode":"anc"}
$ hpctl --json battery
{"case":{"charging":null,"percent":null,"remaining":null},"left":{"charging":"not-charging","percent":64,"remaining":null},"right":{"charging":"not-charging","percent":55,"remaining":null}}
```
Values that are unknown or not available are `null`.
If a command fails, an object with an `error` field is printed instead and the exit code is non-zero.
For errors of the device, a `kind` field tells what went wrong, e.g. `unsupported` or `connection-lost`.
Commands without any output, such as `set`, do not print anything if successful.

`hpctl monitor settings` and `hpctl monitor status` print the current values, like `hpctl settings` and `hpctl status`, followed by one line for each change, e.g. of the noise control mode, the battery levels, or whether the buds are in the case.
`hpctl monitor changes` does both at once.
Like `settings` and `status`, they take a group, e.g. `hpctl monitor settings noise-control`.
With `--json`, each line contains the full state, with values being `null` until they are known:
```sh
$ hpctl --json monitor changes
{"battery":{"case":{...},"left":{...},"right":{...}},"values":{"anc-mode":"anc","left-in-case":false,"low-latency":false,"right-in-case":false,...}}
```
The connection is kept open and reestablished if it is lost.


## Tap to Mute

On Pixel phones, tapping a bud of the Pixel Buds Pro 2 during a call mutes the microphone.
The buds only report the tap, muting has to be done by the connected device.
Use `hpctl monitor mic-mute` during a call to get these reports, for example to mute the default microphone via PulseAudio or PipeWire:
```sh
hpctl monitor mic-mute | while read -r state; do
    case "$state" in
        muted=yes) pactl set-source-mute @DEFAULT_SOURCE@ 1 ;;
        muted=no) pactl set-source-mute @DEFAULT_SOURCE@ 0 ;;
    esac
done
```
Note that call apps may still show you as unmuted, and that the microphone stays muted if you stop this while muted.
This requires the `tap-to-mute` setting to be enabled (`hpctl set tap-to-mute on`).


## Notes on Battery Information

The Pixel Buds Pro support basic battery information via the AVRCP standard.
On Linux, support for this is still experimental in BlueZ and needs to be enabled manually by editing `/etc/bluetooth/main.conf` and setting
```
[General]
Experimental = true
```
or by starting BlueZ with the `--experimental` flag.
After this, battery status should be provided via UPower.

Note that this, however, will only provide a single battery meter for both buds combined, and none for the case.
For more detailed information, use `hpctl battery`.
Use `hpctl monitor status` to continuously print changes, including whether the buds are in the case.
This also allows reading of the case battery as long as one bud is placed in the case (note that the case does not have a Bluetooth receiver itself).


## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or https://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or https://opensource.org/licenses/MIT)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
