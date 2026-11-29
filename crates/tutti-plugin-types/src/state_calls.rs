//! A plugin's state and presets as its handle asks them: [`StateCalls`].

use crate::{Answer, PresetError, PresetId, StateError, StateUse};
use tutti_units::{Normalized, ParamId};

/// The state and preset calls both hostings answer, from any thread: each is an
/// [`Answer`] filled when the plugin replies. A plugin in a plugin server
/// answers at its reply or at the bridge's deadline; one in this process
/// answers on its main thread, at once when the call is made there and at the
/// owner's next main-thread tick otherwise, the first tick included. A load
/// replaces the values the host's earlier parameter writes were made against:
/// those writes are made stale, and a write made while the load runs applies
/// after it.
///
/// A dropped [`Answer`] cancels a call not yet sent. One already sent is not
/// recalled: the plugin may still apply it.
pub trait StateCalls: Send + Sync {
    /// Serializes the plugin's state for `state_use`: its own bytes, the same a
    /// project save stores for [`StateUse::Project`], with the host writes no
    /// block has applied beside them ([`PluginState`]). A plugin with nothing to
    /// save answers empty bytes. Never waits for a block.
    ///
    /// A `None` answer is a call cancelled before the plugin answered: its
    /// hosting ended.
    ///
    /// # Errors
    ///
    /// A [`StateError`] saying why no state was produced: the plugin crashed,
    /// refused, the state exceeds the transport's limit, or the transfer
    /// stalled.
    fn save_state(&self, state_use: StateUse) -> Answer<Result<PluginState, StateError>>;

    /// Puts a project's state `state` back into the plugin. Every host write
    /// made before the call is stale once it runs.
    ///
    /// # Errors
    ///
    /// A [`StateError`] if the state was not applied. A plugin declining a
    /// chunk ([`StateError::Rejected`]) is routine: a state saved by an older
    /// build, a truncated file, a chunk of another plugin.
    fn load_state(&self, state: &[u8]) -> Answer<Result<(), StateError>>;

    /// Asks the plugin to load the preset `id`, by an id its list produced (or,
    /// for CLAP, a path id). As [`load_state`](Self::load_state), every host
    /// write made before the call is stale once it runs.
    ///
    /// # Errors
    ///
    /// What the plugin answered, or [`PresetError::Lost`] when it is gone.
    fn load_preset(&self, id: &PresetId) -> Answer<Result<(), PresetError>>;
}

/// A plugin's saved state with the writes the host made that the bytes do not
/// hold yet ([`StateCalls::save_state`](crate::StateCalls::save_state)): a save never waits for a block, so it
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
