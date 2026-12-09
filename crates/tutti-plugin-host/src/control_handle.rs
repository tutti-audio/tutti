//! [`PluginHandle`] — the control-side face of a loaded plugin.
//!
//! One handle over the plugin's one `Hosting`: an in-process plugin is an
//! `Arc<ControlBackend>` whose calls run on the main thread, an out-of-process
//! plugin is a `Served` holding an [`IpcController`] whose calls are requests on
//! the bridge. Each method is a two-arm `match` on the hosting, so both arms say
//! one act with one name; a call one hosting cannot honour is a method of the
//! other arm alone. Audio never travels through here; this is the off-RT half.

use crate::ModeAnnouncer;
use crate::node::ControlBackend;
use crate::{
    InvalidateSink, ParameterChangeSink, PluginSignal, RefreshSink, Subscription, service_now,
};
use dpi::Size;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tutti_plugin_ipc::IpcController;
use tutti_plugin_types::{
    Answer, AutomationMode, AutomationModeError, EditOutcome, EditorCapabilities, EditorError,
    EditorSize, Features, InstanceId, OwnBypass, ParamAskError, ParamEdit, ParamRole,
    ParamWriteError, ParameterInfo, PluginFailure, PluginState, PluginValue, RenderMode,
    StateError, TerminationReason, WindowHandle, bypass_value,
};
use tutti_plugin_types::{Attached, BellSlot, BypassWrite, PipelineCounts, TransportCells};
use tutti_plugin_types::{ContentScale, KeyEvent, KeyUse};
use tutti_plugin_types::{EditorOpened, TrackInfo};
use tutti_plugin_types::{
    LayoutSupport, PluginBus, PluginDescriptor, PluginPreset, PluginWiring, PresetError, PresetId,
    PresetSupport,
};
use tutti_plugin_types::{MainThreadMarker, StateUse};
#[cfg(doc)]
use tutti_plugin_types::{PluginInvalidation, PluginRefresh};
use tutti_rt::PushError;
use tutti_units::Normalized;
use tutti_units::ParamId;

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
    InProcess(Arc<ControlBackend>),
    /// The plugin runs in a plugin-server process: its calls are requests on
    /// the bridge, and its bypass is a parameter. A render mode goes through
    /// the plugin's lifecycle.
    OutOfProcess(Served),
}

impl Hosting {
    /// Makes `bell` the one the plugin's transport requests ring, and returns
    /// where they wait. `None` when the hosting built no queue; an error while
    /// a bell is attached already.
    pub(crate) fn attach_transport(
        &self,
        bell: tutti_rt::Bell,
    ) -> Option<Result<TransportLine, Attached>> {
        match self {
            Hosting::InProcess(plugin) => plugin.transport_cells.as_ref().map(|cells| {
                let slot = plugin.reporting.transport.clone();
                slot.attach(bell)?;
                Ok(TransportLine {
                    cells: cells.clone(),
                    slot,
                    served_refused: None,
                })
            }),
            Hosting::OutOfProcess(served) => Some(served.calls.attach_transport(bell).map(
                |(cells, slot, refused)| TransportLine {
                    cells,
                    slot,
                    served_refused: Some(refused),
                },
            )),
        }
    }
}

/// What a taker of a plugin's transport requests holds: where they wait, the
/// slot of the bell that tells it, and a reader of the requests the plugin's
/// server refused when it runs in another process.
pub(crate) struct TransportLine {
    pub(crate) cells: TransportCells,
    pub(crate) slot: BellSlot,
    pub(crate) served_refused: Option<tutti_rt::Tally<u64>>,
}

/// What a handle over a plugin in a plugin-server process reaches it through.
#[derive(Clone)]
pub(crate) struct Served {
    calls: IpcController,
    live: Arc<dyn ModeAnnouncer>,
}

impl std::fmt::Debug for Hosting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InProcess(_) => "Hosting::InProcess",
            Self::OutOfProcess(_) => "Hosting::OutOfProcess",
        })
    }
}

