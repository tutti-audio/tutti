//! [`PluginHandle`] — the control-side face of a loaded plugin.
//!
//! Assembled from whichever capability traits its backend implements, so a
//! capability the backend lacks reads as `None` rather than erroring at the call.
//! Audio never travels through here; this is the off-RT half.

use crate::{
    InvalidateSink, LiveView, MidiMapSlot, ParameterChangeSink, PluginSignal, RefreshSink,
    Subscription, TransportSink, service_now,
};
use dpi::Size;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tutti_plugin_types::{
    Answer, AutomationMode, AutomationModeError, EditOutcome, EditorCapabilities, EditorError,
    EditorSize, Features, Health, InProcessCalls, Loaded, MainThreadCalls, OutOfProcessCalls,
    OwnBypass, ParamAskError, ParamEdit, ParamRole, ParamWriteError, ParameterCalls, ParameterInfo,
    PluginFailure, PluginState, PluginValue, RenderMode, StateCalls, StateError,
    TerminationReason, WindowHandle, bypass_value,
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

/// Where a plugin runs, as its [`PluginHandle`] reaches it: each arm holds what
/// that hosting answers with, so a call one hosting cannot honour is a method
/// of the other arm alone.
#[derive(Clone)]
pub(crate) enum Hosting {
    /// The plugin runs in this process: its calls run on the main thread, and
    /// it can keep a bypass of its own that is a property.
    InProcess(Arc<dyn InProcessCalls>),
    /// The plugin runs in a plugin-server process: its calls are requests on
    /// the bridge, and its bypass is a parameter. A render mode goes through
    /// the plugin's lifecycle.
    OutOfProcess(Served),
}

/// What a handle over a plugin in a plugin-server process reaches it through.
#[derive(Clone)]
pub(crate) struct Served {
    calls: Arc<dyn OutOfProcessCalls>,
    live: Arc<dyn ModeAnnouncer>,
}

/// The plugin's lifecycle, which a handle over a plugin in a plugin server
/// announces a render mode through ([`PluginHandle::out_of_process`]).
pub trait ModeAnnouncer: Send + Sync {
    /// Records that the plugin is to run in `mode` and tells it with `tell`
    /// ([`LiveView::announce_render_mode`]); `false` once the plugin is gone or
    /// lost, or when `tell` queues nothing.
    fn announce(&self, mode: RenderMode, tell: &dyn Fn(RenderMode) -> bool) -> bool;
}

impl<L: Loaded + 'static> ModeAnnouncer for LiveView<L> {
    fn announce(&self, mode: RenderMode, tell: &dyn Fn(RenderMode) -> bool) -> bool {
        self.announce_render_mode(mode, tell)
    }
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
    /// The parameter calls both hostings answer.
    fn calls(&self) -> &dyn ParameterCalls {
        match self {
            Self::InProcess(plugin) => &**plugin,
            Self::OutOfProcess(served) => &*served.calls,
        }
    }

    /// The state and preset calls both hostings answer.
    fn state(&self) -> &dyn StateCalls {
        match self {
            Self::InProcess(plugin) => &**plugin,
            Self::OutOfProcess(served) => &*served.calls,
        }
    }

    /// The main-thread calls both hostings answer.
    fn main(&self) -> &dyn MainThreadCalls {
        match self {
            Self::InProcess(plugin) => &**plugin,
            Self::OutOfProcess(served) => &*served.calls,
        }
    }

    /// The plugin's liveness as its hosting observes it.
    fn health(&self) -> &dyn Health {
        match self {
            Self::InProcess(plugin) => &**plugin,
            Self::OutOfProcess(served) => &*served.calls,
        }
    }
}

