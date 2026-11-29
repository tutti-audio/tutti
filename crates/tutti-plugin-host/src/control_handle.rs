//! [`PluginHandle`] — the control-side face of a loaded plugin.
//!
//! Assembled from whichever capability traits its backend implements, so a
//! capability the backend lacks reads as `None` rather than erroring at the call.
//! Audio never travels through here; this is the off-RT half.

use crate::{
    InvalidateSink, MidiMapSlot, ParameterChangeSink, PluginSignal, RefreshSink, Subscription,
    TransportSink,
};
use dpi::Size;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tutti_plugin_types::{
    Answer, AnyThread, AutomationMode, AutomationModeError, Control, EditOutcome, EditPasses,
    EditorCapabilities, EditorError, Features, Health, InProcessParams, OutOfProcessParams,
    OwnBypass, ParamAskError, ParamEdit, ParamRole, ParamWriteError, ParameterCalls, ParameterInfo,
    PluginError, PluginFailure, PluginState, PluginValue, RenderMode, StateError,
    TerminationReason, WindowHandle, Writes, bypass_value,
};
use tutti_plugin_types::{BypassWrite, PipelineCounts};
use tutti_plugin_types::{ContentScale, KeyEvent, KeyUse};
use tutti_plugin_types::{EditorOpened, TrackInfo};
use tutti_plugin_types::{
    LayoutSupport, PluginBus, PluginDescriptor, PluginPreset, PluginWiring, PresetError, PresetId,
    PresetSupport,
};
use tutti_plugin_types::{
    MainThreadMarker, MidiAssignment, MidiMapApplied, PluginLearnError, StateUse,
};
#[cfg(doc)]
use tutti_plugin_types::{PluginInvalidation, PluginRefresh, TransportRequest};
use tutti_rt::PushError;
use tutti_units::Normalized;
use tutti_units::ParamId;

/// How a [`PluginHandle`] reaches a plugin's main-thread [`Control`].
///
/// A `Control` call takes the token and `&mut self`, and the plugin sits
/// behind a lock (in-process) or in the bridge (out-of-process), so it is lent to a
/// closure rather than handed out. An out-of-process plugin's control is `Clone` and
/// holds no lock, which is the blanket impl; an in-process plugin's is
/// `ControlBackend`, which locks the instance and pumps on
/// [`editor_idle`](Self::editor_idle).
///
/// The plain [`Control`] is the plugin's own. What an activation adds to a
/// write or to the edit passes is the controller's, which the plugin's `Control`
/// does not answer, so [`lend_writes`](Self::lend_writes) and
/// [`lend_edit_passes`](Self::lend_edit_passes) lend those.
pub trait MainThreadControl: Send + Sync {
    /// Runs `f` on the plugin's `Control`, or does not run it when the plugin
    /// is lost.
    fn lend(&self, f: &mut dyn FnMut(&mut dyn Control));

    /// Runs `f` on the plugin's [`Writes`]: the controller's while the plugin
    /// is active, so a write reaches the Processor too. Not run when the plugin
    /// is lost.
    fn lend_writes(&self, f: &mut dyn FnMut(&mut dyn Writes));

    /// Runs `f` on the plugin's [`EditPasses`]: the controller's while the
    /// plugin is active, which adds what the Processor reported. Not run when
    /// the plugin is lost.
    fn lend_edit_passes(&self, f: &mut dyn FnMut(&mut dyn EditPasses));

    /// The host's parameter writes no block has applied, from the record kept
    /// apart from the plugin: the writes [`ParameterCalls::set_parameter_value`]
    /// stored. The default is for a control whose writes are not held apart from
    /// the plugin (an out-of-process plugin's flushes its own before it
    /// answers). Never waits.
    fn pending(&self) -> Vec<(ParamId, Normalized)> {
        Vec::new()
    }

    /// Runs `f`, a state or preset load, on the plugin's [`Writes`], or does not
    /// run it when the plugin is lost. The values the host's parameter writes
    /// so far were made against are replaced by it: those writes are made
    /// stale, so none lands after the load, and a write made while `f` runs is
    /// held and applies after it. The default is for a control whose writes are
    /// not held apart from the plugin (an out-of-process plugin's `Writes`
    /// resets its own).
    ///
    /// `Pending`, and `f` not run, while a node is draining the host's writes:
    /// the load begins once no drain can straddle it, so ask again.
    fn restoring(&self, f: &mut dyn FnMut(&mut dyn Writes)) -> std::task::Poll<()> {
        self.lend_writes(f);
        std::task::Poll::Ready(())
    }

    /// The editor's tick, which an in-process plugin pairs with the pump of
    /// what the plugin changed about itself.
    fn editor_idle(&self, main: MainThreadMarker);

    /// One non-blocking pass over what the plugin asked the host to wait on:
    /// its descriptors looked at and its timers checked against the clock, and
    /// what is ready handed back
    /// ([`service_now`](crate::service_now)). The wait the plugin
    /// server's main loop blocks in, as an in-process host without a loop of its
    /// own can make it, between frames. A plugin that is lost is not asked.
    fn service_wakeups(&self, main: MainThreadMarker) {
        self.lend(&mut |control| crate::service_now(control, main));
    }
}

impl<C: Control + Writes + EditPasses + Clone + Send + Sync> MainThreadControl for C {
    fn lend(&self, f: &mut dyn FnMut(&mut dyn Control)) {
        f(&mut self.clone());
    }

    fn lend_writes(&self, f: &mut dyn FnMut(&mut dyn Writes)) {
        f(&mut self.clone());
    }

    fn lend_edit_passes(&self, f: &mut dyn FnMut(&mut dyn EditPasses)) {
        f(&mut self.clone());
    }

    fn editor_idle(&self, main: MainThreadMarker) {
        self.lend(&mut |control| control.editor_idle(main));
    }
}

/// `f` on the lent control, and its answer; `None` when the plugin is lost.
fn lent<R>(control: &dyn MainThreadControl, f: impl FnOnce(&mut dyn Control) -> R) -> Option<R> {
    let mut f = Some(f);
    let mut answer = None;
    control.lend(&mut |c| answer = f.take().map(|f| f(c)));
    answer
}

/// [`lent`] for the plugin's [`Writes`] ([`MainThreadControl::lend_writes`]).
fn lent_writes<R>(
    control: &dyn MainThreadControl,
    f: impl FnOnce(&mut dyn Writes) -> R,
) -> Option<R> {
    let mut f = Some(f);
    let mut answer = None;
    control.lend_writes(&mut |c| answer = f.take().map(|f| f(c)));
    answer
}

/// [`lent`] for the plugin's [`EditPasses`]
/// ([`MainThreadControl::lend_edit_passes`]).
fn lent_edit_passes<R>(
    control: &dyn MainThreadControl,
    f: impl FnOnce(&mut dyn EditPasses) -> R,
) -> Option<R> {
    let mut f = Some(f);
    let mut answer = None;
    control.lend_edit_passes(&mut |c| answer = f.take().map(|f| f(c)));
    answer
}

/// [`lent_writes`] for a state or preset load ([`MainThreadControl::restoring`]).
fn lent_restoring<R>(
    control: &dyn MainThreadControl,
    f: impl FnOnce(&mut dyn Writes) -> R,
) -> std::task::Poll<Option<R>> {
    let mut f = Some(f);
    let mut answer = None;
    control
        .restoring(&mut |c| answer = f.take().map(|f| f(c)))
        .map(|()| answer)
}

/// A plugin's error as the editor's.
fn editor_error(error: PluginError) -> EditorError {
    match error {
        PluginError::Editor(editor) => editor,
        other => EditorError::PluginError(other.to_string()),
    }
}

/// Which plugin instance a [`PluginHandle`] reaches ([`PluginHandle::instance`]):
/// one created plugin. A handle and its clones share it; a crash recovery, a
/// reload or a replace loads the plugin again and gets a handle of a new
/// instance, so ids from before differ from ids after.
///
/// It keeps nothing of the plugin alive, so any thread may hold and drop it.
#[derive(Clone, Debug)]
pub struct InstanceId(std::sync::Weak<()>);

impl PartialEq for InstanceId {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Weak::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for InstanceId {}

/// Whether a plugin is still answering — [`PluginHandle::status`].
///
/// Two variants because the engine can only speak to what it can *detect*. A
/// dead bridge is a fact latched at a known site with a known reason; a plugin
/// that is merely misbehaving is a judgement made by counting failed calls, and
/// how many failures over how long is the host's policy, not the engine's. See
/// [`PluginHandle::status`] for why `Alive` must not be read as "healthy".
#[derive(Debug, Clone)]
pub enum PluginStatus {
    /// The bridge is up. **Not** a promise the plugin is behaving — only that
    /// it has not died in a way the engine can see.
    Alive,
    /// The plugin is gone and is not coming back: the subprocess never
    /// connected, failed the handshake, or its stream dropped mid-session.
    ///
    /// Terminal. The engine offers no relaunch, so recovery means loading a
    /// replacement and restoring whatever state was captured while the plugin
    /// was alive.
    Dead {
        /// Why the plugin died, latched at the detection site.
        cause: PluginFailure,
    },
    /// The plugin refused the sample rate the engine runs at. It stays
    /// loaded and renders silence, and it is retried at every later rate
    /// change (the error clears when it takes one).
    ///
    /// Not [`Dead`](Self::Dead): the declared latency stands, so the graph's
    /// plan does not change, and nothing needs reloading.
    RateRefused(tutti_plugin_types::RateRefusal),
}

impl PluginStatus {
    /// `true` for [`Dead`](Self::Dead), for a call site that wants the bool.
    #[must_use]
    pub fn is_dead(&self) -> bool {
        matches!(self, Self::Dead { .. })
    }