/// The plugin's liveness from what its hosting latched: a death with its
/// `cause`, a death with no cause (still a death: losing it because the reason
/// is missing would be the worse failure), or a rate the plugin `refusal`.
fn status_of(
    cause: Option<PluginFailure>,
    crashed: bool,
    refusal: Option<tutti_plugin_types::RateRefusal>,
) -> PluginStatus {
    match cause {
        Some(cause) => PluginStatus::Dead { cause },
        None if crashed => PluginStatus::Dead {
            cause: PluginFailure::Unreported,
        },
        None => match refusal {
            Some(refusal) => PluginStatus::RateRefused(refusal),
            None => PluginStatus::Alive,
        },
    }
}

/// Main-thread control handle for a loaded plugin.
///
/// Hosting-agnostic: it holds the plugin's hosting, either an in-process plugin
/// or the [`IpcController`] of a plugin server, so out-of-process VST3/CLAP/AU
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
/// **Fire-and-forget.** `set_parameter_value` stores the write in
/// the parameter's slot and returns without waiting; the plugin's next block
/// applies it, and a newer write to the same parameter replaces one no block
/// has taken. A knob turn must never stall a UI, so it has no reply to wait
/// for: the only failure is a parameter the plugin does not declare.
/// [`set_automation_mode`](Self::set_automation_mode) does not wait either.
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
/// deadline (`tutti-session`'s `PluginCall`, `SaveState`).
///
/// **Main-thread round-trips.** [`presets`](Self::presets),
/// [`current_preset`](Self::current_preset) and [`wiring`](Self::wiring) take a
/// `MainThreadMarker`: an in-process plugin answers at once on it, and an
/// out-of-process plugin's answer is bounded by five seconds, a wedged plugin
/// spending the whole timeout before it answers "unavailable".
///
/// [`announce_render_mode`](Self::announce_render_mode) and
/// [`set_automation_mode`](Self::set_automation_mode) never wait: they answer
/// whether the ask was accepted, from any thread. A plugin that declines the
/// render mode raises [`PluginInvalidation::RenderModeNotApplied`] at the
/// [`invalidate_sink`](Self::invalidate_sink); a plugin that takes the
/// automation mode refuses none after the call.
///
/// The last group is why this type is `Send + Sync + Clone`: clone the handle
/// into whatever the host already uses for off-thread work and call it there.
///
/// The main-thread group is deliberately **not** `async` and returns no futures.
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
    server_pid: Option<u32>,
    /// Whether an editor this handle opened is open: shared by every clone, set
    /// by a successful open and cleared by `close_editor`.
    editor_open: Arc<AtomicBool>,
    /// The plugin instance this handle reaches: made with the handle, shared by
    /// every clone.
    instance: InstanceId,
}

impl std::fmt::Debug for PluginHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHandle")
            .field("descriptor", &self.descriptor)
            .field("loaded", &self.loaded)
            .field("param_sink", &self.param_sink)
            .field("refresh_sink", &self.refresh_sink)
            .field("invalidate_sink", &self.invalidate_sink)
            .field("server_pid", &self.server_pid)
            .finish_non_exhaustive()
    }
}

impl PluginHandle {
    /// A handle over a plugin in this process, reached through `plugin`: its
    /// parameter, state and main-thread calls, its liveness and its render mode.
    pub(crate) fn in_process(
        plugin: Arc<ControlBackend>,
        descriptor: PluginDescriptor,
        loaded: PluginWiring,
        param_sink: ParameterChangeSink,
    ) -> Self {
        Self::over(Hosting::InProcess(plugin), descriptor, loaded, param_sink)
    }

    /// A handle over the client of a plugin in a plugin-server process, which
    /// adds its refresh sink and server pid below. `calls` is the plugin's
    /// [`IpcController`]. `live` is the plugin's
    /// lifecycle ([`LiveView`](crate::LiveView)); a render mode is announced through
    /// it, which records the want and the tell, so the plugin's answer settles the
    /// mode and is never read as one nobody asked for.
    pub fn out_of_process(
        calls: IpcController,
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
            // No subprocess to name unless `with_server_pid` says so.
            server_pid: None,
            editor_open: Arc::new(AtomicBool::new(false)),
            instance: InstanceId::next(),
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

    /// This handle with `sink` as the one `subscribe` hears: how a
    /// backend whose plugin raises cosmetic refreshes (the out-of-process
    /// client, over its wire) delivers [`PluginRefresh`]es.
    ///
    /// Public for `tutti-plugin`'s out-of-process-plugin handle, which hears refreshes over its wire.
    pub fn refresh_sink(mut self, sink: RefreshSink) -> Self {
        self.refresh_sink = sink;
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

    /// Serializes the plugin's state for `state_use`,
    /// with the host's writes no block has applied beside the bytes: a question
    /// answered when the plugin replies, at once for a plugin in this process
    /// asked on its main thread. It never waits for a block.
    ///
    /// A `None` answer is a call cancelled before the plugin answered: its
    /// hosting ended.
    pub fn save_state(&self, state_use: StateUse) -> Answer<Result<PluginState, StateError>> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.save_state(state_use),
            Hosting::OutOfProcess(served) => served.calls.save_state(state_use),
        }
    }