/// Main-thread control handle for a loaded plugin.
///
/// Hosting-agnostic: it holds the calls of the plugin's hosting
/// ([`InProcessCalls`] or [`OutOfProcessCalls`]), so out-of-process VST3/CLAP/AU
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
/// [`parameter_plain`](Self::parameter_plain),
/// [`parameter_normalized`](Self::parameter_normalized),
/// [`save_state`](Self::save_state), [`load_state`](Self::load_state) and
/// [`load_preset`](Self::load_preset) queue the question and return an
/// [`Answer`], a future that resolves when the plugin replies: a plugin in a
/// plugin server at its reply or at the bridge's deadline, one in this process
/// at the main thread's next tick (at once when the call is made on it), the
/// first tick included, so a question asked before any tick waits for it.
/// Nothing here bounds that wait in process; the session does, by the same
/// deadline (`tutti-session`'s `ParamAnswer`, `SaveState`).
///
/// **Blocking round-trips.** [`presets`](Self::presets),
/// [`current_preset`](Self::current_preset),
/// [`wiring`](Self::wiring), [`set_app_midi_map`](Self::set_app_midi_map),
/// [`arm_plugin_midi_learn`](Self::arm_plugin_midi_learn) and
/// [`announce_render_mode`](Self::announce_render_mode) wait for the reply. An
/// out-of-process plugin's answer is bounded by five seconds, a wedged plugin
/// spending the whole timeout before it answers "unavailable". An in-process plugin answers at once on
/// the main thread; off it the call waits up to two seconds for the main
/// thread's next tick, and answers "unavailable" at once when no tick has ever
/// run.
///
/// The last group is why this type is `Send + Sync + Clone`: clone the handle
/// into whatever the host already uses for off-thread work and call it there.
///
/// The blocking group is deliberately **not** `async` and returns no futures.
/// That would put an executor choice inside a library that needs none, and would
/// not save a host any work: the reply arrives on a channel, so a future
/// would have to be driven by *something* — which is the same something that
/// can run the blocking call directly.
#[derive(Clone)]
pub struct PluginHandle {
    hosting: Hosting,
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
    /// A handle over a plugin in this process, reached through `plugin`: its
    /// parameter, state and main-thread calls, its [`Health`] and its render
    /// mode ([`InProcessCalls`]).
    pub fn in_process(
        plugin: Arc<dyn InProcessCalls>,
        descriptor: PluginDescriptor,
        loaded: PluginWiring,
        param_sink: ParameterChangeSink,
    ) -> Self {
        Self::over(
            Hosting::InProcess(plugin),
            descriptor,
            loaded,
            param_sink,
        )
    }

    /// A handle over the client of a plugin in a plugin-server process, which
    /// adds its refresh sink and server pid below. `calls` is the client's
    /// [`OutOfProcessCalls`]; `live` is the plugin's lifecycle ([`LiveView`]), through which a
    /// render mode is announced, which records the want and the tell, so the
    /// plugin's answer settles it and is never read as a mode nobody asked for.
    pub fn out_of_process(
        calls: Arc<dyn OutOfProcessCalls>,
        live: Arc<dyn ModeAnnouncer>,
        descriptor: PluginDescriptor,
        loaded: PluginWiring,
        param_sink: ParameterChangeSink,
    ) -> Self {
        let served = Served { calls, live };
        Self::over(
            Hosting::OutOfProcess(served),
            descriptor,
            loaded,
            param_sink,
        )
    }

