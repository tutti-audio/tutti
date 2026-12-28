//! The session through its public API, rendered offline and on a sound card for tests.

mod applied;
mod clip;
mod closing;
mod controls;
#[cfg(feature = "export")]
mod export;
mod feedback;
mod input;
mod load;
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
mod notes;
mod output;
mod patch;
mod pitch;
mod recording;
mod refused;
mod speakers;
mod streaming;
mod support;
mod transport;
mod values;
