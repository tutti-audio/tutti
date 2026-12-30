//! The tests of `tests/session` again, with `f64` sessions.

/// The sample type of the sessions of these tests.
pub(crate) type TestSample = f64;

#[path = "session/applied.rs"]
mod applied;
#[path = "session/clip.rs"]
mod clip;
#[path = "session/closing.rs"]
mod closing;
#[path = "session/controls.rs"]
mod controls;
#[cfg(all(feature = "export", feature = "wav"))]
#[path = "session/export.rs"]
mod export;
#[path = "session/feedback.rs"]
mod feedback;
#[cfg(all(
    feature = "export",
    feature = "wav",
    feature = "aiff",
    feature = "mp3",
    feature = "vorbis"
))]
#[path = "session/files.rs"]
mod files;
#[path = "session/input.rs"]
mod input;
#[cfg(any(feature = "soundfont", feature = "sfz"))]
#[path = "session/instruments.rs"]
mod instruments;
#[path = "session/load.rs"]
mod load;
#[path = "session/midi_clip.rs"]
mod midi_clip;
#[cfg(feature = "midi")]
#[path = "session/midi_connections.rs"]
mod midi_connections;
#[cfg(feature = "midi")]
#[path = "session/midi_follow.rs"]
mod midi_follow;
#[cfg(feature = "midi")]
#[path = "session/midi_input.rs"]
mod midi_input;
#[cfg(feature = "midi")]
#[path = "session/midi_output.rs"]
mod midi_output;
#[cfg(feature = "midi")]
#[path = "session/midi_support.rs"]
mod midi_support;
#[path = "session/notes.rs"]
mod notes;
#[path = "session/output.rs"]
mod output;
#[path = "session/patch.rs"]
mod patch;
#[path = "session/pitch.rs"]
mod pitch;
#[path = "session/precision.rs"]
mod precision;
#[path = "session/rebuild.rs"]
mod rebuild;
#[path = "session/recording.rs"]
mod recording;
#[path = "session/refused.rs"]
mod refused;
#[path = "session/speakers.rs"]
mod speakers;
#[path = "session/streaming.rs"]
mod streaming;
#[path = "session/support.rs"]
mod support;
#[path = "session/transport.rs"]
mod transport;
#[path = "session/values.rs"]
mod values;
