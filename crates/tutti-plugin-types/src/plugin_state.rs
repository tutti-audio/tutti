//! A plugin's saved state as its handle answers it: [`PluginState`].

use tutti_units::{Normalized, ParamId};

/// A plugin's saved state with the writes the host made that the bytes do not
/// hold yet (the handle's `save_state`): a save never waits for a block, so it
/// states what a block has not applied, and a load replays it
/// ([`pending`](Self::pending), after the bytes).
///
/// **The one gap.** A change the plugin made itself, whose report has not yet
/// reached the host, is not in the host's record: replaying a pending write over
/// it can overwrite it, by one report's latency.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginState {
    /// The plugin's own bytes.
    pub bytes: Vec<u8>,
    /// The newest unapplied host write of each parameter.
    pub pending: Vec<(ParamId, Normalized)>,
}

impl PluginState {
    /// The bytes with nothing pending.
    #[must_use]
    pub const fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            pending: Vec::new(),
        }
    }
}