    /// Tells the plugin whether it renders offline and returns whether the ask
    /// was accepted: `false` is a lost plugin, one that takes no render mode
    /// ([`Features::RENDER_MODE`] clear) or, out of process, a full queue, not
    /// an error, and the render is unchanged. It never waits. A
    /// plugin in this process is told on its main thread, at once there and by
    /// one job at the owner's next tick otherwise (the newest mode asked);
    /// one in a plugin server is told through its lifecycle. A plugin that
    /// declines the mode raises
    /// [`PluginInvalidation::RenderModeNotApplied`].
    /// See [`Features::RENDER_MODE`].
    pub fn announce_render_mode(&self, mode: RenderMode) -> bool {
        match &self.hosting {
            Hosting::InProcess(plugin) => {
                self.loaded.features.contains(Features::RENDER_MODE) && plugin.set_render_mode(mode)
            }
            Hosting::OutOfProcess(served) => served
                .live
                .announce(mode, &|mode| served.calls.set_render_mode(mode)),
        }
    }

    /// The static parameter catalog (id, name, range, flags): the raw door,
    /// which a host reads through [`PluginParamValues`](crate::PluginParamValues).
    pub(crate) fn parameter_descriptors(
        &self,
    ) -> Answer<Result<Vec<ParameterInfo>, ParamAskError>> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.parameter_descriptors(),
            Hosting::OutOfProcess(served) => served.calls.parameter_descriptors(),
        }
    }

    /// The plugin's value for one parameter, with the host's newest write to it
    /// that no block has applied beside it.
    pub(crate) fn parameter_value(
        &self,
        id: ParamId,
    ) -> Answer<Result<PluginValue, ParamAskError>> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.parameter_value(id),
            Hosting::OutOfProcess(served) => served.calls.parameter_value(id),
        }
    }

    /// Sends one parameter value to the plugin;
    /// updates no mirror and raises no notice.
    ///
    /// # Errors
    ///
    /// [`ParamWriteError`] when the plugin did not declare `id`, is lost, or
    /// has not read its changed parameter list yet. Nothing is stored in any of
    /// the three.
    pub fn send_parameter(&self, id: ParamId, value: Normalized) -> Result<(), ParamWriteError> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.set_parameter_value(id, value),
            Hosting::OutOfProcess(served) => served.calls.set_parameter_value(id, value),
        }
    }

    /// One step of a host gesture toward the plugin, on a
    /// parameter of `role`: the plugin hears it, in order, on its main thread.
    /// Any thread, never waits; [`EditOutcome::NotDefined`] where the format
    /// defines no host gesture for such a parameter.
    pub fn edit(&self, edit: ParamEdit, role: ParamRole) -> EditOutcome {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.edit(edit, role),
            Hosting::OutOfProcess(served) => served.calls.edit(edit, role),
        }
    }

    /// The plugin's display string for `value`,
    /// answered when the plugin replies: the call queues the question and returns.
    pub fn parameter_text(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<String, ParamAskError>> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.parameter_text(id, value),
            Hosting::OutOfProcess(served) => served.calls.parameter_text(id, value),
        }
    }

    /// The value the plugin reads in `text`,
    /// answered as [`parameter_text`](Self::parameter_text) is.
    pub fn parameter_value_from_text(
        &self,
        id: ParamId,
        text: &str,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.parameter_value_from_text(id, text),
            Hosting::OutOfProcess(served) => served.calls.parameter_value_from_text(id, text),
        }
    }

    /// The plain value `value` stands for,
    /// answered as [`parameter_text`](Self::parameter_text) is.
    pub fn parameter_plain(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<f64, ParamAskError>> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.parameter_plain(id, value),
            Hosting::OutOfProcess(served) => served.calls.parameter_plain(id, value),
        }
    }

    /// The normalized value `plain` stands for,
    /// answered as [`parameter_text`](Self::parameter_text) is.
    pub fn parameter_normalized(
        &self,
        id: ParamId,
        plain: f64,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.parameter_normalized(id, plain),
            Hosting::OutOfProcess(served) => served.calls.parameter_normalized(id, plain),
        }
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
        match &self.hosting {
            Hosting::InProcess(plugin) => {
                status_of(plugin.crash_cause(), plugin.is_crashed(), None)
            }
            Hosting::OutOfProcess(served) => status_of(
                served.calls.crash_cause(),
                served.calls.is_crashed(),
                served.calls.rate_refusal(),
            ),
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

    /// Where the plugin runs and what it reaches through.
    pub(crate) fn hosting(&self) -> &Hosting {
        &self.hosting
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
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.is_crashed(),
            Hosting::OutOfProcess(served) => served.calls.is_crashed(),
        }
    }

    /// Blocks the audio path gave up waiting for, and replies it took (on time
    /// or late), over the plugin's life: a plugin that stays alive but never
    /// returns from `process()` shows as the first growing while the second does
    /// not. An in-process plugin has no budget to miss: zero counts. Atomic
    /// reads.
    #[must_use]
    pub fn block_counts(&self) -> PipelineCounts {
        match &self.hosting {
            Hosting::InProcess(_) => PipelineCounts::default(),
            Hosting::OutOfProcess(served) => served.calls.block_counts(),
        }
    }

    /// Host parameter writes the plugin did not take, over its life: a write
    /// refused when it was applied (a read-only or withdrawn parameter). A write
    /// to a plugin that was already lost is refused at
    /// [`send_parameter`](Self::send_parameter) and not counted. A served
    /// plugin's is the server's count, as it last told.
    #[must_use]
    pub fn refused_edits(&self) -> tutti_units::Losses {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.refused_edits(),
            Hosting::OutOfProcess(served) => served.calls.refused_edits(),
        }
    }

    /// Ends the plugin's server process. The bridge then latches `cause`
    /// (unless it died of something else first), so [`status`](Self::status)
    /// turns [`Dead`](PluginStatus::Dead) as for any crash. Nothing for an
    /// in-process plugin. Not for the audio thread.
    pub fn terminate(&self, reason: TerminationReason) {
        match &self.hosting {
            Hosting::InProcess(_) => {}
            Hosting::OutOfProcess(served) => served.calls.terminate(reason),
        }
    }

    /// How many parameter-change events the plugin sent that the host lost,
    /// over the plugin's life. Monotonic; the plugin's
    /// [`tutti_plugin_types::EditPasses::dropped_reported_edits`]. A dropped event costs a
    /// stale readout, not audio, and the subprocess backend follows each drop
    /// with an [`subscribe`](Self::subscribe) of
    /// [`PluginRefresh::ParamValues`] so a host that re-reads loses nothing.
    pub fn dropped_parameter_events(&self) -> tutti_units::Losses {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.dropped_parameter_events(),
            Hosting::OutOfProcess(served) => served.calls.dropped_parameter_events(),
        }
    }

    /// How many callbacks the plugin made off the context its format's rules
    /// allow, kept or refused, over the plugin's life; the plugin's
    /// `off_context_calls`. A served plugin's is the
    /// server's, as it last told. Not for the audio thread.
    pub fn off_context_calls(&self) -> tutti_units::Calls {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.off_context_calls(),
            Hosting::OutOfProcess(served) => served.calls.off_context_calls(),
        }
    }

    /// How many calls of the plugin into a host callback panicked, over the
    /// plugin's life; the plugin's `panicked_callbacks`. A served
    /// plugin's is the server's, as it last told. Not for the audio thread.
    pub fn panicked_callbacks(&self) -> tutti_units::Calls {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.panicked_callbacks(),
            Hosting::OutOfProcess(served) => served.calls.panicked_callbacks(),
        }
    }

    /// How many of the plugin's own log lines were lost before the node could
    /// log them, over the plugin's life: the plugin's
    /// `log_lines_lost`. There are two counted losses of a line.
    /// This one is the plugin's side: a full queue between the plugin and its
    /// block, a line the host could not take, a line logged where the host
    /// only counts. The other is the graph's: a node call has four record
    /// slots, shared with the node's causes, and a line past them is counted
    /// in the executor's log loss (`Io::log_line`), which routinely happens
    /// in a block cut into pieces that each carry lines. Not for the audio
    /// thread.
    pub fn log_lines_lost(&self) -> tutti_units::Losses {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.log_lines_lost(),
            Hosting::OutOfProcess(served) => served.calls.log_lines_lost(),
        }
    }

    // ---- State and presets (main thread) ----------------------------------

    /// Restores a blob produced by [`save_state`](Self::save_state): a
    /// question answered when the plugin replies, as `save_state` is.
    ///
    /// A load that is sent makes the host's parameter writes before it stale
    /// and holds the ones made during it, so none straddles it.
    ///
    /// # Errors
    ///
    /// A [`StateError`] when nothing was sent (a lost plugin, a state too large,
    /// a full queue): the host's writes are as they were. In the answer, a
    /// [`StateError`] if the state was not applied. A plugin declining a
    /// chunk ([`StateError::Rejected`]) is routine: it happens when a state
    /// saved by an older build is loaded into a newer one, when a file is
    /// truncated, or when a chunk from a different plugin is fed in. Report it
    /// to the user rather than leaving the plugin silently at defaults.
    pub fn load_state(&self, data: &[u8]) -> Result<Answer<Result<(), StateError>>, StateError> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.load_state(data),
            Hosting::OutOfProcess(served) => served.calls.load_state(data),
        }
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

    /// Every preset the plugin advertises, in its own order: the list is read
    /// once at load, in both hostings, and no host reports a change of it.
    ///
    /// An empty list is a format that cannot enumerate (CLAP) as much as a
    /// plugin with none; [`preset_support`](Self::preset_support) tells them
    /// apart.
    ///
    /// # Errors
    ///
    /// [`PresetError::Lost`] when the plugin is gone.
    pub fn presets(&self, main: MainThreadMarker) -> Result<Vec<PluginPreset>, PresetError> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.presets(main),
            Hosting::OutOfProcess(served) => served.calls.presets(main),
        }
    }

    /// Asks the plugin to load a preset, by an id [`presets`](Self::presets)
    /// produced (or, for CLAP, a path id): a
    /// question answered when the plugin replies, as
    /// [`load_state`](Self::load_state) is, with the host's earlier writes made
    /// stale once it is sent.
    ///
    /// # Errors
    ///
    /// [`PresetError::Lost`] when the plugin is gone, [`PresetError::Busy`] when
    /// the queue is full: nothing was sent. In the answer, what the plugin
    /// answered. On any error leave the UI selection where it was.
    pub fn load_preset(
        &self,
        id: &PresetId,
    ) -> Result<Answer<Result<(), PresetError>>, PresetError> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.load_preset(id),
            Hosting::OutOfProcess(served) => served.calls.load_preset(id),
        }
    }

    /// The preset the plugin considers current, when it will say. `None` means
    /// the format has no query for it, the plugin declined, or it is lost —
    /// never "the first one". See [`PresetId`].
    pub fn current_preset(&self, main: MainThreadMarker) -> Option<PresetId> {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.current_preset(main),
            Hosting::OutOfProcess(served) => served.calls.current_preset(main),
        }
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
        let opened = match &self.hosting {
            Hosting::InProcess(plugin) => plugin.open_editor(main, parent, scale),
            Hosting::OutOfProcess(served) => served.calls.open_editor(main, parent, scale),
        }?;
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
        let opened = match &self.hosting {
            Hosting::InProcess(plugin) => plugin.open_floating_editor(main),
            Hosting::OutOfProcess(served) => served.calls.open_floating_editor(main),
        }?;
        self.editor_open.store(true, Ordering::Relaxed);
        Ok(opened)
    }

    /// Which plugin instance this handle reaches ([`InstanceId`]): the same for
    /// a clone of it, and another for any handle made by loading a plugin
    /// again.
    #[must_use]
    pub fn instance(&self) -> InstanceId {
        self.instance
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
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.set_editor_scale(main, scale),
            Hosting::OutOfProcess(served) => served.calls.set_editor_scale(main, scale),
        }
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
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.editor_key(main, event),
            Hosting::OutOfProcess(served) => served.calls.editor_key(main, event),
        }
    }

    /// Closes the editor, if one is open.
    ///
    /// A no-op for a plugin without an editor open, so a caller tearing a
    /// window down need not first ask whether there was one. Returns `&Self`
    /// for chaining with the other editor calls.
    pub fn close_editor(&self, main: MainThreadMarker) -> &Self {
        self.editor_open.store(false, Ordering::Relaxed);
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.close_editor(main),
            Hosting::OutOfProcess(served) => served.calls.close_editor(main),
        };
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
        match &self.hosting {
            Hosting::InProcess(plugin) => {
                service_now(
                    |out| plugin.editor_wakeups(main, out),
                    |ready, now| plugin.editor_wake(main, ready, now),
                );
                plugin.editor_idle(main);
            }
            Hosting::OutOfProcess(served) => {
                let calls = &served.calls;
                service_now(
                    |out| calls.editor_wakeups(main, out),
                    |ready, now| calls.editor_wake(main, ready, now),
                );
                calls.editor_idle(main);
            }
        }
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
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.set_editor_size(main, requested),
            Hosting::OutOfProcess(served) => served.calls.set_editor_size(main, requested),
        }
    }

    /// What this editor supports: resizing, DPI scaling and the rest.
    /// [`EditorCapabilities::default`] when the plugin is lost.
    pub fn editor_capabilities(&self, main: MainThreadMarker) -> EditorCapabilities {
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.editor_capabilities(main),
            Hosting::OutOfProcess(served) => served.calls.editor_capabilities(main),
        }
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
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.poll_editor_resize_request(main),
            Hosting::OutOfProcess(served) => served.calls.poll_editor_resize_request(main),
        }
    }

    // ---- Automation-state convenience --------------------------------------

    /// Writes the plugin's own bypass, `true` bypassed and `false` processing.
    ///
    /// **The node's mode owns the plugin's bypass.** A node whose plugin has one
    /// ([`PluginWiring::own_bypass`], claimed only where the host can read it
    /// back) declares [`Shape::own_bypass`](tutti_graph_node::Shape::own_bypass),
    /// so the executor leaves it running in
    /// `NodeMode::Bypassed`: the session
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
    /// update UI feedback. `Ok` says the announcement was accepted, from any
    /// thread and at once: an in-process plugin is told on its main thread (by
    /// one job at the owner's next tick off it, with the newest mode asked), a
    /// served one through its command queue. A plugin with the channel accepts
    /// the mode even when it has no parameter to tell it to (CLAP names the
    /// level per parameter); none is refused after the call.
    ///
    /// # Errors
    ///
    /// [`AutomationModeError::PluginDead`] when the plugin is lost,
    /// [`Unsupported`](AutomationModeError::Unsupported) when it carries no
    /// automation-state channel ([`Features::AUTOMATION_STATE`] clear), and
    /// [`Dropped`](AutomationModeError::Dropped) when an out-of-process
    /// plugin's command queue was full.
    pub fn set_automation_mode(&self, mode: AutomationMode) -> Result<(), AutomationModeError> {
        if self.is_crashed() {
            return Err(AutomationModeError::PluginDead);
        }
        if !self.loaded.features.contains(Features::AUTOMATION_STATE) {
            return Err(AutomationModeError::Unsupported {
                format: self.descriptor.class.format_name().to_owned(),
            });
        }
        match &self.hosting {
            Hosting::InProcess(plugin) => {
                plugin.set_automation_mode(mode);
                Ok(())
            }
            Hosting::OutOfProcess(served) => served.calls.set_automation_mode(mode),
        }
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
        match &self.hosting {
            Hosting::InProcess(plugin) => plugin.set_track_info(main, info),
            Hosting::OutOfProcess(served) => served.calls.set_track_info(main, info),
        }
    }

    /// The plugin's wiring read now ([`tutti_plugin_types::Driven::wiring`]), so a table it
    /// re-declared ([`tutti_plugin_types::Driven::rebuild_midi_mapping`]) shows;
    /// [`loaded`](Self::loaded) stays the copy read at load. The load copy when
    /// the plugin is lost.
    pub fn wiring(&self, main: MainThreadMarker) -> PluginWiring {
        match &self.hosting {
            Hosting::InProcess(plugin) => {
                plugin.wiring(main).unwrap_or_else(|| self.loaded.clone())
            }
            Hosting::OutOfProcess(served) => {
                tutti_plugin_types::Driven::wiring(&served.calls, main)
            }
        }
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
        let (a, b, c) = (f.clone(), f.clone(), f);
        Subscription::all([
            self.param_sink
                .subscribe(move |e| a(PluginSignal::Param(e))),
            self.refresh_sink
                .subscribe(move |e| b(PluginSignal::Refresh(e))),
            self.invalidate_sink
                .subscribe(move |e| c(PluginSignal::Invalidate(e))),
        ])
    }
}