    fn over(
        hosting: Hosting,
        descriptor: PluginDescriptor,
        loaded: PluginWiring,
        param_sink: ParameterChangeSink,
    ) -> Self {
        Self {
            hosting,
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

    /// Serializes the plugin's state for `state_use` ([`StateCalls::save_state`]),
    /// with the host's writes no block has applied beside the bytes: a question
    /// answered when the plugin replies, at once for a plugin in this process
    /// asked on its main thread. It never waits for a block.
    ///
    /// A `None` answer is a call cancelled before the plugin answered: its
    /// hosting ended.
    pub fn save_state(&self, state_use: StateUse) -> Answer<Result<PluginState, StateError>> {
        self.hosting.state().save_state(state_use)
    }

    /// Tells the plugin whether it renders offline and returns whether it
    /// accepted the mode: `false` is a refusal or an unavailable plugin, not an
    /// error, and the render is unchanged. A plugin in this process is told on
    /// its main thread, at once there and at the owner's next tick otherwise
    /// ([`InProcessCalls::set_render_mode`]); one in a plugin server is told
    /// through its lifecycle ([`OutOfProcessCalls::tell_render_mode`]). See
    /// [`Features::RENDER_MODE`].
    pub fn announce_render_mode(&self, mode: RenderMode) -> bool {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.set_render_mode(mode),
            Hosting::OutOfProcess(served) => served
                .live
                .announce(mode, &|mode| served.calls.tell_render_mode(mode)),
        }
    }

    /// The static parameter catalog (id, name, range, flags)
    /// ([`ParameterCalls::parameter_descriptors`]): the raw door, which a host
    /// reads through [`PluginParamValues`](crate::PluginParamValues).
    pub(crate) fn parameter_descriptors(
        &self,
    ) -> Answer<Result<Vec<ParameterInfo>, ParamAskError>> {
        self.hosting.calls().parameter_descriptors()
    }

    /// The plugin's value for one parameter, with the host's newest write to it
    /// that no block has applied beside it ([`ParameterCalls::parameter_value`]).
    pub(crate) fn parameter_value(
        &self,
        id: ParamId,
    ) -> Answer<Result<PluginValue, ParamAskError>> {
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
        let health = self.hosting.health();
        match health.crash_cause() {
            Some(cause) => PluginStatus::Dead { cause },
            // A backend that reports the flag without a cause still reports
            // death — `crash_cause` is defaulted for backends that cannot say
            // why, and losing the death because the reason is missing would be
            // the worse failure.
            None if health.is_crashed() => PluginStatus::Dead {
                cause: PluginFailure::Unreported,
            },
            None => match health.rate_refusal() {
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
        self.hosting.health().is_crashed()
    }

    /// Blocks the audio path abandoned and replies it took. See
    /// [`Health::block_counts`]. Atomic reads.
    #[must_use]
    pub fn block_counts(&self) -> PipelineCounts {
        self.hosting.health().block_counts()
    }

    /// Host parameter writes the plugin did not take. See
    /// [`Health::refused_edits`].
    #[must_use]
    pub fn refused_edits(&self) -> u64 {
        self.hosting.health().refused_edits()
    }

    /// Ends the plugin's server process. The bridge then latches `cause`
    /// (unless it died of something else first), so [`status`](Self::status)
    /// turns [`Dead`](PluginStatus::Dead) as for any crash. Nothing for an
    /// in-process plugin. Not for the audio thread.
    pub fn terminate(&self, reason: TerminationReason) {
        self.hosting.health().terminate(reason);
    }

    /// How many parameter-change events the plugin sent that the host lost,
    /// over the plugin's life. Monotonic; the plugin's
    /// [`tutti_plugin_types::EditPasses::dropped_reported_edits`]. A dropped event costs a
    /// stale readout, not audio, and the subprocess backend follows each drop
    /// with an [`subscribe`](Self::subscribe) of
    /// [`PluginRefresh::ParamValues`] so a host that re-reads loses nothing.
    pub fn dropped_parameter_events(&self) -> u64 {
        self.hosting.main().dropped_parameter_events()
    }

    /// How many callbacks the plugin made from a thread its format's rules
    /// forbid, which the host refused, over the plugin's life; the plugin's
    /// [`Control::refused_off_thread_calls`]. A served plugin's is the
    /// server's, as it last told. Not for the audio thread.
    pub fn refused_off_thread_calls(&self) -> tutti_units::Calls {
        self.hosting.main().refused_off_thread_calls()
    }

    /// How many calls of the plugin into a host callback panicked, over the
    /// plugin's life; the plugin's [`Control::panicked_callbacks`]. A served
    /// plugin's is the server's, as it last told. Not for the audio thread.
    pub fn panicked_callbacks(&self) -> tutti_units::Calls {
        self.hosting.main().panicked_callbacks()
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
        self.hosting.main().log_lines_lost()
    }

    // ---- State and presets (main thread) ----------------------------------

    /// Restores a blob produced by [`save_state`](Self::save_state)
    /// ([`StateCalls::load_state`]): a question answered when the plugin
    /// replies, as `save_state` is.
    ///
    /// The load makes the host's parameter writes before it stale and holds
    /// the ones made during it, so none straddles it.
    ///
    /// # Errors
    ///
    /// A [`StateError`] if the state was not applied. A plugin declining a
    /// chunk ([`StateError::Rejected`]) is routine: it happens when a state
    /// saved by an older build is loaded into a newer one, when a file is
    /// truncated, or when a chunk from a different plugin is fed in. Report it
    /// to the user rather than leaving the plugin silently at defaults.
    pub fn load_state(&self, data: &[u8]) -> Answer<Result<(), StateError>> {
        self.hosting.state().load_state(data)
    }

    /// Loads the state `data` into the plugin's in-process editor instance
    /// alone, so its display follows a state a plugin server took
    /// ([`load_state`](Self::load_state)). A plugin in this process has no
    /// second instance: nothing is done. Best effort.
    pub fn mirror_state(&self, main: MainThreadMarker, data: &[u8]) {
        match &self.hosting {
            Hosting::InProcess(_) => {}
            Hosting::OutOfProcess(served) => served.calls.mirror_state(main, data),
        }
    }

    /// Every preset the plugin advertises, in its own order.
    ///
    /// An empty list is a format that cannot enumerate (CLAP) as much as a
    /// plugin with none; [`preset_support`](Self::preset_support) tells them
    /// apart.
    ///
    /// # Errors
    ///
    /// [`PresetError::Lost`] when the plugin is gone.
    pub fn presets(&self, main: MainThreadMarker) -> Result<Vec<PluginPreset>, PresetError> {
        self.hosting.main().presets(main)
    }

    /// Asks the plugin to load a preset, by an id [`presets`](Self::presets)
    /// produced (or, for CLAP, a path id) ([`StateCalls::load_preset`]): a
    /// question answered when the plugin replies, as
    /// [`load_state`](Self::load_state) is, with the host's earlier writes made
    /// stale.
    ///
    /// # Errors
    ///
    /// What the plugin answered, or [`PresetError::Lost`] when the plugin is
    /// gone. On any error leave the UI selection where it was.
    pub fn load_preset(&self, id: &PresetId) -> Answer<Result<(), PresetError>> {
        self.hosting.state().load_preset(id)
    }

    /// The preset the plugin considers current, when it will say. `None` means
    /// the format has no query for it, the plugin declined, or it is lost —
    /// never "the first one". See [`PresetId`].
    pub fn current_preset(&self, main: MainThreadMarker) -> Option<PresetId> {
        self.hosting.main().current_preset(main)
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
    /// Returns [`EditorError::PluginCrashed`] when the plugin is lost, and
    /// otherwise any error of
    /// [`EditorWindow::open_editor`](tutti_plugin_types::EditorWindow::open_editor).
    pub fn open_editor(
        &self,
        main: MainThreadMarker,
        parent: WindowHandle,
        scale: ContentScale,
    ) -> Result<EditorOpened<Size>, EditorError> {
        let opened = self.hosting.main().open_editor(main, parent, scale)?;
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
    /// Returns [`EditorError::PluginCrashed`] when the plugin is lost, and
    /// otherwise any error of
    /// [`EditorWindow::open_floating_editor`](tutti_plugin_types::EditorWindow::open_floating_editor),
    /// such as a format without floating editors.
    pub fn open_floating_editor(
        &self,
        main: MainThreadMarker,
    ) -> Result<EditorOpened<()>, EditorError> {
        let opened = self.hosting.main().open_floating_editor(main)?;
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
    /// [`EditorError::ScaleUnsupported`] for a format that takes the scale only
    /// at open or has the OS scale the window, and otherwise any error of
    /// [`EditorWindow::set_editor_scale`](tutti_plugin_types::EditorWindow::set_editor_scale).
    pub fn set_editor_scale(
        &self,
        main: MainThreadMarker,
        scale: ContentScale,
    ) -> Result<(), EditorError> {
        self.hosting.main().set_editor_scale(main, scale)
    }

    /// Forwards a key to the open editor and reports whether it used it.
    ///
    /// # Errors
    ///
    /// [`EditorError::KeysUnsupported`] for a format that takes no keys in its
    /// editor, and otherwise any error of
    /// [`EditorWindow::editor_key`](tutti_plugin_types::EditorWindow::editor_key).
    pub fn editor_key(
        &self,
        main: MainThreadMarker,
        event: KeyEvent,
    ) -> Result<KeyUse, EditorError> {
        self.hosting.main().editor_key(main, event)
    }

    /// Closes the editor, if one is open.
    ///
    /// A no-op for a plugin without an editor open, so a caller tearing a
    /// window down need not first ask whether there was one. Returns `&Self`
    /// for chaining with the other editor calls.
    pub fn close_editor(&self, main: MainThreadMarker) -> &Self {
        self.editor_open.store(false, Ordering::Relaxed);
        self.hosting.main().close_editor(main);
        self
    }

    /// Services the editor; call periodically (about 30 Hz) while it is open.
    ///
    /// First the plugin's own event sources, without waiting: the descriptors
    /// and timers it asked the host to run (CLAP's `posix-fd-support` and
    /// `timer-support`, VST3's `Linux::IRunLoop`) are looked at and what is
    /// ready is handed back ([`service_now`]); then the
    /// format's idle tick and the pump of what the plugin asked of the host.
    /// A host that waits in a loop of its own gives the plugin's
    /// [`wakeups`](tutti_plugin_types::EditorWindow::wakeups) to its wait
    /// instead, as the plugin server does.
    ///
    /// Like [`close_editor`](Self::close_editor), a no-op without an editor:
    /// this is driven from a per-frame system that should not branch on a
    /// capability that cannot change after load.
    pub fn editor_idle(&self, main: MainThreadMarker) -> &Self {
        let plugin = self.hosting.main();
        service_now(
            |out| plugin.editor_wakeups(main, out),
            |ready, now| plugin.editor_wake(main, ready, now),
        );
        plugin.editor_idle(main);
        self
    }

    /// Asks the plugin to resize its editor and returns the size it applied,
    /// which may be snapped or clamped.
    ///
    /// # Errors
    ///
    /// Returns [`EditorError::PluginCrashed`] when the plugin is lost, and
    /// otherwise any error of
    /// [`EditorWindow::set_editor_size`](tutti_plugin_types::EditorWindow::set_editor_size),
    /// such as an editor that cannot be resized.
    pub fn set_editor_size(
        &self,
        main: MainThreadMarker,
        requested: EditorSize,
    ) -> Result<Size, EditorError> {
        self.hosting.main().set_editor_size(main, requested)
    }

    /// What this editor supports: resizing, DPI scaling and the rest.
    /// [`EditorCapabilities::default`] when the plugin is lost.
    pub fn editor_capabilities(&self, main: MainThreadMarker) -> EditorCapabilities {
        self.hosting.main().editor_capabilities(main)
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
        self.hosting.main().poll_editor_resize_request(main)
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
    /// [`MainThreadCalls::set_automation_mode`].
    pub fn set_automation_mode(&self, mode: AutomationMode) -> Result<(), AutomationModeError> {
        self.hosting.main().set_automation_mode(mode)
    }

    /// Tells the plugin what the host says of the track it sits on (its name,
    /// colour and width). The plugin is told when it differs from the last
    /// call.
    ///
    /// # Errors
    ///
    /// [`PushError::Disconnected`] when the plugin is lost, [`PushError::Full`]
    /// when an out-of-process plugin's queue was full. A format with no place
    /// for it takes it and drops it, which is `Ok`.
    pub fn set_track_info(
        &self,
        main: MainThreadMarker,
        info: &TrackInfo,
    ) -> Result<(), PushError> {
        self.hosting.main().set_track_info(main, info)
    }

    /// The plugin's wiring read now ([`tutti_plugin_types::Driven::wiring`]), so a table it
    /// re-declared ([`tutti_plugin_types::Driven::rebuild_midi_mapping`]) shows;
    /// [`loaded`](Self::loaded) stays the copy read at load. The load copy when
    /// the plugin is lost.
    pub fn wiring(&self, main: MainThreadMarker) -> PluginWiring {
        self.hosting
            .main()
            .wiring(main)
            .unwrap_or_else(|| self.loaded.clone())
    }

    /// Hands the plugin the app's controller entries, replacing the last set,
    /// and says who applies them ([`Control::set_app_midi_map`]). On
    /// [`Host`](MidiMapApplied::Host) the node translates them with the plugin's
    /// declared table, from its next block. A lost plugin answers `Host`.
    pub fn set_app_midi_map(
        &self,
        main: MainThreadMarker,
        app: &[MidiAssignment],
    ) -> MidiMapApplied {
        let ask = |app: &[MidiAssignment]| self.hosting.main().set_app_midi_map(main, app);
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
    /// The plugin's refusal, or [`Lost`](PluginLearnError::Lost) when it is
    /// gone.
    pub fn arm_plugin_midi_learn(
        &self,
        main: MainThreadMarker,
        armed: bool,
    ) -> Result<(), PluginLearnError> {
        self.hosting.main().arm_plugin_midi_learn(main, armed)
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
    use tutti_plugin_types::fake::NoRoute;
    use tutti_plugin_types::{PluginClass, PluginPreset, PresetId};
    use tutti_units::Normalized;
    use tutti_units::ParamId;

    /// A plugin whose presets list as the test says and whose track tells answer
    /// as it says; every other main-thread call is [`NoRoute`]'s.
    struct Route {
        listed: Vec<PluginPreset>,
        /// What `set_track_info` answers.
        track: Result<(), PushError>,
        rest: Arc<dyn MainThreadCalls>,
    }

    impl Route {
        fn new(listed: Vec<PluginPreset>, track: Result<(), PushError>) -> Self {
            Self {
                listed,
                track,
                rest: Arc::new(NoRoute),
            }
        }
    }

    impl MainThreadCalls for Route {
        fn presets(&self, _main: MainThreadMarker) -> Result<Vec<PluginPreset>, PresetError> {
            Ok(self.listed.clone())
        }

        fn set_track_info(
            &self,
            _main: MainThreadMarker,
            _info: &TrackInfo,
        ) -> Result<(), PushError> {
            self.track
        }

        tutti_plugin_types::main_calls_via!(
            self.rest;
            set_automation_mode, wiring, set_app_midi_map, arm_plugin_midi_learn, current_preset,
            open_editor, open_floating_editor, set_editor_scale, editor_key, close_editor,
            editor_idle, editor_wakeups, editor_wake, set_editor_size, editor_capabilities,
            poll_editor_resize_request, dropped_parameter_events, refused_off_thread_calls,
            panicked_callbacks, log_lines_lost
        );
    }

    /// A backend that hosts no plugin: nothing is answered, a preset load
    /// answers `load`, and the main-thread calls are `route`'s.
    struct Inert {
        load: Result<(), PresetError>,
        route: Arc<dyn MainThreadCalls>,
    }

    impl Inert {
        fn new(load: Result<(), PresetError>) -> Self {
            Self {
                load,
                route: Arc::new(NoRoute),
            }
        }
    }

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

    impl tutti_plugin_types::InProcessCalls for Inert {
        tutti_plugin_types::no_parameter_rows!(bypassed, property_bypass, render_mode);
    }

    impl tutti_plugin_types::StateCalls for Inert {
        // `NoStateRoute`: this backend hosts no plugin, so it has no state to
        // give and must not answer with an empty one, which a caller would
        // save as the real thing.
        tutti_plugin_types::no_state_rows!(save, load);

        fn load_preset(&self, _id: &PresetId) -> Answer<Result<(), PresetError>> {
            Answer::ready(self.load.clone())
        }
    }

    impl MainThreadCalls for Inert {
        tutti_plugin_types::main_calls_via!(self.route);
    }

    impl Health for Inert {
        tutti_plugin_types::healthy_rows!();
    }

    /// A handle over a plugin whose main-thread calls are `route`'s.
    fn handle_routed(route: impl MainThreadCalls + 'static, loaded: PluginWiring) -> PluginHandle {
        handle_backed(
            Inert {
                route: Arc::new(route),
                ..Inert::new(Ok(()))
            },
            loaded,
        )
    }

    /// A handle over `backend`. Only the preset route is under test; the rest of
    /// the handle is built from the same fake so no subprocess is needed.
    fn handle_backed(backend: Inert, loaded: PluginWiring) -> PluginHandle {
        PluginHandle::in_process(
            Arc::new(backend),
            PluginDescriptor::new("", PluginClass::Unknown),
            loaded,
            ParameterChangeSink::default(),
        )
    }

    /// A plugin's preset support is what its capability report says, whatever the
    /// route to it answers.
    #[test]
    fn preset_support_is_what_the_capability_report_says() {
        let mut loaded = PluginWiring::default();
        loaded.probed =
            tutti_plugin_types::Features::PRESET_LIST | tutti_plugin_types::Features::PRESET_LOAD;
        loaded.features = loaded.probed;
        assert_eq!(
            handle_routed(NoRoute, loaded).preset_support(),
            PresetSupport::Full
        );
        assert_eq!(
            handle_routed(NoRoute, PluginWiring::default()).preset_support(),
            PresetSupport::None
        );
    }

    /// A load answers what its hosting answered: every answer of the plugin
    /// reaches the caller unchanged, success included.
    ///
    /// A UI reporting "this plugin cannot load presets" must tell the plugin's
    /// own `Unsupported`, `Unlisted` and `Refused` from one another and all
    /// from success.
    #[test]
    fn a_load_answers_what_the_hosting_answered() {
        let id = PresetId::Number(0);
        for answer in [
            Ok(()),
            Err(PresetError::Unsupported),
            Err(PresetError::Unlisted),
            Err(PresetError::Refused),
        ] {
            let handle = handle_backed(Inert::new(answer.clone()), PluginWiring::default());
            assert_eq!(
                tutti_fixtures::block_on(handle.load_preset(&id)),
                Some(answer.clone()),
                "the hosting's {answer:?} reaches the caller unchanged"
            );
        }
    }

    /// The listed presets reach the caller unchanged, and a plugin that listed
    /// nothing answers an empty list.
    ///
    /// Pins that the handle is a pass-through: it must not sort, dedupe or
    /// renumber. A preset's id is opaque and its order is the plugin's, so any
    /// rearrangement here would desynchronize a UI's row index from the id it
    /// hands back.
    #[test]
    fn the_plugins_own_list_reaches_the_caller_verbatim() {
        let main = tutti_fixtures::main_thread();
        let listed = vec![
            PluginPreset::new(PresetId::Number(9000), "Sparse"),
            PluginPreset::new(PresetId::Number(0), "First"),
        ];
        let handle = handle_routed(Route::new(listed.clone(), Ok(())), PluginWiring::default());
        assert_eq!(
            handle.presets(main),
            Ok(listed),
            "the handle must not reorder or renumber what the plugin listed"
        );
        let empty = handle_routed(Route::new(Vec::new(), Ok(())), PluginWiring::default());
        assert_eq!(empty.presets(main), Ok(Vec::new()));
    }

    /// What a track the host tells the plugin comes to is told by the handle:
    /// what the plugin's own control answered (`Yes` and `Dropped` each by
    /// itself), and `PluginDead` for a plugin that is lost.
    #[test]
    fn set_track_info_says_yes_dropped_or_plugin_dead_each_by_itself() {
        let main = tutti_fixtures::main_thread();
        let info = TrackInfo::default();
        let with = |track| {
            handle_routed(Route::new(Vec::new(), track), PluginWiring::default())
        };
        assert_eq!(with(Ok(())).set_track_info(main, &info), Ok(()));
        assert_eq!(
            with(Err(PushError::Full)).set_track_info(main, &info),
            Err(PushError::Full)
        );
        assert_eq!(
            handle_routed(NoRoute, PluginWiring::default()).set_track_info(main, &info),
            Err(PushError::Disconnected),
            "a plugin that is lost"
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
        struct Writes {
            written: tutti_rt::Mutex<Vec<(ParamId, f64)>>,
            refuse: std::sync::atomic::AtomicBool,
            route: Arc<dyn MainThreadCalls>,
        }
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
                if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(tutti_plugin_types::ParamWriteError::Unanswered(id));
                }
                self.written.lock().push((id, value.get()));
                Ok(())
            }
        }
        impl tutti_plugin_types::StateCalls for Writes {
            tutti_plugin_types::no_state_rows!(save, load, preset);
        }
        impl MainThreadCalls for Writes {
            tutti_plugin_types::main_calls_via!(self.route);
        }
        impl Health for Writes {
            tutti_plugin_types::healthy_rows!();
        }
        impl tutti_plugin_types::OutOfProcessCalls for Writes {
            fn mirror_state(&self, _main: MainThreadMarker, _state: &[u8]) {}
            fn tell_render_mode(&self, _mode: RenderMode) -> bool {
                false
            }
        }
        /// No lifecycle: the render mode is not under test.
        struct NoLive;
        impl ModeAnnouncer for NoLive {
            fn announce(&self, _mode: RenderMode, _tell: &dyn Fn(RenderMode) -> bool) -> bool {
                false
            }
        }
        let served = Arc::new(Writes {
            written: tutti_rt::Mutex::new(Vec::new()),
            refuse: std::sync::atomic::AtomicBool::new(false),
            route: Arc::new(NoRoute),
        });
        let mut handle = handle_routed(NoRoute, PluginWiring::default());
        handle.hosting = Hosting::OutOfProcess(Served {
            calls: Arc::clone(&served) as Arc<dyn OutOfProcessCalls>,
            live: Arc::new(NoLive),
        });
        handle.loaded.own_bypass = Some(OwnBypass::Parameter(ParamId::new(9)));
        assert_eq!(handle.set_bypassed(true), BypassWrite::Sent);
        assert_eq!(handle.set_bypassed(false), BypassWrite::Sent);
        assert_eq!(
            *served.written.lock(),
            [(ParamId::new(9), 1.0), (ParamId::new(9), 0.0)]
        );
        // A plugin that gave no parameter list did not take the write: `Lost`, as
        // `BypassWrite::of_write` says for a plugin that does not answer, so the
        // session writes it again rather than treating it as refused for good.
        served.refuse.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(handle.set_bypassed(true), BypassWrite::Lost);
        handle.loaded.own_bypass = Some(OwnBypass::Property);
        assert_eq!(handle.set_bypassed(true), BypassWrite::Lost);
        assert_eq!(handle.bypassed(), None);
        assert_eq!(
            served.written.lock().len(),
            2,
            "a property write is nothing written"
        );
    }
}
