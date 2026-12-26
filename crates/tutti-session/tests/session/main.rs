//! The session through its public API, rendered offline and on a sound card for tests.

mod applied;
#[cfg(feature = "cpal")]
mod fake;
#[cfg(feature = "cpal")]
mod output;
mod patch;
mod refused;
mod speakers;
mod support;
mod transport;
mod values;
