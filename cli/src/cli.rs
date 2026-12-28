use clap::{Parser, Subcommand};
use rfcomm::Address;


/// Control headphones and earbuds from the command line
///
/// Supports Google Pixel Buds and beyerdynamic AMIRON 300 and AVENTHO 300.
/// Settings, actions, and monitors are named by their IDs, e.g. anc-mode. Use
/// "settings", "status", and "actions" to list those of a device, and
/// "describe" for details and the values they take.
#[derive(Debug, Parser)]
#[command(author, version, about)]
pub struct Args {
    /// Device to use (first connected supported device if unspecified)
    #[arg(short, long, global = true)]
    pub device: Option<Address>,

    /// Print output and errors as JSON
    ///
    /// Prints a single object, an array of objects for "devices", or one object
    /// per line for each change or record when using "monitor". Errors are printed as object with an
    /// "error" field. Commands without output do not print anything if
    /// successful. All other messages are printed to stderr.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List paired supported devices
    Devices,

    /// Show the vendor, model, name, firmware versions, and serial numbers
    Info,

    /// Show battery levels
    Battery,

    /// List settings and their values
    Settings {
        /// Only list the settings of this group, e.g. noise-control
        group: Option<String>,

        /// Include advanced settings, e.g. for debugging
        #[arg(short, long)]
        all: bool,
    },

    /// Show battery levels and the current state of the device
    ///
    /// Lists the values that are reported by the device and cannot be
    /// changed, e.g. whether the buds are in the case.
    Status {
        /// Only list the values of this group, e.g. hearing
        group: Option<String>,

        /// Include advanced values, e.g. for debugging
        #[arg(short, long)]
        all: bool,
    },

    /// Show what a setting, value, action, or monitor is, and the values it
    /// takes
    Describe {
        /// ID of the setting, value, action, or monitor, e.g. anc-mode
        id: String,
    },

    /// Read settings or values
    Get {
        /// IDs of the settings or values, e.g. anc-mode
        #[arg(required = true)]
        ids: Vec<String>,
    },

    /// Change a setting
    ///
    /// Only accepts values offered by the vendor, see "describe". Use --force
    /// to send others, e.g. levels the vendor app does not offer, or if the
    /// setting is not available right now. Some are still refused then, e.g.
    /// changing the name of the AMIRON 300 while one earbud is away.
    Set {
        /// ID of the setting, e.g. anc-mode
        id: String,

        /// New value, e.g. "anc", "on", "3", or "anc,transparency" for
        /// several choices or gains
        #[arg(allow_hyphen_values = true)]
        value: String,

        /// Send the value without checking it, at your own risk
        #[arg(long)]
        force: bool,
    },

    /// Switch a setting to its next value, e.g. for key bindings
    ///
    /// Steps through the offered choices of a setting in order, or turns a
    /// switch on or off. Prints the new value.
    Cycle {
        /// ID of the setting, e.g. anc-mode
        id: String,

        /// Switch to the previous value instead
        #[arg(short, long)]
        reverse: bool,
    },

    /// Show or change the gains of the custom EQ
    ///
    /// Same as reading or changing the setting custom-eq, but with the
    /// frequencies of the bands. Use "set eq-preset" to select a preset.
    Eq {
        /// New gains in dB, one for each band, from low to high frequencies
        #[arg(allow_negative_numbers = true)]
        gains: Vec<f32>,

        /// Apply the gains without storing them, if the device supports it
        #[arg(long, requires = "gains")]
        preview: bool,

        /// Show the gains of the presets instead, as far as known
        #[arg(long, conflicts_with = "gains")]
        presets: bool,
    },

    /// List actions and monitors
    Actions {
        /// Include advanced actions and monitors, e.g. to restore the device
        /// after a test that has not completed
        #[arg(short, long)]
        all: bool,
    },

    /// Run an action, e.g. next-track
    ///
    /// Press Ctrl-C to stop long-running actions, which then restore the
    /// normal operation of the device.
    Run {
        /// ID of the action
        id: String,

        /// Parameters, as <param>=<value>
        params: Vec<String>,
    },

    /// Continuously print changes or records until stopped via Ctrl-C
    ///
    /// "monitor settings" and "monitor status" print the current values,
    /// like "settings" and "status", followed by one line for each change.
    /// "monitor changes" does both at once. With --json, each line contains
    /// the full state, with values being null until they are known.
    ///
    /// Other monitors of the device, e.g. head-gestures, print their records
    /// as they are reported, see "actions".
    ///
    /// Keeps the connection open and reconnects if it is lost.
    Monitor {
        /// settings, status, changes, or the ID of a monitor of the device
        id: String,

        /// The group to watch with settings, status, or changes, e.g.
        /// noise-control; parameters of other monitors, as <param>=<value>
        params: Vec<String>,

        /// Include advanced values with settings, status, or changes
        #[arg(short, long)]
        all: bool,
    },

    /// Show the volume and the sound exposure (Pixel Buds)
    Hearing,

    /// Control which of the connected devices audio is played from (Pixel
    /// Buds)
    Source {
        #[command(subcommand)]
        command: SourceCommand,
    },

    /// Run a test (Pixel Buds)
    Test {
        #[command(subcommand)]
        command: TestCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum SourceCommand {
    /// Show whether audio is played from another connected device
    Show,

    /// Switch audio to this device
    ///
    /// The other device may pause its playback. This does not prevent it from
    /// taking over again later on.
    Take,
}

#[derive(Debug, Subcommand)]
pub enum TestCommand {
    /// Check the seal of the eartips
    ///
    /// Put in both buds, make sure that they are the current audio output, set
    /// the volume to around 50%, pause any other audio, and stay still in a
    /// quiet environment while the test is running. This plays a bass-heavy
    /// sound for the duration of the test, unless built without sound support.
    ///
    /// If no sound is played, start playing music before running the test.
    /// Steady music with a lot of bass works best. The test may fail if the
    /// music is too quiet.
    EartipFit {
        /// Do not play the test sound (requires playing other audio instead)
        #[arg(long)]
        no_sound: bool,
    },
}
