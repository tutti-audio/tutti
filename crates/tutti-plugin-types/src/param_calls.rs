//! A plugin's parameters as its handle asks them: [`ParameterCalls`], what the
//! two hostings add to it with the state calls ([`InProcessCalls`],
//! [`OutOfProcessCalls`]), and why a question about a parameter has no answer
//! ([`ParamAskError`]).

use thiserror::Error;
use tutti_units::{Normalized, ParamId};

use crate::{
    Answer, BypassWrite, EditOutcome, OwnBypass, ParamEdit, ParamRole, ParamWriteError,
    ParameterInfo, PluginValue, StateCalls,
};

/// Why a question about a parameter has no answer from the plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Error)]
pub enum ParamAskError {
    /// The plugin is lost, or its hosting ended before it answered.
    #[error("the plugin is lost")]
    Lost,
    /// The plugin did not answer in time: out of process the query deadline
    /// passed. (In process the question waits for the main thread, and the
    /// session's own deadline ends it.)
    #[error("the plugin did not answer in time")]
    Stalled,
    /// The plugin has no answer: it does not declare the parameter, or its
    /// format has no such conversion for it.
    #[error("the plugin has no answer")]
    Unsupported,
}

/// The parameter calls both hostings answer, from any thread, as a plugin
/// reads them: each question is an [`Answer`] filled when the plugin replies
/// (at once for a plugin in this process asked on its main thread), and a write
/// stores a value the plugin's next block applies.
pub trait ParameterCalls: Send + Sync {
    /// The static parameter catalog (id, name, range, flags). `None` is
    /// unavailable: the plugin is lost, the backend cannot list, or the
    /// deadline passed; a dropped sender cancels the answer, which a caller
    /// reads as unavailable too.
    fn parameter_descriptors(&self) -> Answer<Option<Vec<ParameterInfo>>>;

    /// The plugin's current value for one parameter, with the host's newest
    /// write to it that no block has applied beside it ([`PluginValue`]): a
    /// read never waits for a block. `None` if unavailable, including when `id`
    /// uses the other addressing model, which addresses no parameter of this
    /// plugin. See [`ParamId`].
    fn parameter_value(&self, id: ParamId) -> Answer<Option<PluginValue>>;

    /// Writes one parameter value, for a UI knob or an initial value.
    ///
    /// The write is stored in the parameter's slot
    /// ([`edit_slots`](crate::edit_slots())) and applied at the head of the
    /// plugin's next block. A read, a save or a fork made before that block
    /// states the write as pending ([`PluginValue`], [`PluginState`](crate::PluginState))
    /// and does not wait for it. It never waits for the plugin, is never dropped
    /// for a locked instance or for lack of room, and a newer write to the same
    /// parameter replaces one no block has taken. A served plugin's is applied
    /// once the server answers the block (or flush) that carried it as handed
    /// to the plugin, and one the server did not hand over is sent again with
    /// the next, unless a newer write or a state or preset load has replaced it.
    ///
    /// A control-side call: it takes a lock, so it belongs to the session's
    /// control threads and pool jobs, not to the audio thread.
    ///
    /// # Errors
    ///
    /// [`ParamWriteError::Undeclared`] when the plugin did not declare `id`;
    /// [`ParamWriteError::Lost`] when it is lost;
    /// [`ParamWriteError::Unanswered`] when a served plugin gave no parameter
    /// list to check `id` against. Nothing is stored in any of the three.
    fn set_parameter_value(&self, id: ParamId, value: Normalized) -> Result<(), ParamWriteError>;

    /// Tells the plugin the host holds a parameter, moves it or lets go: one
    /// step of a host gesture ([`HostEdits`](crate::HostEdits)). The plugin
    /// hears it on its main thread, in the order posted (VST3's
    /// `beginEditFromHost`, AU's gesture notifications). Never waits.
    /// [`EditOutcome::NotDefined`] for a format with no host gesture toward a
    /// parameter of `role`, and nothing is queued.
    fn edit(&self, edit: ParamEdit, role: ParamRole) -> EditOutcome;

    /// The plain value `value` stands for, converted by the plugin's format
    /// ([`Control::parameter_plain`](crate::Control::parameter_plain)), so a
    /// consumer never computes it from a range.
    fn parameter_plain(&self, id: ParamId, value: Normalized)
    -> Answer<Result<f64, ParamAskError>>;

    /// The inverse of [`parameter_plain`](Self::parameter_plain)
    /// ([`Control::parameter_normalized`](crate::Control::parameter_normalized)).
    fn parameter_normalized(
        &self,
        id: ParamId,
        plain: f64,
    ) -> Answer<Result<Normalized, ParamAskError>>;

    /// The plugin's own display string for `value`, such as `"800 Hz"`.
    fn parameter_text(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<String, ParamAskError>>;

    /// Parses `text` with the plugin's own interpretation, for a user typing
    /// into a parameter field.
    ///
    /// **Not a pure query on every format.** VST2's `effString2Parameter` is
    /// a setter with no parse-only counterpart, so asking applies the value.
    fn parameter_value_from_text(
        &self,
        id: ParamId,
        text: &str,
    ) -> Answer<Result<Normalized, ParamAskError>>;
}

/// The calls of a plugin in this process: its [`ParameterCalls`] and
/// [`StateCalls`] run on the plugin's main thread, and the bypass only a plugin
/// the host reaches there can keep.
pub trait InProcessCalls: ParameterCalls + StateCalls {
    /// Whether the plugin's own bypass is on now, read from the plugin without
    /// waiting: `None` when it did not answer, the instance is busy, or this is
    /// not the main thread, so a control tick skips a busy plugin instead of
    /// waiting on it.
    fn bypassed(&self, site: OwnBypass) -> Option<bool>;

    /// Writes the plugin's own bypass where it is a property rather than a
    /// parameter (AU's): on the main thread, at once, and
    /// [`Lost`](BypassWrite::Lost) when the instance is busy or this is not the
    /// main thread.
    fn set_property_bypass(&self, bypassed: bool) -> BypassWrite;
}

/// The calls of a plugin in a plugin-server process: each is a request on the
/// bridge's control lane, answered at the server's reply or at the bridge's
/// deadline. Its bypass is a parameter, compared through the host's mirrored
/// values.
pub trait OutOfProcessCalls: ParameterCalls + StateCalls {
    /// Loads `state` into the plugin's in-process editor instance alone, the
    /// one an Audio Unit's editor runs in, so its display follows a state the
    /// server took ([`StateCalls::load_state`]). Best effort: a plugin whose
    /// editor instance cannot take it shows its defaults.
    fn mirror_state(&self, main: crate::MainThreadMarker, state: &[u8]);
}