#[cfg(test)]
mod off_main_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_plugin_types::fake::{FakeLoaded, FakePlugin};
    use tutti_plugin_types::{PluginPreset, PresetId};
    use tutti_units::ParamId;

    /// The node of the fake, prepared and driven by hand.
    type Unit = tutti_node_contract::Direct<crate::PluginNode<FakeLoaded>>;

    /// A handle over a fake plugin, loaded in process through
    /// [`load_client`](crate::load_client): the fake's knobs, and the node the
    /// handle's plugin is shared with. A call off the main thread is answered by
    /// a thread that stands in for the main thread's tick.
    fn fake() -> (PluginHandle, FakePlugin, Unit) {
        let (handle, plugin, client) = crate::test_fake::load_fake(|_| {});
        let unit = Unit::new(
            client.bind(tutti_fixtures::tempo()),
            tutti_units::SampleRate::SR_48K,
            64,
        );
        (handle, plugin, unit)
    }

    /// Loses the plugin: a latency query that panics, which the plugin's
    /// restart reaches over blocks of the node and ticks of the main thread.
    fn lose(handle: &PluginHandle, plugin: &FakePlugin, unit: &mut Unit) {
        plugin.panic_in_latency(true);
        assert!(tutti_plugin_types::Request::LatencyChanged.raise(plugin.request_flags()));
        for _ in 0..8 {
            unit.block();
            handle.editor_idle(tutti_fixtures::main_thread());
            if handle.is_crashed() {
                return;
            }
        }
        panic!("the plugin was not lost: {:?}", handle.status());
    }

    /// A plugin's preset support is what its capability report says.
    #[test]
    fn preset_support_is_what_the_capability_report_says() {
        let (mut handle, _plugin, _unit) = fake();
        let mut loaded = PluginWiring::default();
        loaded.probed =
            tutti_plugin_types::Features::PRESET_LIST | tutti_plugin_types::Features::PRESET_LOAD;
        loaded.features = loaded.probed;
        handle.loaded = loaded;
        assert_eq!(handle.preset_support(), PresetSupport::Full);
        handle.loaded = PluginWiring::default();
        assert_eq!(handle.preset_support(), PresetSupport::None);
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
        let (handle, plugin, _unit) = fake();
        for answer in [
            Ok(()),
            Err(PresetError::Unsupported),
            Err(PresetError::Unlisted),
            Err(PresetError::Refused),
        ] {
            plugin.answer_preset_load(answer.clone());
            assert_eq!(
                tutti_fixtures::block_on(handle.load_preset(&id).expect("sent")),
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
        let (handle, plugin, _unit) = fake();
        assert_eq!(handle.presets(main), Ok(Vec::new()));
        plugin.with_presets(listed.clone());
        assert_eq!(
            handle.presets(main),
            Ok(listed),
            "the handle must not reorder or renumber what the plugin listed"
        );
    }

    /// What a track the host tells the plugin comes to is told by the handle:
    /// what the plugin's own control answered (`Yes` and `Dropped` each by
    /// itself), and `Disconnected` for a plugin that is lost.
    #[test]
    fn set_track_info_says_yes_dropped_or_plugin_dead_each_by_itself() {
        let main = tutti_fixtures::main_thread();
        let info = TrackInfo::default();
        let (handle, plugin, mut unit) = fake();
        assert_eq!(handle.set_track_info(main, &info), Ok(()));
        plugin.answer_track_info(Err(PushError::Full));
        assert_eq!(handle.set_track_info(main, &info), Err(PushError::Full));
        lose(&handle, &plugin, &mut unit);
        assert_eq!(
            handle.set_track_info(main, &info),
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
}
