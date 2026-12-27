//! The session through its public API, rendered offline and on a sound card for tests.

mod applied;
mod clip;
mod controls;
#[cfg(feature = "export")]
mod export;
mod feedback;
mod input;
mod load;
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
