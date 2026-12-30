//! An audio engine for apps that play and mix sound, such as a digital audio workstation (DAW).
//!
//! An app says what should be heard: the nodes that make or change sound, and the wires between
//! them. A [`Session`] plays that, and changes the running sound when the app says something else.
//!
//! This crate has no code of its own. It gathers the crates that an app needs, at versions that
//! fit:
//!
//! * [`session`] plays. Begin there: it has a tour of what an app can do.
//! * `nodes` has the oscillators, filters and effects to play.
//! * [`units`] has the types of their values, such as hertz and decibels.
//! * [`timeline`], [`graph`], [`buffers`] and [`param`] have the types that these three use.
//!
//! # Examples
//!
//! A tone at half of full volume, rendered without a sound card. `Session::start` plays on one:
//!
//! ```
//! # #[cfg(feature = "nodes")] {
//! use tutti::graph::Samples;
//! use tutti::nodes::oscillator::{Oscillator, OscillatorControls, OscillatorWave};
//! use tutti::units::{Amplitude, Hz};
//! use tutti::{Key, Session, Speakers, node, wire};
//!
//! const TONE: Key<OscillatorControls> = Key::new(1);
//!
//! let (session, mut offline) = Session::builder().offline()?;
//! session.patch((
//!     node(TONE, OscillatorWave::Sine, |wave| {
//!         Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.5).unwrap())
//!     }),
//!     wire(TONE, Speakers),
//! ))?;
//! let mut peak = 0.0_f32;
//! offline.render(Samples::new(4_800), |block| {
//!     peak = block.plane(0).iter().fold(peak, |peak, value| peak.max(value.abs()));
//! });
//! assert!((peak - 0.5).abs() < 0.01);
//! # }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Features
//!
//! * `cpal`, on by default: playing on a sound card. On Linux it needs the ALSA headers
//!   (`libasound2-dev` on Debian and Ubuntu).
//! * `export`, on by default: writing a song to a WAV, AIFF, FLAC, Ogg Vorbis or MP3 file, with
//!   `Offline::export`.
//! * `soundfont`, `sfz`: instruments from SoundFont and SFZ files.
//! * `midi`, on by default: MIDI devices, with `midi_input`, `midi_output` and
//!   `TransportControls::follow`. On Linux it needs the ALSA headers. In a web page it is the
//!   browser's Web MIDI: see [`session`] for what is different there. `MidiPorts::publish` makes a
//!   port that other programs see, on Linux and macOS: see `midi_input`.
//! * `nodes`, on by default: the module `nodes`.
//! * `wav`, `aiff`, `flac`, `mp3`, `vorbis`, all on by default: reading these sound files, with the
//!   sources in [`files`].
//! * `pipewire`, `pulseaudio`: on Linux, playing through PipeWire or PulseAudio where it runs, and
//!   through ALSA elsewhere. PipeWire needs `libpipewire-0.3-dev` and `libclang-dev` to build.
//! * `serde`: `Serialize` and `Deserialize` for the settings that a project is made of, such as
//!   `ClipConfig`, `MidiClipConfig`, the configs of instruments and the knobs in `Values`. Sounds
//!   and notes are files of their own: see [`session`].
//! * `wasm-bindgen`: playing in a web page, together with `cpal`. See [`session`].
#![forbid(unsafe_code)]

