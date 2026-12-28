//! The tests of `tests/session` that measure sound, again with `f64` sessions.

/// The sample type of the sessions of these tests.
pub(crate) type TestSample = f64;

#[path = "session/applied.rs"]
mod applied;
#[path = "session/clip.rs"]
mod clip;
#[path = "session/controls.rs"]
mod controls;
#[cfg(feature = "export")]
#[path = "session/export.rs"]
mod export;
#[path = "session/feedback.rs"]
mod feedback;
#[path = "session/input.rs"]
mod input;
#[path = "session/load.rs"]
mod load;
#[path = "session/output.rs"]
mod output;
#[path = "session/patch.rs"]
mod patch;
#[path = "session/pitch.rs"]
mod pitch;
#[path = "session/precision.rs"]
mod precision;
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
