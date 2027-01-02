//! Plays what an app describes, and changes the running sound when the description changes.
//!
//! An app hands a [`Session`] a *patch*: the nodes that make or change sound, and the wires between
//! them. To add, remove or connect something, it hands over the whole patch again. The session
//! finds what is different and changes only that, so what stays the same goes on without a break.
//!
//! # Quick start
//!
//! A sawtooth wave through a filter, on the default sound card, and then without the filter:
//!
//! ```no_run
//! # #[cfg(feature = "cpal")] {
//! use std::{thread, time::Duration};
//! use tutti_nodes_filter::{Response, Svf, SvfControls};
//! use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
//! use tutti_session::tutti_graph::ChannelMap;
//! use tutti_session::{IntoPatch, Key, Patch, Session, Speakers, node, wire};
//! use tutti_units::{Amplitude, Hz, Q};
//!
//! // The app's own numbers for its nodes, with the type of each node's controls.
//! const TONE: Key<OscillatorControls> = Key::new(1);
//! const FILTER: Key<SvfControls> = Key::new(2);
//!
//! // What should be heard, for one state of the app.
//! fn song(is_filtered: bool) -> Patch {
//!     let tone = node(TONE, OscillatorWave::Saw, |wave| {
//!         Oscillator::new(*wave, Hz::new(220.0), Amplitude::new(0.1).unwrap())
//!     });
//!     if !is_filtered {
//!         return (tone, wire(TONE, Speakers)).into_patch();
//!     }
//!     let filter = node(FILTER, ChannelMap::MONO, |channels| {
//!         Svf::new(*channels, Response::LowPass, Hz::new(1_000.0), Q::BUTTERWORTH)
//!     });
//!     (tone, filter, wire(TONE, FILTER), wire(FILTER, Speakers)).into_patch()
//! }
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let session = Session::start()?;
//!     session.patch(song(true))?;
//!     thread::sleep(Duration::from_secs(1));
//!
//!     // The oscillator goes on. Only the filter is taken out.
//!     session.patch(song(false))?;
//!     thread::sleep(Duration::from_secs(1));
//!     Ok(())
//! }
//! # }
//! ```
//!
//! # Turning a knob
//!
//! A parameter, such as the pitch of a tone, is set through the node's controls. It needs no patch,
//! and is heard at once:
//!
//! ```
//! # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
//! # use tutti_session::{Key, Session, node};
//! # use tutti_units::{Amplitude, Hz};
//! # const TONE: Key<OscillatorControls> = Key::new(1);
//! # let (session, _offline) = Session::builder().offline()?;
//! # session.patch(node(TONE, OscillatorWave::Sine, |wave| {
//! #     Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
//! # }))?;
//! let tone = session.controls(TONE)?;
//! tone.now().frequency.store(Hz::new(220.0));
//! assert_eq!(tone.now().frequency.load(), Hz::new(220.0));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Rendering without a sound card
//!
//! For a file or a test, an [`Offline`] session renders when it is told to:
//!
//! ```
//! # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
//! # use tutti_session::{Key, Session, Speakers, node, wire};
//! # use tutti_units::{Amplitude, Hz};
//! use tutti_session::tutti_graph::Samples;
//! # const TONE: Key<OscillatorControls> = Key::new(1);
//!
//! let (session, mut offline) = Session::builder().offline()?;
//! session.patch((
//!     node(TONE, OscillatorWave::Sine, |wave| {
//!         Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
//!     }),
//!     wire(TONE, Speakers),
//! ))?;
//! // One second at 48,000 frames per second, in blocks.
//! let mut left = Vec::new();
//! offline.render(Samples::new(48_000), |block| left.extend_from_slice(block.plane(0)));
//! assert_eq!(left.len(), 48_000);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # What to use for what
//!
//! To say what is heard:
//!
//! * [`Session::patch`] takes the whole description, and refuses one that does not fit together.
//! * [`node`] and [`wire`] are its parts. [`Key`] names a node, and [`Speakers`] is where it ends.
//! * [`clip`] is a node that plays recorded sound at a place in the song. [`Session::load`] reads
//!   the sound from a file, and [`Session::stream`] reads it while it plays.
//! * `Session::load_soundfont` and `Session::load_sfz` read instruments of recorded sounds, with
//!   the features `soundfont` and `sfz`. Their nodes are those of `tutti-nodes-soundfont` and
//!   `tutti-nodes-sfz`, in [`node`].
//! * [`midi_clip`] is a node that plays notes at a place in the song, such as those of a MIDI file.
//! * [`feedback`] is a node that lets sound go in a circle, for echoes of any kind.
//! * [`notes`] is a node that plays the notes that the app sends, such as from keys on the screen.
//! * `midi_input` is a node that plays what comes from MIDI keyboards, with the feature `midi`.
//! * `midi_output` is a node that sends notes to a MIDI device, such as a synthesizer, with the
//!   feature `midi`.
//! * `TransportControls::follow` makes the transport follow the MIDI Clock or MIDI Time Code of
//!   another device, with the feature `midi`.
//! * `MidiPorts::publish` makes a port that other programs see, which the two MIDI nodes use as any
//!   port, with the feature `midi`: see `midi_input`.
//! * `plugin()` is a node that plays a CLAP, VST 3 or Audio Unit plugin, with the feature `plugin`.
//!   `Session::load_plugin` loads one in a process of its own, and a `Plugin` saves it and opens
//!   its window.
//! * [`Uncompared`] is for a setting that cannot be compared.
//!
//! To change and save it:
//!
//! * [`Session::controls`] gives the knobs of one node.
//! * [`Session::values`] reads all of them, to save them. As a part of a patch, [`Values`] sets
//!   them again.
//! * [`Session::transport`] plays, stops, loops and seeks.
//! * [`input`] is a node that plays what a microphone records.
//! * [`Session::record`] gives the sound of a node between two beats, for a file.
//! * [`Session::record_events`] gives the notes that are played on a node between two beats, on
//!   the beats on which they were played, and makes a [clip](midi_clip()) of them.
//!
//! To know what happens:
//!
//! * [`Applied`] tells when a change is heard. It is a future, and it can also be waited for.
//! * [`Session::output_state`] says whether a sound card plays, and [`Session::events`] reports
//!   when one starts to play or is lost. Async code can read them as a stream.
//!
//! To choose where it plays:
//!
//! * [`Session::builder`] has the sample rate, the speakers and the device.
//! * [`SessionBuilder::sample_type`] makes a session that computes in `f64`. A function that works
//!   for both types has the bound [`SessionSample`].
//! * [`ConnectionConfig`] is the user's choice of a device, for the output and for each
//!   [`input`], to keep in the settings of the app. [`Session::set_output`] changes the output's
//!   while the session plays.
//! * [`SessionBuilder::output_devices`] is for devices of the app's own.
//! * [`Driver`] is for an app that runs the session on a thread of its own.
//!
//! # In a web page
//!
//! With the features `cpal` and `wasm-bindgen`, a session plays in a browser:
//!
//! * Browsers let a page play only after the user has clicked on it or pressed a key. It is best to
//!   call [`start`](SessionBuilder::start) in the function that handles the click. A session that
//!   was started before waits for one, and [`ConnectionState::WaitingForUser`] says so. Then it
//!   starts by itself in Chrome. Other browsers may want a session that is started in the click.
//! * A page cannot block, so [`Applied::wait`], [`Events::wait_next`], [`Recording::wait_next`],
//!   [`EventRecording::wait_next`], the `wait_next_timeout` beside each `wait_next`,
//!   [`Task::wait`], [`MidiClipTask::wait`] and the `wait_timeout` and `wait_deadline` beside each
//!   `wait` panic there if they would have to block. Use `try_wait`, the futures and the streams.
//! * Browsers slow the timers of a page that is not seen. A patch is heard all the same, as
//!   [`Session::patch`] sends it itself, but what waits for a timer is late, by a second or more:
//!   that an [`Applied`] finishes, the events, and the work of nodes, such as loading a sound. What
//!   plays goes on.
//! * An [`input`] finds no device.
//!
//! With the feature `midi`, MIDI devices work through the browser's Web MIDI:
//!
//! * The browser asks the user when `MidiPorts::open` is called, for System Exclusive messages
//!   too, unless its builder says otherwise. A page cannot block, so await `MidiPorts::ready`. It
//!   fails with `PermissionDenied` if the user or the page's policy refuses, and in a page that is
//!   not served securely, and the connections of the nodes end with the same error.
//! * Some browsers have no Web MIDI, and `ready` fails there too.
//! * There are no virtual ports and no MIDI 2.0.
//! * No thread sends, so the driver does: `midi_output` and the commands of
//!   `TransportControls::follow` go out on a timer of the page, up to about 10 ms after the block
//!   with them was rendered. That is in time where the sound card is further ahead than that, and
//!   late by the rest where it is not.
//! * In a page that is not seen, the slowed timers send late and in bursts, such as the MIDI Clock
//!   of a `midi_output`. What devices send still arrives.
//!
//! # What belongs to the app
//!
//! Undo, project files, tracks and paths. Because a patch is the whole description, undo is the
//! description from before the change, handed over again. The knobs go back too if it has the
//! [`Values`] from then.
//!
//! # Crate features
//!
//! * `cpal`: the sound cards of the system, for `Session::start`. On Linux it needs the ALSA
//!   headers. Without it, a session plays only on the devices that
//!   [`SessionBuilder::output_devices`] gives.
//! * `export`: writing a song to a file, with `Offline::export`.
//! * `midi`: MIDI devices, with `midi_input`, `midi_output` and `TransportControls::follow`. On
//!   Linux it needs the ALSA headers. [In a web page](#in-a-web-page) says what is different
//!   there.
//! * `soundfont`, `sfz`: instruments from SoundFont and SFZ files.
//! * `serde`: saving and loading of [`Values`], [`ClipConfig`], [`MidiClipConfig`],
//!   [`ConnectionConfig`], [`FeedbackConfig`], `ExportConfig`, `MidiInputConfig`,
//!   `MidiOutputConfig` and `FollowConfig`. It turns on the `serde` feature of the crates that
//!   this one re-exports too, for settings such as `SfzConfig`, `SoundFontConfig` and
//!   `StreamSettings`. Sounds and notes are not saved this way: see [`clip`](clip()) and
//!   [`midi_clip`](midi_clip()).
//! * `pipewire`, `pulseaudio`: on Linux, a session plays through PipeWire or PulseAudio where it
//!   runs, and through ALSA elsewhere. With both features, PipeWire comes first. They turn on
//!   `cpal`. PipeWire needs its headers and libclang to build.
//! * `wav`, `aiff`, `flac`, `mp3`, `vorbis`: the sources in [`tutti_stream`] that read these
//!   files, for [`Session::load`].
//! * `wasm-bindgen`: playing in a web page, together with `cpal`.
//!
//! It needs `std`.
#![forbid(unsafe_code)]