    /// `true` for [`Alive`](Self::Alive).
    #[must_use]
    pub fn is_alive(&self) -> bool {
        matches!(self, Self::Alive)
    }

    /// Why the plugin died, or `None` while it is alive.
    pub fn cause(&self) -> Option<&PluginFailure> {
        match self {
            Self::Dead { cause } => Some(cause),
            Self::Alive | Self::RateRefused(_) => None,
        }
    }
}

/// Where a plugin runs, as its [`PluginHandle`] reaches its parameters: each
/// arm holds what that hosting answers with, so a call one hosting cannot
/// honour is a method of the other arm alone.
#[derive(Clone)]
pub(crate) enum Hosting {
    /// The plugin runs in this process: its calls run on the main thread, and
    /// it can keep a bypass of its own that is a property.
    InProcess(Arc<dyn InProcessParams>),
    /// The plugin runs in a plugin-server process: its calls are requests on
    /// the bridge, and its bypass is a parameter.
    OutOfProcess(Arc<dyn OutOfProcessParams>),
}

impl std::fmt::Debug for Hosting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InProcess(_) => "Hosting::InProcess",
            Self::OutOfProcess(_) => "Hosting::OutOfProcess",
        })
    }
}

impl Hosting {
    /// The calls both hostings answer.
    fn calls(&self) -> &dyn ParameterCalls {
        match self {
            Self::InProcess(plugin) => &**plugin,
            Self::OutOfProcess(plugin) => &**plugin,
        }
    }
}

/// Main-thread control handle for a loaded plugin.
///
/// Hosting-agnostic: it holds the plugin's [`AnyThread`] and [`Health`], the
/// parameter calls of its hosting and its [`MainThreadControl`] when it has one, so out-of-process VST3/CLAP/AU
/// and in-process VST2 hosting share this surface.
///
/// Clone is cheap (`Arc`-based). Action methods return `&Self` for chaining.
///
/// # What each call costs
///
/// Nothing in a method's signature says whether it touches the plugin, so the
/// surface divides into four tiers that a caller has to know about. Getting
/// this wrong is not a slow frame — it is a **ten-second** one.
///
/// **Free.** [`descriptor`](Self::descriptor), [`loaded`](Self::loaded),
/// [`name`](Self::name), [`has_editor`](Self::has_editor),
/// [`preset_support`](Self::preset_support),
/// [`layout_support`](Self::layout_support), the bus-topology accessors, and
/// every capability accessor read a struct filled in at load time.
/// [`status`](Self::status) and [`is_crashed`](Self::is_crashed) read an atomic.
/// Call these per frame.
///
/// **Fire-and-forget.** [`ParameterCalls::set_parameter_value`] stores the write in
/// the parameter's slot and returns without waiting; the plugin's next block
/// applies it, and a newer write to the same parameter replaces one no block
/// has taken. A knob turn must never stall a UI, so it has no reply to wait
/// for: the only failure is a parameter the plugin does not declare.
/// [`set_automation_mode`](Self::set_automation_mode) does not wait either; it
/// answers at once whether the push was accepted.
///
/// **Questions.** [`parameter_text`](Self::parameter_text),
/// [`parameter_value_from_text`](Self::parameter_value_from_text),
/// [`parameter_plain`](Self::parameter_plain) and
/// [`parameter_normalized`](Self::parameter_normalized) queue the question and
/// return an [`Answer`], a future that resolves when the plugin replies: a
/// plugin in a plugin server at its reply or at the five-second query deadline,
/// one in this process at the main thread's next tick (at once when the call is
/// made on it), the first tick included, so a question asked before any tick
/// waits for it. Nothing here bounds that wait in process; the session does, by
/// the same deadline (`tutti-session`'s `ParamAnswer`).
///
/// **Blocking round-trips.** [`AnyThread::save_state`],
/// [`load_state`](Self::load_state), [`presets`](Self::presets),
/// [`load_preset`](Self::load_preset), [`current_preset`](Self::current_preset)
/// and [`AnyThread::set_render_mode`] wait for the reply, and so does the
/// parameter catalog until its calls are retyped. An out-of-process plugin's
/// answer is bounded by five seconds for the parameter and preset calls and ten
/// for state, a wedged plugin spending the whole timeout before returning
/// `None`. An in-process plugin answers at once on the main thread; off it the
/// call waits up to two seconds for the main thread's next tick, and answers
/// "unavailable" at once when no tick has ever run.
///
/// The last group is why this type is `Send + Sync + Clone`: clone the handle
/// into whatever the host already uses for off-thread work and call it there.
/// With a task pool that is one line —
/// `pool.spawn(async move { handle.save_state(StateUse::Project) })` — polled next
/// frame.
///
/// The blocking group is deliberately **not** `async` and returns no futures.
/// That would put an executor choice inside a library that needs none, and would
/// not save a host any work: the reply arrives on a channel, so a future
/// would have to be driven by *something* — which is the same something that
/// can run the blocking call directly.
#[derive(Clone)]
pub struct PluginHandle {
    any_thread: Arc<dyn AnyThread>,
    hosting: Hosting,
    health: Arc<dyn Health>,
    control: Option<Arc<dyn MainThreadControl>>,
    descriptor: PluginDescriptor,
    loaded: PluginWiring,
    param_sink: ParameterChangeSink,
    refresh_sink: RefreshSink,
    invalidate_sink: InvalidateSink,
    transport_sink: TransportSink,
    /// The controller map the node translates by, when this handle's plugin has a
    /// node over it.
    midi_map: Option<MidiMapSlot>,
    server_pid: Option<u32>,
    /// Whether an editor this handle opened is open: shared by every clone, set
    /// by a successful open and cleared by `close_editor`.
    editor_open: Arc<AtomicBool>,
    /// The plugin instance this handle reaches: made with the handle, shared by
    /// every clone.
    instance: Arc<()>,
}

impl std::fmt::Debug for PluginHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHandle")
            .field("descriptor", &self.descriptor)
            .field("loaded", &self.loaded)
            .field("param_sink", &self.param_sink)
            .field("refresh_sink", &self.refresh_sink)
            .field("invalidate_sink", &self.invalidate_sink)
            .field("transport_sink", &self.transport_sink)
            .field("server_pid", &self.server_pid)
            .finish_non_exhaustive()
    }
}