/// Views of audio in memory: samples, channels and blocks.
#[doc(inline)]
pub use tutti_buffers as buffers;
/// The graph: nodes, wires, and the renderer that runs them on the audio thread.
#[doc(inline)]
pub use tutti_graph as graph;
/// The nodes that make and change sound or notes, for [`node`].
///
/// Not here yet: meters, plugins, and reading the signal back.
///
/// Some names are used twice. [`dynamics::Key`](crate::nodes::dynamics::Key) is the signal that a
/// compressor listens to, and [`Key`] is the app's name for a node.
/// [`gain::Gain`](crate::nodes::gain::Gain) and [`gain::Mix`](crate::nodes::gain::Mix) are nodes,
/// and [`units`] has quantities with these names. Write the module in front of them, as in
/// `dynamics::Key::Own`.
#[cfg(feature = "nodes")]
pub mod nodes {
    /// Playing a sound through a recorded room, cabinet or filter.
    #[doc(inline)]
    pub use tutti_nodes_convolution as convolution;
    /// Delays, chorus, flanger, vibrato and phaser.
    #[doc(inline)]
    pub use tutti_nodes_delay as delay;
    /// Waveshaper, tube, diode clipper, tape-like distortion, bit crusher and quantizer.
    #[doc(inline)]
    pub use tutti_nodes_distortion as distortion;
    /// Compressors, limiters, gates and expanders, a leveller, a transient shaper, and equalizers
    /// and filters that follow the level.
    #[doc(inline)]
    pub use tutti_nodes_dynamics as dynamics;
    /// Filters and equalizers.
    #[doc(inline)]
    pub use tutti_nodes_filter as filter;
    /// Gains, mixes and fades.
    #[doc(inline)]
    pub use tutti_nodes_gain as gain;
    /// Synthesizers that play notes, such as those of [`notes`](crate::notes()).
    #[doc(inline)]
    pub use tutti_nodes_instrument as instrument;
    /// A click on each beat.
    #[doc(inline)]
    pub use tutti_nodes_metronome as metronome;
    /// Changes to notes, such as a transposer and an arpeggiator, and notes at a place in the song.
    #[doc(inline)]
    pub use tutti_nodes_midi as midi;
    /// What moves the parameters of other nodes: slow waves (LFOs), envelopes, a follower of the
    /// level, and automation. For tremolo and auto-pan see [`modulator`].
    #[doc(inline)]
    pub use tutti_nodes_modulation as modulation;
    /// Effects that change a sound with a wave: tremolo, auto-pan, ring modulator and frequency
    /// shifter. For what moves a parameter see [`modulation`].
    #[doc(inline)]
    pub use tutti_nodes_modulator as modulator;
    /// Oscillators, noise and wavetables.
    #[doc(inline)]
    pub use tutti_nodes_oscillator as oscillator;
    /// Struck objects and sung vowels.
    #[doc(inline)]
    pub use tutti_nodes_resonator as resonator;
    /// Reverbs.
    #[doc(inline)]
    pub use tutti_nodes_reverb as reverb;
    /// Pan, width, distance, surround, headphones (HRTF), ambisonics, and the conversion between
    /// channel layouts.
    #[doc(inline)]
    pub use tutti_nodes_spatial as spatial;
    /// Changes to a sound frequency by frequency: pitch shift, noise removal, separating drums from
    /// tones, and giving one sound the spectrum of another.
    #[doc(inline)]
    pub use tutti_nodes_spectral as spectral;
    /// Sources that build a sound from parts: FM, additive, formants and grains.
    #[doc(inline)]
    pub use tutti_nodes_synthesis as synthesis;
    /// Recorded sound at a place in the song, for [`clip`](crate::clip()).
    #[doc(inline)]
    pub use tutti_session::tutti_nodes_clip as clip;
    /// Instruments of recorded sounds from SFZ files, loaded with `Session::load_sfz`.
    #[cfg(feature = "sfz")]
    #[doc(inline)]
    pub use tutti_session::tutti_nodes_sfz as sfz;
    /// Instruments of recorded sounds from SoundFont files, loaded with `Session::load_soundfont`.
    #[cfg(feature = "soundfont")]
    #[doc(inline)]
    pub use tutti_session::tutti_nodes_soundfont as soundfont;
}
/// The parameters of a node, and the list of them that a session saves.
///
/// `#[derive(Controls)]`, for the parameters of a node of your own, needs `tutti-param` in your
/// `Cargo.toml`, at the revision that `tutti` has. A hand-written `impl` needs only this module.
#[doc(inline)]
pub use tutti_param as param;
/// The session: an app says what should be heard, and the running graph follows.
#[doc(inline)]
pub use tutti_session as session;
/// Standard MIDI Files and Clip Files, read and written. A [`ClipTimeline`] is made of one, for
/// [`midi_clip`].
#[doc(inline)]
pub use tutti_session::tutti_nodes_midi::tutti_midi_file as midi_file;
/// Sound files, and other sources of recorded sound, for [`Session::load`] and
/// [`Session::stream`].
#[doc(inline)]
pub use tutti_session::tutti_nodes_stream as files;
/// The values of following another device, such as [`Following`](sync::Following), for
/// [`FollowedDevice::status`].
#[cfg(feature = "midi")]
#[doc(inline)]
pub use tutti_session::tutti_sync as sync;
/// What reads the MIDI Clock and Time Code of a device, with the `Labels` of a time code.
#[cfg(feature = "midi")]
#[doc(inline)]
pub use tutti_session::tutti_sync_midi as midi_sync;
/// MIDI messages, such as the start of a note, for [`notes`].
#[doc(inline)]
pub use tutti_session::tutti_ump as midi;
/// The transport: play, stop, seek and loop on exact frames.
#[doc(inline)]
pub use tutti_timeline as timeline;
/// Quantities with a type of their own: hertz, decibels, beats, frames.
#[doc(inline)]
pub use tutti_units as units;

#[cfg(feature = "midi")]
#[doc(inline)]
pub use tutti_session::{
    AppTransport, FollowConfig, FollowSource, FollowedDevice, FollowerLosses, MachineControl,
    MainThreadMarker, MidiConnectionState, MidiInputConfig, MidiInputControls, MidiInputEvent,
    MidiOutputConfig, MidiOutputControls, MidiOutputEvent, MidiPorts, MidiVirtualPort, midi_input,
    midi_output,
};
#[doc(inline)]
pub use tutti_session::{
    Applied, ClipConfig, ClipControls, ClipPitch, ClipSound, ConnectionConfig, ConnectionEvent,
    ConnectionState, Event, Events, FeedbackConfig, InputControls, IntoPatch, Key, ListedDevice,
    NoControls, NodeControls, NotesControls, Offline, Patch, Recording, Session, SessionBuilder,
    SessionSample, Speakers, Task, Uncompared, Values, clip, feedback, input, node, notes, wire,
};
#[doc(inline)]
pub use tutti_session::{
    ClipTimeline, ClipTimelineError, MidiClipConfig, MidiClipControls, MidiClipError,
    MidiClipLosses, midi_clip,
};
#[doc(inline)]
pub use tutti_session::{EventRecording, MidiClipTask, TryWaitError, WaitTimeoutError};
#[cfg(feature = "export")]
#[doc(inline)]
pub use tutti_session::{ExportConfig, ExportTail};

#[cfg(all(doctest, feature = "cpal", feature = "nodes"))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

#[cfg(all(doctest, feature = "cpal", feature = "nodes"))]
#[doc = include_str!("../../../README.md")]
struct RepositoryReadmeDoctests;