mod applied;
mod background_threads;
mod builder;
mod clip;
mod completion;
mod controls;
mod driver;
mod event_recording;
mod events;
#[cfg(feature = "export")]
mod export;
mod feedback;
mod input;
#[cfg(any(feature = "soundfont", feature = "sfz"))]
mod instrument;
mod key;
mod midi_clip;
#[cfg(feature = "midi")]
mod midi_connection;
#[cfg(feature = "midi")]
mod midi_follow;
#[cfg(feature = "midi")]
mod midi_input;
#[cfg(feature = "midi")]
mod midi_output;
mod node_key;
mod nodes;
mod notes;
mod offline;
mod output;
mod patch;
#[cfg(test)]
mod patch_order_tests;
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
mod plugin;
mod recording;
mod sample;
mod session;
mod sound;
mod speakers;
mod task;
mod transport;
mod values;
mod waitable;
mod waiting;
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    feature = "wasm-bindgen"
))]
mod web;
mod worker;

/// Runs the example of the README as a documentation test.
#[cfg(all(doctest, feature = "cpal"))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

pub use applied::{Applied, ApplyError, ChangeResult, Patched};
pub use builder::SessionBuilder;
pub use builder::StartError;
pub use clip::clip;
pub use controls::{CurrentControls, NodeControls};
pub use driver::Driver;
pub use event_recording::{EventRecording, MidiClipTask};
pub use events::{Event, Events};
#[cfg(feature = "export")]
pub use export::{ExportConfig, ExportError};
pub use feedback::{FeedbackConfig, feedback};
pub use input::{InputControls, input};
pub use key::{Key, NodeId};
pub use midi_clip::midi_clip;
#[cfg(feature = "midi")]
pub use midi_follow::{FollowConfig, FollowedDevice};
#[cfg(feature = "midi")]
pub use midi_input::{MidiInputControls, midi_input};
#[cfg(feature = "midi")]
pub use midi_output::{MidiOutputControls, midi_output};
pub use nodes::PatchError;
pub use notes::{NotesControls, notes};
pub use offline::Offline;
pub use patch::{IntoPatch, NoControls, Patch, Source, Speakers, Target, Uncompared, node, wire};
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use plugin::{
    Plugin, PluginEvent, Plugins, SavePluginError, SavedPlugin, ServerProgram, plugin,
};
pub use recording::{RecordError, Recording};
pub use sample::SessionSample;
pub use session::{Session, UnknownNode};
pub use sound::{LoadError, StreamError};
pub use task::Task;
pub use transport::TransportControls;
pub use tutti_audio_device::{
    self, ConnectionConfig, ConnectionError, ConnectionEvent, ConnectionState, DeviceError,
    DeviceId, ListedDevice, OpenDevice, web_time,
};
pub use tutti_buffers;
#[cfg(feature = "cpal")]
pub use tutti_cpal;
#[cfg(feature = "export")]
pub use tutti_export;
#[cfg(feature = "export")]
#[doc(inline)]
pub use tutti_export::ExportTail;
pub use tutti_graph;
pub use tutti_graph_transport::TransportSource;
#[cfg(feature = "midi")]
pub use tutti_midi_connection::{
    self, ConnectionState as MidiConnectionState, InputConfig as MidiInputConfig,
    InputEvent as MidiInputEvent, OutputConfig as MidiOutputConfig, OutputEvent as MidiOutputEvent,
    Ports as MidiPorts, VirtualPort as MidiVirtualPort,
    tutti_midi_os::tutti_rt_main_thread::MainThreadMarker,
};
pub use tutti_nodes_clip;
/// What the app sets through these controls stays until a patch gives another value.
pub use tutti_nodes_clip::ClipControls;
pub use tutti_nodes_clip::tutti_graph_node::WorkError;
pub use tutti_nodes_clip::{
    ClipAudio, ClipConfig, ClipFade, ClipInterpolation, ClipLosses, ClipMap, ClipPitch, ClipSound,
};
pub use tutti_nodes_clip::{ClipSourceError, StreamCapacity, VocoderSettings};
pub use tutti_nodes_feedback::DelayTooLong;
pub use tutti_nodes_midi;
/// What the app sets through these controls stays until a patch gives another value.
pub use tutti_nodes_midi::MidiClipControls;
pub use tutti_nodes_midi::MidiClipLosses;
pub use tutti_nodes_midi::tutti_midi_effects::{
    ClipTimeline, ClipTimelineError, MidiClipConfig, MidiClipError,
};
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use tutti_nodes_plugin;
/// The controls of a [`plugin()`] node: the plugin's knobs, and what the node counts.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use tutti_nodes_plugin::PluginNodeControls as PluginControls;
#[cfg(feature = "sfz")]
pub use tutti_nodes_sfz;
#[cfg(feature = "soundfont")]
pub use tutti_nodes_soundfont;
pub use tutti_param;
/// Your own app, used as the program that a plugin's process runs.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use tutti_plugin::ChildProgram;
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use tutti_plugin::{
    self, Error as PluginError, ErrorKind as PluginErrorKind, Host, PluginSource,
};
/// For [`Timeouts`](tutti_plugin_client::Timeouts), which [`Plugins::with_timeouts`] takes.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use tutti_plugin_client;
/// What a plugin's slot is made of: [`PluginControls::node_epoch`] and what is saved of a plugin.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use tutti_plugin_slot;
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use tutti_plugin_slot::Setting as PluginSetting;
/// The size of a plugin's window: in physical pixels, and on macOS in points.
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use tutti_plugin_slot::tutti_plugin_types::EditorSize;
#[cfg(all(feature = "plugin", not(target_family = "wasm")))]
pub use tutti_plugin_slot::tutti_plugin_types::Notice as PluginNotice;
pub use tutti_stream;
#[cfg(feature = "midi")]
pub use tutti_sync_midi::{self, tutti_sync};
#[cfg(feature = "midi")]
pub use tutti_sync_midi::{FollowSource, FollowerLosses, MachineControl, tutti_sync::AppTransport};
pub use tutti_timeline;
pub use tutti_ump;
pub use values::{NodeValues, SavedValue, SetValueError, Values};
pub use waiting::{TryWaitError, WaitTimeoutError};