impl PluginHandle {
    /// A handle over a plugin in this process. `backend` is the plugin's
    /// [`AnyThread`], [`Health`] and parameter calls ([`InProcessParams`]; one
    /// object serves all three). `control` is how the main-thread calls reach the
    /// plugin; `None` is a handle with no such route (no editor, no presets, no
    /// state restore), as a test double has.
    pub fn in_process<B: AnyThread + Health + InProcessParams + 'static>(
        backend: Arc<B>,
        control: Option<Arc<dyn MainThreadControl>>,
        descriptor: PluginDescriptor,
        loaded: PluginWiring,
        param_sink: ParameterChangeSink,
    ) -> Self {
        let hosting = Hosting::InProcess(backend.clone());
        Self::over(backend, hosting, control, descriptor, loaded, param_sink)
    }

    /// A handle over the client of a plugin in a plugin-server process, which
    /// adds its refresh sink and server pid below. `backend` is the client's
    /// [`AnyThread`] and [`Health`], `params` its parameter calls, and `control`
    /// the main-thread route. `backend` and `params` are two objects because the
    /// served backend announces a render mode through the plugin's lifecycle,
    /// which the bridge's own parameter calls do not.
    pub fn out_of_process<B: AnyThread + Health + 'static>(
        backend: Arc<B>,
        params: Arc<dyn OutOfProcessParams>,
        control: Option<Arc<dyn MainThreadControl>>,
        descriptor: PluginDescriptor,
        loaded: PluginWiring,
        param_sink: ParameterChangeSink,
    ) -> Self {
        let hosting = Hosting::OutOfProcess(params);
        Self::over(backend, hosting, control, descriptor, loaded, param_sink)
    }

    fn over<B: AnyThread + Health + 'static>(
        backend: Arc<B>,
        hosting: Hosting,
        control: Option<Arc<dyn MainThreadControl>>,
        descriptor: PluginDescriptor,
        loaded: PluginWiring,
        param_sink: ParameterChangeSink,
    ) -> Self {
        Self {
            any_thread: backend.clone(),
            hosting,
            health: backend,
            control,
            descriptor,
            loaded,
            param_sink,
            // The default sinks: an in-process backend emits no refresh signal,
            // and raises invalidations through `invalidate_sink`.
            refresh_sink: RefreshSink::default(),
            invalidate_sink: InvalidateSink::default(),
            transport_sink: TransportSink::default(),
            // No subprocess to name unless `with_server_pid` says so.
            midi_map: None,
            server_pid: None,
            editor_open: Arc::new(AtomicBool::new(false)),
            instance: Arc::new(()),
        }
    }

    /// This handle with `sink` as the one `subscribe` hears: how
    /// an in-process backend that re-reads its plugin raises
    /// [`PluginInvalidation`]s.
    ///
    /// Public for `tutti-plugin`'s out-of-process-plugin handle, which also hears invalidations over its wire.
    pub fn invalidate_sink(mut self, sink: InvalidateSink) -> Self {
        self.invalidate_sink = sink;
        self
    }

    /// This handle with `sink` as the one `subscribe` hears: how a backend
    /// delivers the plugin's [`TransportRequest`]s.
    ///
    /// Public for `tutti-plugin`'s out-of-process-plugin handle, which hears them over its wire.
    pub fn transport_sink(mut self, sink: TransportSink) -> Self {
        self.transport_sink = sink;
        self
    }

    /// This handle with `sink` as the one `subscribe` hears: how a
    /// backend whose plugin raises cosmetic refreshes (the out-of-process
    /// client, over its wire) delivers [`PluginRefresh`]es.
    ///
    /// Public for `tutti-plugin`'s out-of-process-plugin handle, which hears refreshes over its wire.
    pub fn refresh_sink(mut self, sink: RefreshSink) -> Self {
        self.refresh_sink = sink;
        self
    }

    /// This handle with `slot` as the controller map
    /// [`set_app_midi_map`](Self::set_app_midi_map) publishes the app's entries to: the
    /// node's ([`InProcessClient::midi_map`](crate::InProcessClient::midi_map)).
    ///
    /// Public for `tutti-plugin`'s out-of-process-plugin handle, whose node is built apart.
    pub fn midi_map(mut self, slot: MidiMapSlot) -> Self {
        self.midi_map = Some(slot);
        self
    }

    /// This handle with `pid` as the plugin server's process id
    /// ([`server_pid`](Self::server_pid)): for a backend that hosts the plugin
    /// in a process of its own.
    ///
    /// Public for `tutti-plugin`'s out-of-process-plugin handle, the only one with a subprocess to name.
    pub fn with_server_pid(mut self, pid: u32) -> Self {
        self.server_pid = Some(pid);
        self
    }

    // ---- Accessors ---------------------------------------------------------

    /// Serializes the plugin's state for `state_use` ([`AnyThread::save_state`]),
    /// with the host's writes no block has applied beside the bytes.
    ///
    /// # Errors
    ///
    /// The [`StateError`] of [`AnyThread::save_state`].
    pub fn save_state(&self, state_use: StateUse) -> Result<PluginState, StateError> {
        self.any_thread.save_state(state_use)
    }

    /// Serializes the plugin's state for `state_use` on the main thread
    /// ([`Control::save_state`]): an out-of-process plugin's round trip runs on this
    /// thread, an in-process plugin's is a direct call. It never waits for
    /// another thread or for a block: the host's writes no block has applied are
    /// stated beside the bytes ([`PluginState`]), read before them.
    ///
    /// # Errors
    ///
    /// [`StateError::NoStateRoute`] when this handle carries no main-thread
    /// route; [`StateError::PluginCrashed`] when the plugin is lost; otherwise
    /// the plugin's own failure.
    pub fn save_state_on(
        &self,
        main: MainThreadMarker,
        state_use: StateUse,
    ) -> Result<PluginState, StateError> {
        let Some(control) = self.control.as_deref() else {
            return Err(StateError::NoStateRoute);
        };
        let host = control.pending();
        let Some(held) = lent_writes(control, |c| c.pending()) else {
            return Err(StateError::PluginCrashed);
        };
        let pending = tutti_plugin_types::overlay_writes(held, host);
        match lent(control, |c| {
            c.save_state(main, state_use)
                .map(|bytes| PluginState { bytes, pending })
        }) {
            Some(Ok(state)) => Ok(state),
            Some(Err(error)) => Err(error.into()),
            None => Err(StateError::PluginCrashed),
        }
    }

    /// Tells the plugin whether it renders offline and returns whether it
    /// accepted the mode ([`AnyThread::set_render_mode`]).
    pub fn announce_render_mode(&self, mode: RenderMode) -> bool {
        self.any_thread.set_render_mode(mode)
    }

    /// The static parameter catalog (id, name, range, flags)
    /// ([`ParameterCalls::parameter_descriptors`]): the raw door, which a host
    /// reads through [`PluginParamValues`](crate::PluginParamValues).
    pub(crate) fn parameter_descriptors(&self) -> Answer<Option<Vec<ParameterInfo>>> {
        self.hosting.calls().parameter_descriptors()
    }

    /// The plugin's value for one parameter, with the host's newest write to it
    /// that no block has applied beside it ([`ParameterCalls::parameter_value`]).
    pub(crate) fn parameter_value(&self, id: ParamId) -> Answer<Option<PluginValue>> {
        self.hosting.calls().parameter_value(id)
    }

    /// Sends one parameter value to the plugin ([`ParameterCalls::set_parameter_value`]);
    /// updates no mirror and raises no notice.
    ///
    /// # Errors
    ///
    /// [`ParamWriteError`] when the plugin did not declare `id`, is lost, or
    /// gave no parameter list to check it against
    /// ([`ParameterCalls::set_parameter_value`]).
    pub fn send_parameter(&self, id: ParamId, value: Normalized) -> Result<(), ParamWriteError> {
        self.hosting.calls().set_parameter_value(id, value)
    }

    /// One step of a host gesture toward the plugin ([`ParameterCalls::edit`]), on a
    /// parameter of `role`: the plugin hears it, in order, on its main thread.
    /// Any thread, never waits; [`EditOutcome::NotDefined`] where the format
    /// defines no host gesture for such a parameter.
    pub fn edit(&self, edit: ParamEdit, role: ParamRole) -> EditOutcome {
        self.hosting.calls().edit(edit, role)
    }

    /// The plugin's display string for `value` ([`ParameterCalls::parameter_text`]),
    /// answered when the plugin replies: the call queues the question and returns.
    pub fn parameter_text(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<String, ParamAskError>> {
        self.hosting.calls().parameter_text(id, value)
    }

    /// The value the plugin reads in `text` ([`ParameterCalls::parameter_value_from_text`]),
    /// answered as [`parameter_text`](Self::parameter_text) is.
    pub fn parameter_value_from_text(
        &self,
        id: ParamId,
        text: &str,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        self.hosting.calls().parameter_value_from_text(id, text)
    }

    /// The plain value `value` stands for ([`ParameterCalls::parameter_plain`]),
    /// answered as [`parameter_text`](Self::parameter_text) is.
    pub fn parameter_plain(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<f64, ParamAskError>> {
        self.hosting.calls().parameter_plain(id, value)
    }

    /// The normalized value `plain` stands for ([`ParameterCalls::parameter_normalized`]),
    /// answered as [`parameter_text`](Self::parameter_text) is.
    pub fn parameter_normalized(
        &self,
        id: ParamId,
        plain: f64,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        self.hosting.calls().parameter_normalized(id, plain)
    }

    /// Returns what this plugin's preset surface can do, combining the preset
    /// route and the two preset capability bits.
    ///
    /// Match on it to decide what to render:
    ///
    /// ```no_run
    /// # use tutti_plugin_host::PluginHandle;
    /// # use tutti_plugin_types::PresetSupport;
    /// # fn ex(handle: &PluginHandle) {
    /// match handle.preset_support() {
    ///     // Browser; clicking loads.
    ///     PresetSupport::Full => {}
    ///     // File picker, not an empty browser — CLAP enumerates nothing.
    ///     PresetSupport::LoadByPath => {}
    ///     // Read-only list.
    ///     PresetSupport::ListOnly => {}
    ///     // Hide it.
    ///     PresetSupport::None => {}
    /// }
    /// # }
    /// ```
    ///
    /// Derived from the capability report rather than from the preset list,
    /// because an empty list is ambiguous on its own: a plugin that declined
    /// and one this host never asked both list nothing, and only the first
    /// should hide the browser.
    pub fn preset_support(&self) -> PresetSupport {
        if self.control.is_none() {
            // No route at all: the plugin was never asked anything, whatever
            // its own features say.
            return PresetSupport::None;
        }
        let report =
            tutti_plugin_types::FeatureReport::new(self.loaded.probed, self.loaded.features);
        PresetSupport::from_report(&report)
    }

    // ---- Meta -------------------------------------------------------------

    /// Returns whether the plugin is still answering, and why not if it is not.
    ///
    /// Unlike [`is_crashed`](Self::is_crashed), this carries the reason. The
    /// cause is latched where the crash is noticed, so this answers even for a
    /// plugin that died before the host installed a listener — the connect-
    /// and handshake-failure cases, which are the common ones for a bad
    /// install.
    ///
    /// **Two variants, not three.** There is deliberately no `Failing` here.
    /// A peer that answers a control call with a well-formed reply of the wrong
    /// kind leaves this reporting [`Alive`](PluginStatus::Alive) while the call
    /// returns `None`, and that mode has no detection site to latch from — it
    /// is only visible by counting failed calls, which is a policy (how many,
    /// how fast) belonging to the host rather than to the engine. Pair this
    /// with your own debounce if you need one; do not read `Alive` as "healthy".
    ///
    /// For prompt notice rather than polling, subscribe with
    /// [`subscribe`](Self::subscribe) and match
    /// [`PluginInvalidation::Crashed`].
    pub fn status(&self) -> PluginStatus {
        match self.health.crash_cause() {
            Some(cause) => PluginStatus::Dead { cause },
            // A backend that reports the flag without a cause still reports
            // death — `crash_cause` is defaulted for backends that cannot say
            // why, and losing the death because the reason is missing would be
            // the worse failure.
            None if self.health.is_crashed() => PluginStatus::Dead {
                cause: PluginFailure::Unreported,
            },
            None => match self.health.rate_refusal() {
                Some(refusal) => PluginStatus::RateRefused(refusal),
                None => PluginStatus::Alive,
            },
        }
    }

    /// Returns `true` if the plugin has an editor, as the plugin answered when
    /// it loaded ([`Features::EDITOR`], read once on the main thread).
    ///
    /// Cheap enough to call per frame when deciding whether to offer a
    /// window.
    #[must_use]
    pub fn has_editor(&self) -> bool {
        self.loaded.features.contains(Features::EDITOR)
    }

    /// Returns the plugin's catalog identity (id, name, vendor, version, class,
    /// editor).
    pub fn descriptor(&self) -> &PluginDescriptor {
        &self.descriptor
    }

    /// Returns what the plugin reported at load: per-bus channel widths,
    /// latency, `f64` support and capability bits.
    pub fn loaded(&self) -> &PluginWiring {
        &self.loaded
    }

    /// Returns the OS process id of the `plugin-server` hosting this plugin, or
    /// `None` for an in-process plugin.
    ///
    /// Fixed at load, so free to call. The subprocess lives until the last
    /// handle *and* the graph's node have both dropped, and it is then
    /// killed and reaped synchronously. So once they have all dropped, this id
    /// names no child of this process. A caller that probes it after that
    /// point is asking whether the subprocess was reaped, not what it is doing.
    pub fn server_pid(&self) -> Option<u32> {
        self.server_pid
    }

    /// Returns what is known about this plugin's channel placement.
    ///
    /// The one call a caller makes before deciding whether to speak in speaker
    /// names or channel numbers:
    ///
    /// ```no_run
    /// # use tutti_plugin_host::PluginHandle;
    /// # use tutti_plugin_types::LayoutSupport;
    /// # fn ex(handle: &PluginHandle) {
    /// match handle.layout_support() {
    ///     // Name every channel's speaker.
    ///     LayoutSupport::Full => {}
    ///     // Per bus: name what answered, number the rest. Do not assume the
    ///     // gaps are stereo.
    ///     LayoutSupport::Partial => {}
    ///     // Channel numbers only.
    ///     LayoutSupport::None => {}
    /// }
    /// # }
    /// ```
    ///
    /// **Reporting only.** No variant means a layout can be *changed*: the host
    /// has no call that proposes a layout to a plugin. See [`LayoutSupport`].
    pub fn layout_support(&self) -> LayoutSupport {
        LayoutSupport::of(&self.loaded)
    }

    /// Returns the plugin's input buses, in bus order: each one's width, its
    /// [`placement`](PluginBus::placement) when it reported one, and its
    /// [`role`](PluginBus::role).
    ///
    /// The per-bus data [`layout_support`](Self::layout_support) summarises,
    /// so a caller that got [`LayoutSupport::Partial`] reads here which buses
    /// answered.
    pub fn input_buses(&self) -> &[PluginBus] {
        &self.loaded.inputs
    }

    /// Returns the plugin's output buses. See
    /// [`input_buses`](Self::input_buses).
    pub fn output_buses(&self) -> &[PluginBus] {
        &self.loaded.outputs
    }

    /// Returns the plugin's display name, as its descriptor reports it.
    pub fn name(&self) -> &str {
        &self.descriptor.name
    }

    /// Returns `true` if the plugin has died. See [`status`](Self::status) for
    /// the reason and [`PluginStatus::Dead`] for what is recoverable.
    #[must_use]
    pub fn is_crashed(&self) -> bool {
        self.health.is_crashed()
    }

    /// Blocks the audio path abandoned and replies it took. See
    /// [`Health::block_counts`]. Atomic reads.
    #[must_use]
    pub fn block_counts(&self) -> PipelineCounts {
        self.health.block_counts()
    }

    /// Host parameter writes the plugin did not take. See
    /// [`Health::refused_edits`].
    #[must_use]
    pub fn refused_edits(&self) -> u64 {
        self.health.refused_edits()
    }

    /// Ends the plugin's server process. The bridge then latches `cause`
    /// (unless it died of something else first), so [`status`](Self::status)
    /// turns [`Dead`](PluginStatus::Dead) as for any crash. Nothing for an
    /// in-process plugin. Not for the audio thread.
    pub fn terminate(&self, reason: TerminationReason) {
        self.health.terminate(reason);
    }

    /// How many parameter-change events the plugin sent that the host lost,
    /// over the plugin's life. Monotonic; the plugin's
    /// [`tutti_plugin_types::EditPasses::dropped_reported_edits`]. A dropped event costs a
    /// stale readout, not audio, and the subprocess backend follows each drop
    /// with an [`subscribe`](Self::subscribe) of
    /// [`PluginRefresh::ParamValues`] so a host that re-reads loses nothing.
    pub fn dropped_parameter_events(&self) -> u64 {
        self.control
            .as_deref()
            .and_then(|control| lent_edit_passes(control, |c| c.dropped_reported_edits()))
            .unwrap_or(0)
    }

    /// How many callbacks the plugin made from a thread its format's rules
    /// forbid, which the host refused, over the plugin's life; the plugin's
    /// [`Control::refused_off_thread_calls`]. A served plugin's is the
    /// server's, as it last told. Not for the audio thread.
    pub fn refused_off_thread_calls(&self) -> tutti_units::Calls {
        self.control
            .as_deref()
            .and_then(|control| lent(control, |c| c.refused_off_thread_calls()))
            .unwrap_or(tutti_units::Calls::ZERO)
    }

    /// How many calls of the plugin into a host callback panicked, over the
    /// plugin's life; the plugin's [`Control::panicked_callbacks`]. A served
    /// plugin's is the server's, as it last told. Not for the audio thread.
    pub fn panicked_callbacks(&self) -> tutti_units::Calls {
        self.control
            .as_deref()
            .and_then(|control| lent(control, |c| c.panicked_callbacks()))
            .unwrap_or(tutti_units::Calls::ZERO)
    }

    /// How many of the plugin's own log lines were lost before the node could
    /// log them, over the plugin's life: the plugin's
    /// [`Control::log_lines_lost`]. There are two counted losses of a line.
    /// This one is the plugin's side: a full queue between the plugin and its
    /// block, a line the host could not take, a line logged where the host
    /// only counts. The other is the graph's: a node call has four record
    /// slots, shared with the node's causes, and a line past them is counted
    /// in the executor's log loss (`Io::log_line`), which routinely happens
    /// in a block cut into pieces that each carry lines. Not for the audio
    /// thread.
    pub fn log_lines_lost(&self) -> tutti_units::Losses {
        self.control
            .as_deref()
            .and_then(|control| lent(control, |c| c.log_lines_lost()))
            .unwrap_or(tutti_units::Losses::NONE)
    }

    // ---- State and presets (main thread) ----------------------------------

    /// Restores a blob produced by [`AnyThread::save_state`].
    ///
    /// `Pending` while a node is draining the host's parameter writes (it holds
    /// them for the length of one drain): the load makes the writes before it
    /// stale and holds the ones made during it, so none straddles it. Ask again.
    ///
    /// # Errors
    ///
    /// A [`StateError`] if the state was not applied. A plugin declining a
    /// chunk ([`StateError::Rejected`]) is routine: it happens when a state
    /// saved by an older build is loaded into a newer one, when a file is
    /// truncated, or when a chunk from a different plugin is fed in. Report it
    /// to the user rather than leaving the plugin silently at defaults.
    /// [`StateError::NoStateRoute`] when this handle carries no main-thread
    /// route.
    pub fn load_state(
        &self,
        main: MainThreadMarker,
        data: &[u8],
    ) -> std::task::Poll<Result<(), StateError>> {
        use std::task::Poll;
        let Some(control) = self.control.as_deref() else {
            return Poll::Ready(Err(StateError::NoStateRoute));
        };
        lent_restoring(control, |c| {
            c.load_state(main, data, tutti_plugin_types::StateUse::Project)
        })
        .map(|loaded| match loaded {
            Some(Ok(())) => Ok(()),
            Some(Err(error)) => Err(error.into()),
            None => Err(StateError::PluginCrashed),
        })
    }

    /// Every preset the plugin advertises, in its own order.
    ///
    /// An empty list is a format that cannot enumerate (CLAP) as much as a
    /// plugin with none; [`preset_support`](Self::preset_support) tells them
    /// apart.
    ///
    /// # Errors
    ///
    /// [`PresetError::Unsupported`] when this handle carries no route to
    /// presets; [`PresetError::Lost`] when the plugin is gone.
    pub fn presets(&self, main: MainThreadMarker) -> Result<Vec<PluginPreset>, PresetError> {
        let control = self.control.as_deref().ok_or(PresetError::Unsupported)?;
        lent(control, |c| c.presets(main)).ok_or(PresetError::Lost)
    }

    /// Asks the plugin to load a preset, by an id [`presets`](Self::presets)
    /// produced (or, for CLAP, a path id).
    ///
    /// # Errors
    ///
    /// What the plugin's [`tutti_plugin_types::Writes::load_preset`] answered, or
    /// [`PresetError::Unsupported`] when this handle carries no route to
    /// presets and [`PresetError::Lost`] when the plugin is gone. On any error
    /// leave the UI selection where it was.
    pub fn load_preset(
        &self,
        main: MainThreadMarker,
        id: &PresetId,
    ) -> std::task::Poll<Result<(), PresetError>> {
        use std::task::Poll;
        let Some(control) = self.control.as_deref() else {
            return Poll::Ready(Err(PresetError::Unsupported));
        };
        lent_restoring(control, |c| c.load_preset(main, id))
            .map(|loaded| loaded.unwrap_or(Err(PresetError::Lost)))
    }

    /// The preset the plugin considers current, when it will say. `None` means
    /// the format has no query for it, the plugin declined, or this handle has
    /// no route — never "the first one". See [`PresetId`].
    pub fn current_preset(&self, main: MainThreadMarker) -> Option<PresetId> {
        lent(self.control.as_deref()?, |c| c.current_preset(main))?
    }

    // ---- Editor convenience (ergonomic wrappers over the editor slot) ------

    /// Embeds the plugin's editor into `parent` and returns the size the editor
    /// asked for, with whether the editor instance was brought in step with the
    /// plugin's state ([`EditorOpened::mirrored`]): an editor that could not be
    /// mirrored still opens, showing the plugin at its defaults.
    ///
    /// `parent` is [`WindowHandle::from_window`] of a winit window or a
    /// wgpu surface. `scale` is that window's backing-store scale
    /// (`winit::Window::scale_factor`): a
    /// window handle carries none, and a plugin on Windows or X11 cannot
    /// read it itself. Call on the main thread. A session's host opens an
    /// editor through `tutti_session::Editor::open`, which this serves.
    ///
    /// # Errors
    ///
    /// Returns [`EditorError::GuiNotSupported`] when this handle has no editor
    /// route, and otherwise any error of
    /// [`EditorWindow::open_editor`](tutti_plugin_types::EditorWindow::open_editor).
    pub fn open_editor(
        &self,
        main: MainThreadMarker,
        parent: WindowHandle,
        scale: ContentScale,
    ) -> Result<EditorOpened<Size>, EditorError> {
        let control = self.editor_route()?;
        let opened = Self::editor_call(control, |c| c.open_editor(main, parent, scale))?;
        self.editor_open.store(true, Ordering::Relaxed);
        Ok(opened)
    }

    /// Opens the editor as a floating window the plugin owns, with whether the
    /// editor instance was brought in step with the plugin's state, as
    /// [`open_editor`](Self::open_editor) says.
    ///
    /// For a plugin whose [`Features::EDITOR_FLOATING`](tutti_plugin_types::Features)
    /// bit is set — CLAP plugins that cannot embed. Takes no parent and returns
    /// no size: the window is the plugin's, so the host neither supplies nor
    /// lays it out. Close it with the same
    /// [`close_editor`](Self::close_editor) an embedded editor uses.
    ///
    /// # Errors
    ///
    /// Returns [`EditorError::GuiNotSupported`] when this handle has no editor
    /// route, and otherwise any error of
    /// [`EditorWindow::open_floating_editor`](tutti_plugin_types::EditorWindow::open_floating_editor),
    /// such as a format without floating editors.
    pub fn open_floating_editor(
        &self,
        main: MainThreadMarker,
    ) -> Result<EditorOpened<()>, EditorError> {
        let control = self.editor_route()?;
        let opened = Self::editor_call(control, |c| c.open_floating_editor(main))?;
        self.editor_open.store(true, Ordering::Relaxed);
        Ok(opened)
    }

    /// Which plugin instance this handle reaches ([`InstanceId`]): the same for
    /// a clone of it, and another for any handle made by loading a plugin
    /// again.
    #[must_use]
    pub fn instance(&self) -> InstanceId {
        InstanceId(Arc::downgrade(&self.instance))
    }

    /// Whether an editor opened through this handle (or a clone of it) is open:
    /// what a session's update services.
    #[must_use]
    pub fn is_editor_open(&self) -> bool {
        self.editor_open.load(Ordering::Relaxed)
    }

    /// Tells the open editor its window's backing-store scale changed.
    ///
    /// # Errors
    ///
    /// [`EditorError::GuiNotSupported`] when this handle has no editor route,
    /// [`EditorError::ScaleUnsupported`] for a format that takes the scale only
    /// at open or has the OS scale the window, and otherwise any error of
    /// [`EditorWindow::set_editor_scale`](tutti_plugin_types::EditorWindow::set_editor_scale).
    pub fn set_editor_scale(
        &self,
        main: MainThreadMarker,
        scale: ContentScale,
    ) -> Result<(), EditorError> {
        let control = self.editor_route()?;
        Self::editor_call(control, |c| c.set_editor_scale(main, scale))
    }

    /// Forwards a key to the open editor and reports whether it used it.
    ///
    /// # Errors
    ///
    /// [`EditorError::GuiNotSupported`] when this handle has no editor route,
    /// [`EditorError::KeysUnsupported`] for a format that takes no keys in its editor, and
    /// otherwise any error of
    /// [`EditorWindow::editor_key`](tutti_plugin_types::EditorWindow::editor_key).
    pub fn editor_key(
        &self,
        main: MainThreadMarker,
        event: KeyEvent,
    ) -> Result<KeyUse, EditorError> {
        let control = self.editor_route()?;
        Self::editor_call(control, |c| c.editor_key(main, event))
    }

    /// Closes the editor, if one is open.
    ///
    /// A no-op without an editor route, so a caller tearing a window down need
    /// not first ask whether there was one. Returns `&Self` for chaining with
    /// the other editor calls.
    pub fn close_editor(&self, main: MainThreadMarker) -> &Self {
        self.editor_open.store(false, Ordering::Relaxed);
        if let Some(control) = self.control.as_deref() {
            let _ = lent(control, |c| c.close_editor(main));
        }
        self
    }

    /// Services the editor; call periodically (about 30 Hz) while it is open.
    ///
    /// First the plugin's own event sources, without waiting: the descriptors
    /// and timers it asked the host to run (CLAP's `posix-fd-support` and
    /// `timer-support`, VST3's `Linux::IRunLoop`) are looked at and what is
    /// ready is handed back ([`MainThreadControl::service_wakeups`]); then the
    /// format's idle tick and the pump of what the plugin asked of the host.
    /// A host that waits in a loop of its own gives the plugin's
    /// [`wakeups`](tutti_plugin_types::EditorWindow::wakeups) to its wait
    /// instead, as the plugin server does.
    ///
    /// Like [`close_editor`](Self::close_editor), a no-op without an editor:
    /// this is driven from a per-frame system that should not branch on a
    /// capability that cannot change after load.
    pub fn editor_idle(&self, main: MainThreadMarker) -> &Self {
        if let Some(control) = self.control.as_deref() {
            control.service_wakeups(main);
            control.editor_idle(main);
        }
        self
    }

    /// Asks the plugin to resize its editor and returns the size it applied,
    /// which may be snapped or clamped.
    ///
    /// # Errors
    ///
    /// Returns [`EditorError::GuiNotSupported`] when this handle has no editor
    /// route, and otherwise any error of
    /// [`EditorWindow::set_editor_size`](tutti_plugin_types::EditorWindow::set_editor_size),
    /// such as an editor that cannot be resized.
    pub fn set_editor_size(
        &self,
        main: MainThreadMarker,
        requested: Size,
    ) -> Result<Size, EditorError> {
        let control = self.editor_route()?;
        Self::editor_call(control, |c| c.set_editor_size(main, requested))
    }

    /// What this editor supports: resizing, DPI scaling and the rest.
    /// [`EditorCapabilities::default`] when this handle has no editor route.
    pub fn editor_capabilities(&self, main: MainThreadMarker) -> EditorCapabilities {
        self.control
            .as_deref()
            .and_then(|control| lent(control, |c| c.editor_capabilities(main)))
            .unwrap_or_default()
    }

    /// The editor route, or the refusal of a handle with none.
    fn editor_route(&self) -> Result<&dyn MainThreadControl, EditorError> {
        self.control
            .as_deref()
            .ok_or_else(|| EditorError::GuiNotSupported {
                format: self.descriptor.class.format_name().to_string(),
            })
    }

    /// An editor call on the lent control, its failure as the editor's.
    fn editor_call<R>(
        control: &dyn MainThreadControl,
        f: impl FnOnce(&mut dyn Control) -> tutti_plugin_types::PluginResult<R>,
    ) -> Result<R, EditorError> {
        lent(control, f)
            .unwrap_or_else(|| Err(PluginError::Editor(EditorError::PluginCrashed)))
            .map_err(editor_error)
    }

    /// Returns the size the *plugin* has asked its window to become, if it
    /// asked since the last poll.
    ///
    /// Call it beside [`editor_idle`](Self::editor_idle) on the host's frame
    /// loop.
    ///
    /// The other half of the conversation [`set_editor_size`](Self::set_editor_size)
    /// starts: that one is the host resizing the plugin, this one is the plugin
    /// asking the host to resize the window it lives in. A plugin with a
    /// zoom control or a collapsible panel drives its own size this way, and a
    /// host that never polls leaves the editor clipped inside a window that
    /// does not match it.
    ///
    /// [`None`] rather than a `Result`, unlike its sibling: "no editor" and "the
    /// plugin has not asked" are the same answer to a poll — nothing to do —
    /// whereas `set_editor_size` is a request that deserves to be told it went
    /// nowhere.
    pub fn poll_editor_resize_request(&self, main: MainThreadMarker) -> Option<Size> {
        lent(self.control.as_deref()?, |c| {
            c.poll_editor_resize_request(main)
        })?
    }

    // ---- Automation-state convenience --------------------------------------

    /// Writes the plugin's own bypass, `true` bypassed and `false` processing.
    ///
    /// **The node's mode owns the plugin's bypass.** A node whose plugin has one
    /// ([`PluginWiring::own_bypass`], claimed only where the host can read it
    /// back) declares [`Shape::own_bypass`](tutti_graph::Shape::own_bypass),
    /// so the executor leaves it running in
    /// [`NodeMode::Bypassed`](tutti_graph::NodeMode::Bypassed): the session
    /// writes the bypass when the mode changes and compares it every tick. A
    /// plugin without one is [`NoOwnBypass`](BypassWrite::NoOwnBypass) and the
    /// executor's bypass serves it. A write is fire-and-forget:
    /// [`Sent`](BypassWrite::Sent) is not applied, and
    /// [`Lost`](BypassWrite::Lost) did not reach the plugin. An in-process
    /// plugin's bypass is written and read on the main thread only, so one is
    /// kept only by a session ticked on it; off the main thread the write is
    /// `Lost` and the read `None`, without waiting.
    pub fn set_bypassed(&self, bypassed: bool) -> BypassWrite {
        match (self.loaded.own_bypass, &self.hosting) {
            (None, _) => BypassWrite::NoOwnBypass,
            (Some(OwnBypass::Parameter(id)), _) => {
                BypassWrite::of_write(self.send_parameter(id, bypass_value(bypassed)))
            }
            (Some(OwnBypass::Property), Hosting::InProcess(plugin)) => {
                plugin.set_property_bypass(bypassed)
            }
            // A served plugin does not claim a property bypass.
            (Some(OwnBypass::Property), Hosting::OutOfProcess(_)) => BypassWrite::Lost,
        }
    }

    /// Whether the plugin's own bypass is on now, read from the plugin: `None`
    /// when it has none or did not answer, or the instance is busy (an
    /// in-process read never waits for it). An out-of-process plugin reads
    /// `None`: the handle holds no mirror, so its bypass is read from the
    /// session's [`PluginParamValues`](crate::PluginParamValues) instead.
    #[must_use]
    pub fn bypassed(&self) -> Option<bool> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.bypassed(self.loaded.own_bypass?),
            Hosting::OutOfProcess(_) => None,
        }
    }

    /// Announces the host's [`AutomationMode`] to the plugin so its editor can
    /// update UI feedback.
    ///
    /// # Errors
    ///
    /// [`AutomationModeError::Unsupported`] when the plugin carries no
    /// automation-state channel, and otherwise any error of
    /// [`AnyThread::set_automation_mode`].
    pub fn set_automation_mode(&self, mode: AutomationMode) -> Result<(), AutomationModeError> {
        self.any_thread.set_automation_mode(mode)
    }

    /// Tells the plugin what the host says of the track it sits on (its name,
    /// colour and width). The plugin is told when it differs from the last
    /// call.
    ///
    /// # Errors
    ///
    /// [`PushError::Disconnected`] when the handle has no route to the plugin or
    /// the plugin is lost, [`PushError::Full`] when an out-of-process plugin's
    /// queue was full. A format with no place for it takes it and drops it, which
    /// is `Ok`.
    pub fn set_track_info(
        &self,
        main: MainThreadMarker,
        info: &TrackInfo,
    ) -> Result<(), PushError> {
        let Some(control) = self.control.as_deref() else {
            return Err(PushError::Disconnected);
        };
        lent(control, |c| c.set_track_info(main, info)).unwrap_or(Err(PushError::Disconnected))
    }

    /// The plugin's wiring read now ([`tutti_plugin_types::Driven::wiring`]), so a table it
    /// re-declared ([`tutti_plugin_types::Driven::rebuild_midi_mapping`]) shows;
    /// [`loaded`](Self::loaded) stays the copy read at load. The load copy when the
    /// handle has no route to the plugin.
    pub fn wiring(&self, main: MainThreadMarker) -> PluginWiring {
        let Some(control) = self.control.as_deref() else {
            return self.loaded.clone();
        };
        lent(control, |c| c.wiring(main)).unwrap_or_else(|| self.loaded.clone())
    }

    /// Hands the plugin the app's controller entries, replacing the last set,
    /// and says who applies them ([`Control::set_app_midi_map`]). On
    /// [`Host`](MidiMapApplied::Host) the node translates them with the plugin's
    /// declared table, from its next block. A handle with no route to the plugin
    /// answers `Host` and translates nothing.
    pub fn set_app_midi_map(
        &self,
        main: MainThreadMarker,
        app: &[MidiAssignment],
    ) -> MidiMapApplied {
        let ask = |app: &[MidiAssignment]| match self.control.as_deref() {
            Some(control) => {
                lent(control, |c| c.set_app_midi_map(main, app)).unwrap_or(MidiMapApplied::Host)
            }
            None => MidiMapApplied::Host,
        };
        // The node translates what the plugin did not take: published for its
        // next block.
        match &self.midi_map {
            Some(slot) => slot.hand_app(app, ask),
            None => ask(app),
        }
    }

    /// Arms or disarms the plugin's own MIDI learn
    /// ([`Control::arm_plugin_midi_learn`]).
    ///
    /// # Errors
    ///
    /// The plugin's refusal, or [`Lost`](PluginLearnError::Lost) when the handle
    /// has no route to it.
    pub fn arm_plugin_midi_learn(
        &self,
        main: MainThreadMarker,
        armed: bool,
    ) -> Result<(), PluginLearnError> {
        let Some(control) = self.control.as_deref() else {
            return Err(PluginLearnError::Lost);
        };
        lent(control, |c| c.arm_plugin_midi_learn(main, armed))
            .unwrap_or(Err(PluginLearnError::Lost))
    }

    // ---- Signals (plugin -> host) -------------------------------------------

    /// Calls `f` with everything the plugin reports (a [`PluginSignal`]) until the
    /// returned [`Subscription`] drops. Any number of subscribers may hear one
    /// plugin; nothing is replaced and nothing is cleared.
    ///
    /// `f` runs on the thread that heard the plugin: the bridge thread for a
    /// out-of-process plugin, the GUI thread (during the editor's service) for an
    /// in-process one. Move heavy work elsewhere before touching graph state.
    /// The session's `SessionEvent::Plugin` is built on this; a host that needs
    /// a push of its own subscribes through the session.
    pub fn subscribe<F: Fn(PluginSignal) + Send + Sync + 'static>(&self, f: F) -> Subscription {
        let f = Arc::new(f);
        let (a, b, c, d) = (f.clone(), f.clone(), f.clone(), f);
        Subscription::all([
            self.param_sink
                .subscribe(move |e| a(PluginSignal::Param(e))),
            self.refresh_sink
                .subscribe(move |e| b(PluginSignal::Refresh(e))),
            self.invalidate_sink
                .subscribe(move |e| c(PluginSignal::Invalidate(e))),
            self.transport_sink
                .subscribe(move |e| d(PluginSignal::Transport(e))),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_plugin_types::{
        BypassWrite, Driven, EditPasses, EditorWindow, ParameterInfo, PluginClass, PluginPreset,
        PresetId, RenderMode, Writes, write_bypass_parameter,
    };
    use tutti_units::Normalized;
    use tutti_units::ParamId;

    /// A test control that reaches presets. Doubles as proof the route is
    /// implementable from outside this crate's own backends: a `Control` that
    /// is `Clone` is lent as it is.
    #[derive(Clone)]
    struct FakePresets {
        listed: Vec<PluginPreset>,
        load: Result<(), PresetError>,
        /// What `set_track_info` answers.
        track: Result<(), PushError>,
    }

    impl EditorWindow for FakePresets {
        fn has_editor(&self, _main: MainThreadMarker) -> bool {
            false
        }
        fn open_editor(
            &mut self,
            _main: MainThreadMarker,
            _parent: WindowHandle,
            _scale: ContentScale,
        ) -> tutti_plugin_types::PluginResult<EditorOpened<Size>> {
            Err(PluginError::Editor(EditorError::PluginError("none".into())))
        }
        fn close_editor(&mut self, _main: MainThreadMarker) {}
        fn editor_idle(&mut self, _main: MainThreadMarker) {}

        /// The default capabilities: this surface reports no resize support.
        fn editor_capabilities(
            &mut self,
            _main: tutti_plugin_types::MainThreadMarker,
        ) -> tutti_plugin_types::EditorCapabilities {
            tutti_plugin_types::EditorCapabilities::default()
        }

        /// Not supported here.
        fn set_editor_size(
            &mut self,
            _main: tutti_plugin_types::MainThreadMarker,
            _requested: dpi::Size,
        ) -> tutti_plugin_types::PluginResult<dpi::Size> {
            Err(tutti_plugin_types::PluginError::Editor(
                tutti_plugin_types::EditorError::PluginError(
                    "set_editor_size not supported".into(),
                ),
            ))
        }

        /// Nothing asked: this surface never queues a resize request.
        fn poll_editor_resize_request(
            &mut self,
            _main: tutti_plugin_types::MainThreadMarker,
        ) -> Option<dpi::Size> {
            None
        }
    }

    impl Driven for FakePresets {
        fn render_mode_support(
            &self,
            _main: MainThreadMarker,
        ) -> tutti_plugin_types::RenderModeSupport {
            unreachable!("the preset tests never ask")
        }
        fn wiring(&self, _main: MainThreadMarker) -> PluginWiring {
            PluginWiring::default()
        }

        fn latency(&self, _main: MainThreadMarker) -> tutti_plugin_types::Samples {
            unreachable!("the preset tests never ask")
        }

        fn tail(&self, _main: MainThreadMarker) -> tutti_plugin_types::PluginTail {
            unreachable!("the preset tests never ask")
        }
    }

    impl EditPasses for FakePresets {
        fn dropped_reported_edits(&self) -> u64 {
            0
        }
    }

    impl Writes for FakePresets {
        fn set_bypassed(&mut self, main: MainThreadMarker, bypassed: bool) -> BypassWrite {
            write_bypass_parameter(&self.parameters(main), self, main, bypassed)
                .unwrap_or(BypassWrite::NoOwnBypass)
        }

        fn pending(&mut self) -> Vec<(ParamId, Normalized)> {
            Vec::new()
        }
        fn set_parameter(
            &mut self,
            _main: MainThreadMarker,
            _id: ParamId,
            _value: Normalized,
        ) -> Result<(), tutti_plugin_types::ParamWriteError> {
            Ok(())
        }
        fn load_state(
            &mut self,
            _main: MainThreadMarker,
            _bytes: &[u8],
            _: tutti_plugin_types::StateUse,
        ) -> tutti_plugin_types::PluginResult<()> {
            Ok(())
        }
        fn load_preset(
            &mut self,
            _main: MainThreadMarker,
            _id: &PresetId,
        ) -> Result<(), PresetError> {
            self.load.clone()
        }
    }

    impl Control for FakePresets {
        /// A count that never moves: The fake refuses no write at the drain.
        fn refused_edits(&self) -> tutti_rt::Tally<u64> {
            tutti_rt::tally()
        }

        fn info(&self) -> &PluginDescriptor {
            unreachable!("the preset tests never ask")
        }
        fn set_track_info(
            &mut self,
            _main: MainThreadMarker,
            _info: &TrackInfo,
        ) -> Result<(), PushError> {
            self.track
        }
        fn parameters(&self, _main: MainThreadMarker) -> Vec<ParameterInfo> {
            Vec::new()
        }
        fn parameter(&self, _main: MainThreadMarker, _id: ParamId) -> Option<Normalized> {
            None
        }
        fn parameter_plain(
            &self,
            _main: MainThreadMarker,
            _id: ParamId,
            _value: Normalized,
        ) -> Option<f64> {
            None
        }
        fn parameter_normalized(
            &self,
            _main: MainThreadMarker,
            _id: ParamId,
            _plain: f64,
        ) -> Option<Normalized> {
            None
        }
        fn save_state(
            &mut self,
            _main: MainThreadMarker,
            _: tutti_plugin_types::StateUse,
        ) -> tutti_plugin_types::PluginResult<Vec<u8>> {
            Ok(Vec::new())
        }
        fn presets(&mut self, _main: MainThreadMarker) -> Vec<PluginPreset> {
            self.listed.clone()
        }
        fn refused_off_thread_calls(&self) -> tutti_units::Calls {
            tutti_units::Calls::ZERO
        }
        fn panicked_callbacks(&self) -> tutti_units::Calls {
            tutti_units::Calls::ZERO
        }
        fn log_lines_lost(&self) -> tutti_units::Losses {
            tutti_units::Losses::NONE
        }
    }

    fn handle_with(presets: Option<FakePresets>) -> PluginHandle {
        handle_with_loaded(presets, PluginWiring::default())
    }

    fn handle_with_loaded(presets: Option<FakePresets>, loaded: PluginWiring) -> PluginHandle {
        handle_over(
            presets.map(|p| Arc::new(p) as Arc<dyn MainThreadControl>),
            loaded,
        )
    }

    /// A handle whose main-thread route is `control`.
    fn handle_over(
        control: Option<Arc<dyn MainThreadControl>>,
        loaded: PluginWiring,
    ) -> PluginHandle {
        // Only the preset route is under test; the rest of the handle is built
        // from the same fake so no subprocess is needed.
        struct Inert;
        impl tutti_plugin_types::ParameterCalls for Inert {
            tutti_plugin_types::no_parameter_rows!(
                descriptors,
                value,
                set_value,
                edit,
                plain,
                normalized,
                text,
                from_text
            );
        }

        impl tutti_plugin_types::InProcessParams for Inert {
            tutti_plugin_types::no_parameter_rows!(bypassed, property_bypass);
        }

        impl AnyThread for Inert {
            /// `NoStateRoute`: this backend hosts no plugin, so it has no
            /// state to give and must not answer with an empty one, which a
            /// caller would save as the real thing.
            fn save_state(&self, _: StateUse) -> std::result::Result<PluginState, StateError> {
                Err(StateError::NoStateRoute)
            }
            fn set_render_mode(&self, _mode: RenderMode) -> bool {
                false
            }
            fn set_automation_mode(
                &self,
                _mode: AutomationMode,
            ) -> std::result::Result<(), tutti_plugin_types::AutomationModeError> {
                Err(tutti_plugin_types::AutomationModeError::PluginDead)
            }
        }
        impl Health for Inert {
            fn is_crashed(&self) -> bool {
                false
            }
            fn crash_cause(&self) -> Option<PluginFailure> {
                None
            }
            fn rate_refusal(&self) -> Option<tutti_plugin_types::RateRefusal> {
                None
            }
            fn block_counts(&self) -> PipelineCounts {
                PipelineCounts::default()
            }
            fn refused_edits(&self) -> u64 {
                0
            }

            fn terminate(&self, _reason: TerminationReason) {}
        }

        PluginHandle::in_process(
            Arc::new(Inert),
            control,
            PluginDescriptor::new("", PluginClass::Unknown),
            loaded,
            ParameterChangeSink::default(),
        )
    }

    /// A handle with no preset route reports `None`, whatever the plugin's own
    /// features claim.
    ///
    /// The route and the capability are independent facts, and the route wins:
    /// a `PluginWiring` carrying both preset bits set means nothing if nothing
    /// carries the call. Deriving `preset_support` from the bits alone would
    /// have a UI offer a browser that cannot be driven.
    #[test]
    fn no_preset_route_reports_no_support() {
        // Both bits probed and set — the plugin claims full preset support —
        // but nothing carries the call. Without a `PluginWiring` saying yes,
        // this test could not tell the route guard from the empty default.
        let mut loaded = PluginWiring::default();
        loaded.probed =
            tutti_plugin_types::Features::PRESET_LIST | tutti_plugin_types::Features::PRESET_LOAD;
        loaded.features = loaded.probed;

        let handle = handle_with_loaded(None, loaded.clone());
        assert_eq!(
            handle.preset_support(),
            PresetSupport::None,
            "the route is missing, so the plugin's own claim cannot be honoured"
        );

        // The same plugin *with* a route reports what it claims — otherwise the
        // assertion above would hold for the wrong reason.
        let wired = handle_with_loaded(
            Some(FakePresets {
                listed: Vec::new(),
                load: Ok(()),
                track: Ok(()),
            }),
            loaded,
        );
        assert_eq!(wired.preset_support(), PresetSupport::Full);
    }

    /// No preset route and an empty preset list are different answers.
    ///
    /// `Unsupported` means this handle cannot reach presets at all; `Ok(vec![])`
    /// means it asked and the plugin listed nothing: the normal state for
    /// CLAP, whose discovery extension is not bound. Collapsing them to an
    /// empty vec would make a UI show "no presets" for a plugin it never
    /// asked.
    #[test]
    fn no_preset_route_is_not_an_empty_preset_list() {
        assert_eq!(
            handle_with(None).presets(tutti_fixtures::main_thread()),
            Err(PresetError::Unsupported),
            "a handle with no preset capability must be unsupported, not an empty list"
        );

        let empty = handle_with(Some(FakePresets {
            listed: Vec::new(),
            load: Err(PresetError::Refused),
            track: Ok(()),
        }));
        assert_eq!(
            empty.presets(tutti_fixtures::main_thread()),
            Ok(Vec::new()),
            "a capability that listed nothing must report an empty list"
        );
    }

    /// A load answers what the plugin's control answered, and no route stays
    /// distinct from every answer of the plugin.
    ///
    /// A UI reporting "this plugin cannot load presets" must tell the absent
    /// route from the plugin's own `Unsupported`, `Unlisted` and `Refused`, and
    /// all from success.
    #[test]
    fn a_load_answers_what_the_plugins_control_answered() {
        let id = PresetId::Number(0);

        assert_eq!(
            handle_with(None).load_preset(tutti_fixtures::main_thread(), &id),
            std::task::Poll::Ready(Err(PresetError::Unsupported)),
            "no route answers Unsupported"
        );

        for answer in [
            Ok(()),
            Err(PresetError::Unsupported),
            Err(PresetError::Unlisted),
            Err(PresetError::Refused),
        ] {
            let handle = handle_with(Some(FakePresets {
                listed: Vec::new(),
                load: answer.clone(),
                track: Ok(()),
            }));
            assert_eq!(
                handle.load_preset(tutti_fixtures::main_thread(), &id),
                std::task::Poll::Ready(answer.clone()),
                "the control's {answer:?} reaches the caller unchanged"
            );
        }
    }

    /// The listed presets reach the caller unchanged.
    ///
    /// Pins that the handle is a pass-through: it must not sort, dedupe or
    /// renumber. A preset's id is opaque and its order is the plugin's, so any
    /// rearrangement here would desynchronize a UI's row index from the id it
    /// hands back.
    #[test]
    fn the_plugins_own_list_reaches_the_caller_verbatim() {
        let listed = vec![
            PluginPreset::new(PresetId::Number(9000), "Sparse"),
            PluginPreset::new(PresetId::Number(0), "First"),
        ];
        let handle = handle_with(Some(FakePresets {
            listed: listed.clone(),
            load: Ok(()),
            track: Ok(()),
        }));
        assert_eq!(
            handle.presets(tutti_fixtures::main_thread()),
            Ok(listed),
            "the handle must not reorder or renumber what the plugin listed"
        );
    }

    /// A control that is lent to nothing: the plugin is lost.
    struct Lost;

    impl MainThreadControl for Lost {
        fn lend(&self, _f: &mut dyn FnMut(&mut dyn Control)) {}
        fn lend_writes(&self, _f: &mut dyn FnMut(&mut dyn Writes)) {}
        fn lend_edit_passes(&self, _f: &mut dyn FnMut(&mut dyn EditPasses)) {}
        fn editor_idle(&self, _main: MainThreadMarker) {}
    }

    /// What a track the host tells the plugin comes to is told by the handle:
    /// what the plugin's own control answered (`Yes` and `Dropped` each by
    /// itself), and `PluginDead` both for a handle with no route and for a
    /// route to a plugin that is lost.
    #[test]
    fn set_track_info_says_yes_dropped_or_plugin_dead_each_by_itself() {
        let main = tutti_fixtures::main_thread();
        let info = TrackInfo::default();
        let with = |track| {
            handle_with(Some(FakePresets {
                listed: Vec::new(),
                load: Ok(()),
                track,
            }))
        };
        assert_eq!(with(Ok(())).set_track_info(main, &info), Ok(()));
        assert_eq!(
            with(Err(PushError::Full)).set_track_info(main, &info),
            Err(PushError::Full)
        );
        assert_eq!(
            handle_with(None).set_track_info(main, &info),
            Err(PushError::Disconnected),
            "no route"
        );
        let lost = handle_over(
            Some(Arc::new(Lost) as Arc<dyn MainThreadControl>),
            PluginWiring::default(),
        );
        assert_eq!(
            lost.set_track_info(main, &info),
            Err(PushError::Disconnected),
            "a route to a plugin that is lost"
        );
    }

    /// **Off the main thread an in-process property bypass is lost and unread,
    /// and a parameter bypass is stored but unread**: a tick on a pool thread
    /// neither writes nor reads the plugin's property (the main thread's pump is
    /// not asked), while a parameter bypass is a parameter write, which needs no
    /// main thread. A write that took the main thread's hop would be answered by
    /// the pump, not lost.
    #[test]
    fn off_the_main_thread_an_in_process_bypass_is_stored_or_lost_and_unread() {
        use tutti_plugin_types::{BypassWrite, MainWork, OwnBypass};
        let (collector, work) = MainWork::new();
        let _pump = tutti_fixtures::pump(collector);
        let (_client, mut handle) = crate::load_client::<tutti_vst2_host::Vst2Loaded, f32>(
            tutti_fixtures::main_thread(),
            &work,
            &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
            tutti_units::SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
        for (site, written) in [
            (OwnBypass::Parameter(ParamId::new(1)), BypassWrite::Sent),
            (OwnBypass::Property, BypassWrite::Lost),
        ] {
            handle.loaded.own_bypass = Some(site);
            assert_eq!(handle.set_bypassed(true), written, "{site:?}");
            assert_eq!(handle.bypassed(), None, "{site:?}");
        }
    }

    /// **A served plugin claims no property bypass: the write is lost and the
    /// read is `None`**, a parameter bypass is the parameter write.
    #[test]
    fn an_out_of_process_bypass_is_the_parameter_write_and_never_a_property() {
        use tutti_plugin_types::{BypassWrite, OwnBypass};
        struct Writes(
            tutti_rt::Mutex<Vec<(ParamId, f64)>>,
            std::sync::atomic::AtomicBool,
        );
        impl tutti_plugin_types::ParameterCalls for Writes {
            tutti_plugin_types::no_parameter_rows!(
                descriptors,
                value,
                edit,
                plain,
                normalized,
                text,
                from_text
            );

            fn set_parameter_value(
                &self,
                id: ParamId,
                value: Normalized,
            ) -> Result<(), tutti_plugin_types::ParamWriteError> {
                if self.1.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(tutti_plugin_types::ParamWriteError::Unanswered(id));
                }
                self.0.lock().push((id, value.get()));
                Ok(())
            }
        }
        impl tutti_plugin_types::OutOfProcessParams for Writes {}
        let served = Arc::new(Writes(
            tutti_rt::Mutex::new(Vec::new()),
            std::sync::atomic::AtomicBool::new(false),
        ));
        let mut handle = handle_over(None, PluginWiring::default());
        handle.hosting = Hosting::OutOfProcess(Arc::clone(&served) as Arc<dyn OutOfProcessParams>);
        handle.loaded.own_bypass = Some(OwnBypass::Parameter(ParamId::new(9)));
        assert_eq!(handle.set_bypassed(true), BypassWrite::Sent);
        assert_eq!(handle.set_bypassed(false), BypassWrite::Sent);
        assert_eq!(
            *served.0.lock(),
            [(ParamId::new(9), 1.0), (ParamId::new(9), 0.0)]
        );
        // A plugin that gave no parameter list did not take the write: `Lost`, as
        // `BypassWrite::of_write` says for a plugin that does not answer, so the
        // session writes it again rather than treating it as refused for good.
        served.1.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(handle.set_bypassed(true), BypassWrite::Lost);
        handle.loaded.own_bypass = Some(OwnBypass::Property);
        assert_eq!(handle.set_bypassed(true), BypassWrite::Lost);
        assert_eq!(handle.bypassed(), None);
        assert_eq!(
            served.0.lock().len(),
            2,
            "a property write is nothing written"
        );
    }
}
