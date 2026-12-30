//! The session through its public API, rendered offline and on a sound card for tests.
//!
//! The modules are built a second time, with `f64` sessions, by `tests/session_f64.rs`.

mod applied;
mod clip;
mod closing;
mod controls;
mod event_recording;
#[cfg(all(feature = "export", feature = "wav"))]
mod export;
mod feedback;
#[cfg(all(
    feature = "export",
    feature = "wav",
    feature = "aiff",
    feature = "mp3",
    feature = "vorbis"
))]
mod files;
mod generic_function;
mod input;
#[cfg(any(feature = "soundfont", feature = "sfz"))]
mod instruments;
mod load;
mod midi_clip;
#[cfg(feature = "midi")]
mod midi_connections;
#[cfg(feature = "midi")]
mod midi_follow;
#[cfg(feature = "midi")]
mod midi_input;
#[cfg(feature = "midi")]
mod midi_output;
#[cfg(feature = "midi")]
mod midi_support;
mod model_values;
mod notes;
mod output;
mod patch;
mod pitch;
mod rebuild;
mod recording;
mod refused;
#[cfg(feature = "serde")]
mod saved_configs;
mod speakers;
mod spin_values;
mod streaming;
mod support;
mod transport;
mod values;

/// The sample type of the sessions of these tests.
pub(crate) type TestSample = f32;
