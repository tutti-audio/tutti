//! What a loaded plugin answers from any thread ([`AnyThread`]), and its
//! liveness as its host observes it ([`Health`]).
//!
//! Both are what a `PluginHandle` holds beside the main-thread
//! [`Control`](crate::Control): a handle is cloned into pool jobs and
//! polled from any thread, so these calls take no
//! [`MainThreadMarker`](crate::MainThreadMarker).

use crate::{
    AutomationMode, AutomationModeError, PipelineCounts, PluginFailure, RenderMode, StateError,
    StateUse, TerminationReason,
};
use tutti_units::Normalized;
use tutti_units::ParamId;

/// A plugin's saved state with the writes the host made that the bytes do not
/// hold yet ([`AnyThread::save_state`]): a save never waits for a block, so it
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

/// One parameter as a read answers it ([`ParameterCalls::parameter_value`](crate::ParameterCalls::parameter_value)): the
/// value the plugin holds beside the host's newest write it has not applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PluginValue {
    /// The plugin's own value.
    pub plugin: Normalized,
    /// The host's newest write no block has applied, if there is one.
    pub pending: Option<Normalized>,
}

impl PluginValue {
    /// A plugin's value with no write pending.
    #[must_use]
    pub const fn new(plugin: Normalized) -> Self {
        Self {
            plugin,
            pending: None,
        }
    }

    /// What the host wants the parameter to be: the pending write, else the
    /// plugin's value.
    #[must_use]
    pub fn wanted(self) -> Normalized {
        self.pending.unwrap_or(self.plugin)
    }
}

/// What a loaded plugin answers from any thread, without a main-thread token,
/// beyond its parameters ([`ParameterCalls`](crate::ParameterCalls)).
///
/// [`Control`](crate::Control) is a format's main-thread surface, and every
/// call of it takes the token that proves it. This is a *hosting's* surface,
/// and the two overlap on purpose, because the two hostings differ in how they
/// reach the plugin from a thread that is not the main one:
///
/// - **In-process**, the plugin may only be touched on the main thread, so the
///   hosting hops there (through its owner's `MainWork`) and calls `Control`; off the main
///   thread the call waits for the next main-thread tick up to a deadline, and
///   answers "unavailable" when it passes (`false`,
///   [`StateError::Unavailable`]). An owner that has never run its collector
///   has no main thread to hop to: the call answers "unavailable" at once.
/// - **Served**, a bridge answers from any thread, concurrently with the main
///   thread's own calls, so no hop is added. A host
///   that blocks its main thread on a snapshot would be
///   told "unavailable" if it hopped, for a call the bridge can answer.
///
/// A token-free `Control` would erase that difference by pretending the main
/// thread is not needed, which is false for every in-process format; so the
/// token stays on `Control` and the calls a handle makes without one live here.
///
/// Object-safe, `&self`, `Send + Sync`: a handle stores it as `Arc<dyn
/// AnyThread>`.
pub trait AnyThread: Send + Sync {
    /// Serializes the plugin's state for `state_use`: its own bytes, the same a
    /// project save stores for [`StateUse::Project`], with the host writes no
    /// block has applied beside them ([`PluginState`]). A plugin with nothing to
    /// save answers empty bytes.
    ///
    /// Never waits for a block. Blocks on a round trip (served) or a main-thread
    /// tick (in-process).
    ///
    /// # Errors
    ///
    /// A [`StateError`] saying why no state was produced: the plugin crashed,
    /// refused, the state exceeds the transport's limit, the transfer stalled,
    /// or ([`StateError::Unavailable`]) the plugin was not asked because the
    /// main thread did not answer in time.
    fn save_state(&self, state_use: StateUse) -> Result<PluginState, StateError>;

    /// Tells the plugin whether it is rendering offline, and returns whether it
    /// *accepted* the mode (`false` is a refusal or an unavailable plugin, not
    /// an error: the render is unchanged). See
    /// [`Features::RENDER_MODE`](crate::Features).
    fn set_render_mode(&self, mode: RenderMode) -> bool;

    /// Announces the host's automation mode, for the editor's UI feedback
    /// (VST3 `IAutomationState`). Applies to the whole plugin. `Ok(())` means
    /// delivered, not that the plugin visibly reacted.
    ///
    /// # Errors
    ///
    /// [`AutomationModeError`]: the plugin is gone, the push was dropped (the
    /// command queue was full), or this hosting carries no such advisory.
    fn set_automation_mode(&self, mode: AutomationMode) -> Result<(), AutomationModeError>;
}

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
    fn refused_edits(&self) -> u64;

    /// Ends the plugin's server process, latching
    /// [`PluginFailure::Terminated`] with `reason` as why it is dead
    /// (unless it already died of something else). An in-process
    /// plugin has no process to end.
    fn terminate(&self, reason: TerminationReason);
}
