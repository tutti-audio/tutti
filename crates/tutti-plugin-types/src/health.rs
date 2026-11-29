//! The plugin's liveness as its host observes it ([`Health`]): what a
//! `PluginHandle` reports as its status and acts on.

use crate::{PipelineCounts, PluginFailure, TerminationReason};

/// The plugin's liveness as its host observes it.
///
/// What a `PluginHandle` reports as its `status`
/// and acts on: a served plugin can die, refuse a rate, or stop answering, and
/// an in-process one cannot be observed to (a crash takes the host with it), so
/// its answers say so (never crashed, no refusal, zero counts, nothing to end). Atomic reads and one kill, callable from any
/// thread.
pub trait Health: Send + Sync {
    /// `true` if the plugin is gone (the subprocess crashed). An in-process
    /// plugin is never observed `true`.
    fn is_crashed(&self) -> bool;

    /// Why the plugin died, when it can say. `Some` only when
    /// [`is_crashed`](Self::is_crashed) is `true`. Latched at the detection
    /// site, so it answers even for a crash before the host listened.
    fn crash_cause(&self) -> Option<PluginFailure>;

    /// The refusal of the sample rate, while the plugin refuses it.
    /// An in-process plugin cannot refuse.
    fn rate_refusal(&self) -> Option<crate::RateRefusal>;

    /// Blocks the audio path gave up waiting for, and replies it took (on time
    /// or late), over the plugin's life: a plugin that stays alive but never
    /// returns from `process()` shows as the first growing while the second
    /// does not. An in-process plugin has no budget to miss.
    fn block_counts(&self) -> PipelineCounts;

    /// Host parameter writes the plugin did not take, over its life: a write
    /// refused when it was applied (a read-only or withdrawn parameter). A
    /// write to a plugin that was already lost is refused at the call
    /// ([`ParameterCalls::set_parameter_value`](crate::ParameterCalls::set_parameter_value)) and not counted. A
    /// served plugin's is the server's count, as it last told.
    fn refused_edits(&self) -> tutti_units::Losses;

    /// Ends the plugin's server process, latching
    /// [`PluginFailure::Terminated`] with `reason` as why it is dead
    /// (unless it already died of something else). An in-process
    /// plugin has no process to end.
    fn terminate(&self, reason: TerminationReason);
}
