//! The control surface of a CLAP plugin in the shared vocabulary, implemented
//! by [`ClapLoaded`] and, through [`Wraps`] with the writes and edits an
//! activation redirects, by [`ClapController`].

use std::path::Path;
use tutti_platform::Instant;
use tutti_plugin_types::MainThreadMarker;

use tutti_plugin_ipc_ffi::FdId;
use tutti_plugin_types::features::probed;
use tutti_plugin_types::{
    AutomationMode, BusRole, BypassWrite, ChannelLayout, ClapFeature, ContentScale, Control,
    Driven, EditPasses, EditorOpened, EditorPresence, EditorWindow, Features, Layout, ModeTold,
    OwnBypass, ParamAccess, ParamEdit, ParamFlags, ParamMapping, ParamWriteError, ParameterInfo,
    PluginBus, PluginBuses, PluginClass, PluginDescriptor, PluginError, PluginResult, PluginTail,
    PluginWiring, PresetError, PresetId, ProcessWake, RenderMode, RenderModeSupport, Request,
    RescanScope, Samples, StateUse, TimerId, TrackInfo, Widths, WindowHandle, Wraps, Writes,
    bypass_parameter, write_bypass_parameter,
};
use tutti_rt::PushError;
use tutti_units::Normalized;
use tutti_units::ParamId;

use super::ClapLoaded;
use super::controller::ClapController;
use super::lifecycle::plugin_error;
use crate::events::ParamBounds;
use crate::types::{AudioPortFlags, ParamAutomationState, PluginInfo};

/// What the two editor answers mean for the three capability bits.
#[derive(Debug, PartialEq, Eq)]
struct EditorBits {
    /// `Features::EDITOR` — is there a UI at all?
    has_editor: bool,
    /// Whether `Features::EDITOR_RESIZE` may be set, subject to the plugin's
    /// own resize hints.
    resize_allowed: bool,
    /// `Features::EDITOR_FLOATING` — does the plugin own the window?
    floating: bool,
}

/// Resolve the two editor answers into the three bits that depend on them.
///
/// CLAP asks about editors twice — once for embedded, once for floating — and
/// each bit wants a different combination:
///
/// - **`Features::EDITOR` is the union.** It means "this plugin has a UI", and
///   a floating-only plugin has one. Reporting only the embedded answer is what
///   made such a plugin look editor-less, so the DAW drew no button for a UI it
///   could have shown.
/// - **`Features::EDITOR_RESIZE` is embedded-only.** `can_resize`,
///   `adjust_size` and `set_size` are all marked `[main-thread & !floating]` in
///   `ext/gui.h`; a floating window is the plugin's to size. Advertising a
///   resize path for one would announce a capability nothing can drive.
/// - **`Features::EDITOR_FLOATING` is "embedding is not available".** Set only
///   when the plugin floats *and cannot embed* — a plugin supporting both is
///   hosted embedded, because that gives the host control over placement and
///   keeps the editor inside the session's window management. Floating is the
///   fallback for plugins with no choice, not a preference to honour.
///
/// That last rule is why `prefers_floating()` is not consulted here.
/// `ext/gui.h:113` calls the preference a hint the host has no obligation to
/// honour, and a host that floated every plugin asking to would scatter windows
/// it can no longer place, size or stack.
fn editor_bits(embeddable: bool, floating: bool) -> EditorBits {
    EditorBits {
        has_editor: embeddable || floating,
        resize_allowed: embeddable,
        floating: floating && !embeddable,
    }
}

/// The catalog descriptor from CLAP factory info, carrying its feature tags
/// verbatim as the native class.
pub(super) fn descriptor_of(info: &PluginInfo, editor: EditorPresence) -> PluginDescriptor {
    PluginDescriptor {
        name: info.name.clone(),
        vendor: info.vendor.clone(),
        version: info.version.clone(),
        class: PluginClass::Clap {
            features: info
                .features
                .iter()
                .map(|f| ClapFeature::parse(f))
                .collect(),
        },
        editor,
        measured: None,
        widths: None,
    }
}

impl ClapLoaded {
    /// The declared bounds of `id` when the host may write it: a read-only
    /// parameter "can't be changed by the host" (`params.h`), and an id the
    /// plugin does not declare has no range to write against.
    fn writable_bounds(&self, id: ParamId) -> Result<ParamBounds, ParamWriteError> {
        let bounds = self.parameter_bounds(id);
        ParamWriteError::check(id, bounds.map(|b| ParamAccess::reported(b.read_only)))?;
        bounds.ok_or(ParamWriteError::Undeclared(id))
    }

    /// The descriptor for this plugin as loaded: its factory info, with whether
    /// it has an editor measured from the plugin itself.
    pub(crate) fn measured_descriptor(&self, main: MainThreadMarker) -> PluginDescriptor {
        let bits = editor_bits(self.has_editor(main), self.has_floating_editor(main));
        PluginDescriptor {
            widths: Some(Widths::new(self.audio.supports_f64)),
            ..descriptor_of(&self.info, EditorPresence::measured(bits.has_editor))
        }
    }

    /// The descriptor with the editor measured, asking the plugin the first time.
    fn measured(&self, main: MainThreadMarker) -> &PluginDescriptor {
        self.descriptor
            .get_or_init(|| self.measured_descriptor(main))
    }

    /// What the plugin declares on its audio ports now: per port, its width,
    /// what `clap.surround` says (`None` for a port the plugin will not answer
    /// for: no extension, or no `get_channel_map`) and its role.
    pub fn layout(&self, main: MainThreadMarker) -> Layout {
        Layout {
            inputs: self.buses(main, true),
            outputs: self.buses(main, false),
        }
    }

    /// One direction's buses, read off the CLAP `audio-ports` extension (e.g.
    /// a stereo main and a mono aux). A port flagged
    /// [`MAIN`](AudioPortFlags::MAIN) is [`BusRole::Main`], any other
    /// [`BusRole::Aux`]: CLAP marks no port a sidechain. The list stops at
    /// the first index `get` refuses, as the port table does, so a bus here is
    /// the port at its index. A plugin without the extension (no ports) is
    /// read as its aggregate total on a single main bus; none at all stays
    /// none.
    fn buses(&self, main: MainThreadMarker, is_input: bool) -> PluginBuses {
        let count = self.audio_port_count(main, is_input);
        let buses: PluginBuses = (0..count)
            .map_while(|i| {
                let port = self.audio_port_info(main, i, is_input)?;
                let role = if port.flags.contains(AudioPortFlags::MAIN) {
                    BusRole::Main
                } else {
                    BusRole::Aux
                };
                let bus = PluginBus::new(port.layout, role);
                Some(match self.surround_topology(main, is_input, i) {
                    Some(topology) => bus.placed(topology),
                    None => bus,
                })
            })
            .collect();
        if !buses.is_empty() {
            return buses;
        }
        let total = if is_input {
            self.ports.input_channel_total()
        } else {
            self.ports.output_channel_total()
        };
        match u16::try_from(total) {
            Ok(0) | Err(_) => PluginBuses::new(),
            Ok(n) => vec![PluginBus::main(ChannelLayout::from(n))],
        }
    }

    /// The capabilities this plugin has, as the shared vocabulary names them.
    fn features(&self, main: MainThreadMarker) -> Features {
        let bits = editor_bits(self.has_editor(main), self.has_floating_editor(main));
        let editor_resizable =
            bits.resize_allowed && self.editor_capabilities(main).resize.resizable;
        let has_note_in = self.note_port_count(main, true) > 0;
        let has_note_out = self.note_port_count(main, false) > 0;

        let mut features = Features::empty();
        features.set(Features::MIDI_IN, has_note_in);
        features.set(Features::MIDI_OUT, has_note_out);
        features.set(Features::EDITOR, bits.has_editor);
        features.set(Features::EDITOR_RESIZE, editor_resizable);
        features.set(Features::EDITOR_FLOATING, bits.floating);
        // CLAP always carries transport, sample-accurate param automation, and
        // the full note-expression dimension set (see build_clap_transport /
        // PARAM_VALUE events / CLAP_EVENT_NOTE_EXPRESSION). No sequencer context
        // (the CLAP spec defines no chord/scale events).
        features.insert(Features::TRANSPORT);
        features.insert(Features::PARAM_AUTOMATION);
        features.set(Features::NOTE_EXPRESSION, has_note_in);
        // `PRESET_LIST` stays out of `probed::CLAP`: enumeration lives in the
        // preset-discovery extension, which is factory-level and unbound here,
        // so only the load half is answered.
        features.set(Features::PRESET_LOAD, self.supports_preset_load());
        features.set(
            Features::AUTOMATION_STATE,
            self.plugin.supports_param_indication(),
        );
        // The format the plugin runs at: 64-bit only while activated as such.
        features.set(Features::F64_AUDIO, self.audio.f64_active);
        features.set(
            Features::RENDER_MODE,
            self.render_mode_support(main) != RenderModeSupport::Unsupported,
        );
        features
    }

    /// The tail figure; a plugin without `clap.tail` has not answered, which is
    /// not the `None` a plugin answering 0 gives.
    fn tail_figure(&self, main: MainThreadMarker) -> PluginTail {
        self.tail_samples(main)
            .map_or(PluginTail::Unknown, PluginTail::from_clap_samples)
    }

    /// Only what the plugin raised since the last take, with no timer or
    /// descriptor polled. For the second look after main-thread work that may
    /// itself have asked for more.
    pub fn take_raised(&self, out: &mut Vec<Request>) {
        out.extend(tutti_plugin_types::taken(&self.host_state.requests));
        self.take_transport(out);
    }

    /// The transport requests the plugin made since the last take, oldest
    /// first.
    fn take_transport(&self, out: &mut Vec<Request>) {
        let mut asked = Vec::new();
        self.host_state.transport.drain_into(&mut asked);
        out.extend(asked.into_iter().map(Request::Transport));
    }

    /// [`Driven::take_requests`]: what the plugin raised from any thread, and
    /// the timers and descriptors a [`wake`](EditorWindow::wake) latched since
    /// the last take, as requests for the lifecycle to serve.
    pub(crate) fn take_requests_now(&mut self, main: MainThreadMarker, out: &mut Vec<Request>) {
        // `gui.closed` is `[thread-safe]` and the plugin may raise it from its
        // own window thread, while `gui.destroy` is the main thread's: this
        // pass is where it is acknowledged (`ext/gui.h`: "the host must call
        // clap_plugin_gui->destroy()"), so a floating editor the user closed
        // is destroyed and the next open starts clean.
        if self.host_state.take(&self.host_state.gui.closed) {
            self.destroy_editor(main);
        }
        // `params.request_flush`: the plugin has values to hand the host
        // outside a block. An active plugin hands them over in its next
        // `process` (the flush would take the audio claim from the block), so
        // the request wakes the block; an inactive one is flushed here, and
        // the events its flush outputs are dropped: only a block's output
        // reaches the reports (`ClapProcessor::report_edits`), and an
        // inactive plugin has no block.
        if self.host_state.take(&self.host_state.flush_requested) {
            if self.flags.active {
                if let Some(wake) = self.host_state.process_wake.get() {
                    wake.raise();
                }
            } else {
                let _ = self.flush_params(main, Vec::new());
            }
        }
        out.extend(tutti_plugin_types::taken(&self.host_state.requests));
        self.take_transport(out);
        out.extend(
            self.woken
                .timers
                .drain(..)
                .map(|id| Request::Timer(TimerId(id))),
        );
        out.extend(
            self.woken
                .announce
                .drain(..)
                .filter_map(|fd| FdId::new(fd).map(Request::Fd)),
        );
    }
}

impl Driven for ClapLoaded {
    /// The wiring read from the plugin now. Latency is read only while the
    /// plugin is active, which is when CLAP lets it change; a loaded plugin
    /// reports none.
    fn wiring(&self, main: MainThreadMarker) -> PluginWiring {
        self.measured(main);
        let layout = self.layout(main);
        let params = self.parameter_list(main);
        let latency_samples = if self.flags.active {
            self.latency_samples(main)
        } else {
            Samples::new(0)
        };
        PluginWiring {
            inputs: layout.inputs,
            outputs: layout.outputs,
            latency_samples,
            tail: self.tail_figure(main),
            features: self.features(main),
            probed: probed::CLAP,
            own_bypass: bypass_parameter(&params).map(OwnBypass::Parameter),
            assignments: Vec::new(),
            assignments_applied: tutti_plugin_types::MidiMapApplied::Host,
            note_names: self.declared_note_names(main),
            param_groups: super::params::module_groups(&params),
        }
    }

    fn run_main_thread(&mut self, main: MainThreadMarker) {
        self.on_main_thread(main);
    }

    fn run_timer(&mut self, main: MainThreadMarker, id: TimerId) {
        self.fire_timer(main, id.0);
    }

    fn service_fd(&mut self, main: MainThreadMarker, id: FdId) {
        self.fire_fd(main, id.get());
    }

    /// Everything one main-thread pass turns into the core's requests: what
    /// the plugin asked for from any thread, the timers that are due and the
    /// descriptors that are ready. Appended to `out`; call it between blocks on
    /// the thread that loaded the plugin, as often as the host ticks (a timer's
    /// period is at best that fine).
    ///
    /// It is cheap when there is nothing to do, so it can run on every pass of
    /// a real-time-priority thread: the word is one atomic, and the clock is
    /// read only while a timer or a descriptor is registered. The timers lock
    /// is taken only once the earliest deadline has passed, and the descriptors
    /// are polled at most once per 5 ms.
    ///
    /// Timers and callbacks are served only while the host keeps calling this
    /// and feeding the requests to the core: a loop that blocks waiting for the
    /// next message serves none until one arrives.
    fn take_requests(&mut self, main: MainThreadMarker, out: &mut Vec<Request>) {
        self.take_requests_now(main, out);
    }

    /// `Live` with `clap.render` (`render.set` is a main-thread call on an
    /// active plugin), `Unsupported` without: the extension is optional, and a
    /// plugin whose rendering does not depend on the mode leaves it out.
    fn render_mode_support(&self, _main: MainThreadMarker) -> RenderModeSupport {
        if self.plugin.supports_render() {
            RenderModeSupport::Live
        } else {
            RenderModeSupport::Unsupported
        }
    }

    /// Switches between real-time and offline rendering per `CLAP_EXT_RENDER`.
    /// [`Unsupported`](tutti_plugin_types::ModeAnswer::Unsupported) when the
    /// plugin has no `clap.render`,
    /// [`Refused`](tutti_plugin_types::ModeAnswer::Refused) when it refused.
    fn set_render_mode(&mut self, main: MainThreadMarker, mode: RenderMode) -> ModeTold {
        ModeTold::Answered(self.tell_mode(main, mode))
    }

    /// What the plugin's `request_process` raises: CLAP's `SLEEP` status is
    /// the plugin's word that it needs no `process` until it asks.
    fn bind_wake(&self, wake: ProcessWake) {
        let _ = self.host_state.process_wake.set(wake);
    }

    fn latency(&self, main: MainThreadMarker) -> Samples {
        self.latency_samples(main)
    }

    fn tail(&self, main: MainThreadMarker) -> PluginTail {
        self.tail_samples(main)
            .map_or(PluginTail::Unknown, PluginTail::from_clap_samples)
    }
}

impl EditPasses for ClapLoaded {
    /// A rescan of the parameters' info or of everything reads the table
    /// again; the Processor's ranges are the Controller's to republish.
    fn rescan_parameters(&mut self, main: MainThreadMarker, scope: RescanScope) {
        if matches!(scope, RescanScope::Info | RescanScope::All) {
            self.params.refresh(main, &self.plugin);
        }
    }

    /// Nothing: CLAP reports the edits a plugin's own editor makes in the
    /// block's `ProcessOutput`.
    fn take_reported_edits(&mut self, _main: MainThreadMarker, _out: &mut Vec<ParamEdit>) {}

    /// The events [`flush_params`](ClapLoaded::flush_params) output past its
    /// room. CLAP reports the edits a plugin's own editor makes in the block's
    /// `ProcessOutput`, not through a queue that can drop them.
    fn dropped_reported_edits(&self) -> u64 {
        self.flush_lost
    }
}

impl Writes for ClapLoaded {
    fn set_bypassed(&mut self, main: MainThreadMarker, bypassed: bool) -> BypassWrite {
        write_bypass_parameter(self, main, bypassed).unwrap_or(BypassWrite::NoOwnBypass)
    }

    /// None: a loaded CLAP plugin is written at the call (`params.flush`); the
    /// writes the Processor holds are its Controller's ([`Wraps::pending`]).
    fn pending(&mut self) -> Vec<(ParamId, Normalized)> {
        Vec::new()
    }

    /// Applied now, as a flushed `PARAM_VALUE` event. CLAP events carry the
    /// plain value, so the declared range denormalizes it.
    fn set_parameter(
        &mut self,
        main: MainThreadMarker,
        id: ParamId,
        value: Normalized,
    ) -> Result<(), ParamWriteError> {
        let bounds = self.writable_bounds(id)?;
        self.set_plain_value(main, id.get(), bounds.plain(value));
        Ok(())
    }

    fn load_state(
        &mut self,
        main: MainThreadMarker,
        bytes: &[u8],
        state_use: StateUse,
    ) -> PluginResult<()> {
        self.set_state_with_context(main, bytes, state_use.into())
            .map_err(plugin_error)
    }

    /// Loads the preset a [`PresetId::Location`] names, via
    /// `CLAP_EXT_PRESET_LOAD`.
    ///
    /// That is the only shape CLAP can address: the extension's
    /// `from_location` takes a filesystem path and nothing else. A `Number` or
    /// `Program` names no CLAP preset and is refused rather than coerced; there
    /// is no number to coerce it *to*, which is why the id is opaque.
    ///
    /// CLAP cannot enumerate: discovery lives in the factory-level
    /// preset-discovery extension, which this host does not bind, so `presets`
    /// keeps its empty default. That is not the same claim as an empty list from
    /// AU: `Features::PRESET_LIST` is *unprobed* for CLAP.
    fn load_preset(&mut self, main: MainThreadMarker, id: &PresetId) -> Result<(), PresetError> {
        let path = preset_path(id).ok_or(PresetError::Unsupported)?;
        self.load_preset_file(main, path)
    }
}

impl Control for ClapLoaded {
    /// A count that never moves: CLAP's Processor counts the writes it refuses in its blocks.
    fn refused_edits(&self) -> tutti_rt::Tally<u64> {
        tutti_rt::tally()
    }

    /// The editor is measured from the plugin on the first ask that holds a
    /// `MainThreadMarker` (`wiring`, or this one on the main thread); a thread that
    /// holds none before then gets the unmeasured descriptor
    /// ([`EditorPresence::Unknown`]) and measures nothing.
    fn info(&self) -> &PluginDescriptor {
        if let Some(measured) = self.descriptor.get() {
            return measured;
        }
        match MainThreadMarker::new() {
            Some(main) => self.measured(main),
            None => &self.unmeasured,
        }
    }

    fn parameters(&self, main: MainThreadMarker) -> Vec<ParameterInfo> {
        self.parameter_list(main)
    }

    fn parameter_count(&self, main: MainThreadMarker) -> usize {
        ClapLoaded::parameter_count(self, main)
    }

    /// `param-indication.set_automation` for every automatable parameter: the
    /// mode is the plugin's whole, and CLAP names automation per parameter.
    /// A plugin without `clap.param-indication` is not told (`false`), and
    /// neither is one with no automatable parameter: `true` is that at least one
    /// parameter was told.
    fn set_automation_state(&mut self, main: MainThreadMarker, mode: AutomationMode) -> bool {
        if !self.plugin.supports_param_indication() {
            return false;
        }
        let state = ParamAutomationState::from(mode);
        let mut told = false;
        for info in self.parameter_list(main) {
            if info.flag(ParamFlags::AUTOMATABLE) == Some(true) {
                self.set_param_automation(main, info.id().get(), state, None);
                told = true;
            }
        }
        told
    }

    /// What the plugin's `track-info.get` answers from now on; the plugin is
    /// told (`track-info.changed`) when it differs from the last. A plugin
    /// without `clap.track-info` is told nothing, and its host callback still
    /// answers.
    fn set_track_info(
        &mut self,
        main: MainThreadMarker,
        info: &TrackInfo,
    ) -> Result<(), PushError> {
        {
            let mut held = self.host_state.track.info.lock();
            if held.as_ref() == Some(info) {
                return Ok(());
            }
            *held = Some(info.clone());
        }
        self.plugin.track_info_changed(main);
        Ok(())
    }

    /// Normalized `0..=1`; CLAP has no normalization concept, so the plugin
    /// answers in its plain range and the declared bounds map it back.
    fn parameter(&self, main: MainThreadMarker, id: ParamId) -> Option<Normalized> {
        let plain = self.plain_value(main, id.get())?;
        Some(self.parameter_bounds(id)?.normalized(plain))
    }

    /// From the declared bounds, which carry the read-only flag.
    fn parameter_writable(
        &self,
        _main: MainThreadMarker,
        id: ParamId,
    ) -> Result<(), ParamWriteError> {
        self.writable_bounds(id).map(|_| ())
    }

    /// Plain from [`ParamBounds`]'s [`ParamMapping`], which CLAP's own range
    /// owns (stepped values on their integer). `None` for an id the plugin does
    /// not declare.
    fn parameter_plain(
        &self,
        _main: MainThreadMarker,
        id: ParamId,
        value: Normalized,
    ) -> Option<f64> {
        Some(self.parameter_bounds(id)?.plain(value))
    }

    /// The inverse, [`ParamMapping::normalized`].
    fn parameter_normalized(
        &self,
        _main: MainThreadMarker,
        id: ParamId,
        plain: f64,
    ) -> Option<Normalized> {
        Some(self.parameter_bounds(id)?.normalized(plain))
    }

    /// The plugin's own display string. `value_to_text` takes a plain value, so
    /// the same range conversion `set_parameter` applies is applied here.
    fn parameter_text(
        &self,
        main: MainThreadMarker,
        id: ParamId,
        value: Normalized,
    ) -> Option<String> {
        let plain = self.parameter_bounds(id)?.plain(value);
        self.value_to_text(main, id.get(), plain)
    }

    /// The inverse, re-normalized so the result round-trips into
    /// [`set_parameter`](Self::set_parameter).
    fn parameter_value_from_text(
        &self,
        main: MainThreadMarker,
        id: ParamId,
        text: &str,
    ) -> Option<Normalized> {
        let plain = self.text_to_value(main, id.get(), text)?;
        Some(self.parameter_bounds(id)?.normalized(plain))
    }

    /// `state-context` for the context `state_use` names when the plugin has
    /// it, plain `state` when not.
    fn save_state(&mut self, main: MainThreadMarker, state_use: StateUse) -> PluginResult<Vec<u8>> {
        self.state_with_context(main, state_use.into())
            .map_err(plugin_error)
    }

    /// The `[main-thread]` callbacks the plugin made from another thread,
    /// which the host refused (`HostCallbacks::refused_off_thread_call`).
    fn refused_off_thread_calls(&self) -> tutti_units::Calls {
        tutti_units::Calls::new(self.host_state.refused_off_thread.get())
    }

    /// The plugin's calls into a host callback that panicked, each contained.
    fn panicked_callbacks(&self) -> tutti_units::Calls {
        self.host_state.panicked_callbacks.get()
    }

    /// The plugin's `clap.log` lines the host lost before a node could log
    /// them: a full ring, a refused or dead writer claim, and the lines of a
    /// served pool task, which are only counted.
    fn log_lines_lost(&self) -> tutti_units::Losses {
        tutti_units::Losses::lost(self.host_state.lines.lost())
    }
}

impl EditorWindow for ClapLoaded {
    /// Whether [`open_editor`](EditorWindow::open_editor) can actually embed an editor.
    ///
    /// Not just "is there a `clap.gui` vtable?": a plugin may expose the
    /// extension but omit `create`, or support only a floating window. Both are
    /// legal CLAP and both make `embed_editor_sequence` fail, so both answer
    /// `false` here.
    ///
    /// **This is the embedded question only, and it is not "has an editor".**
    /// A floating-only plugin has a perfectly good editor that this returns
    /// `false` for — ask [`has_floating_editor`](Self::has_floating_editor) for
    /// the other half. A caller deciding whether to show a UI at all wants the
    /// union; one deciding whether it can *embed* wants this. Feeding only this
    /// into `Features::EDITOR` is what made floating-only plugins report no
    /// editor at all.
    ///
    /// Deliberately does not create a GUI to find out. `is_api_supported` is a
    /// side-effect-free predicate; `create` allocates the plugin's real GUI
    /// resources. So a plugin whose `is_api_supported` says yes and whose
    /// `create` then fails still reports `true` here; that surfaces as
    /// [`open_editor`](EditorWindow::open_editor)'s error. An absent `is_api_supported`
    /// is not a refusal — the same reading `embed_editor_sequence` uses.
    fn has_editor(&self, main: MainThreadMarker) -> bool {
        self.plugin.has_editor(main)
    }

    /// Creates the plugin editor and embeds it into the given native `parent`
    /// window, whose backing-store scale is `scale`, returning the editor's
    /// initial size, in the unit of the window api (physical pixels; logical points on
    /// cocoa).
    ///
    /// Follows the CLAP embed sequence: `is_api_supported` → `create` →
    /// `set_scale(scale)` → `get_size` → `set_parent` → `show`. See
    /// `embed_editor_sequence` for the ordering rationale and for which
    /// window apis take the `set_scale` step (win32 and x11; never cocoa).
    ///
    /// # Errors
    /// [`PluginError::Editor`] if the plugin does not expose a GUI, if the
    /// embedded window API is unsupported, or if `create`/`set_parent` fails.
    fn open_editor(
        &mut self,
        main: MainThreadMarker,
        parent: WindowHandle,
        scale: ContentScale,
    ) -> PluginResult<EditorOpened<dpi::Size>> {
        self.embed_editor(main, parent, scale)
            .map(EditorOpened::new)
            .map_err(plugin_error)
    }

    /// Opens the plugin's own floating window with no transient parent, titled
    /// with the plugin's name: this crate does not hold the host's window, and
    /// `set_transient` is a stacking hint the plugin may ignore anyway. A host
    /// that has both uses
    /// [`open_floating_editor_with`](ClapLoaded::open_floating_editor_with).
    fn open_floating_editor(&mut self, main: MainThreadMarker) -> PluginResult<EditorOpened<()>> {
        let title = std::ffi::CString::new(self.info().name.as_str())
            .unwrap_or_else(|_| c"Plugin Editor".to_owned());
        self.open_floating_editor_with(main, None, &title)
            .map(EditorOpened::new)
            .map_err(plugin_error)
    }

    /// Hides and destroys the plugin editor, if one was opened. Idempotent.
    ///
    /// `gui.hide` is skipped when the plugin reported
    /// `gui.closed(was_destroyed = true)`: that says its window is gone, and
    /// `hide` acts on a window. `gui.destroy` runs either way —
    /// `ext/gui.h` states the host "must call clap_plugin_gui->destroy() to
    /// acknowledge the gui destruction", and the spec's own lifecycle pairs
    /// `destroy` (step 14) with `create` (step 2), so it releases the gui
    /// resources `create` allocated rather than the window that just closed.
    fn close_editor(&mut self, main: MainThreadMarker) {
        self.destroy_editor(main);
    }
    /// Nothing, on purpose: CLAP's editor timers, callbacks and file
    /// descriptors are served by [`take_requests`](Driven::take_requests),
    /// whose requests the shell feeds to `Lifecycle::drive` (`run_timer`,
    /// `run_main_thread`, `service_fd`). A second pass here would take
    /// requests that belong to it.
    fn editor_idle(&mut self, _main: MainThreadMarker) {}

    /// The plugin's descriptors (`posix-fd-support`) and the earliest of its
    /// timers (`timer-support`).
    fn wakeups(&mut self, _main: MainThreadMarker, out: &mut tutti_plugin_types::Wakeups) {
        self.describe_wakeups(out);
    }

    /// Latches what fired for [`take_requests`](Driven::take_requests): the
    /// lifecycle serves it within its budget, so the plugin's `on_fd` and
    /// `on_timer` run where its other main-thread work does.
    fn wake(
        &mut self,
        _main: MainThreadMarker,
        ready: &[tutti_plugin_ipc_ffi::Ready],
        now: Instant,
    ) {
        self.latch_wakeups(ready, now);
    }

    /// What the open editor supports (the inherent [`ClapLoaded::editor_capabilities`]):
    /// the same answer the editor-only instance gives, whatever hosts the plugin.
    fn editor_capabilities(
        &mut self,
        main: MainThreadMarker,
    ) -> tutti_plugin_types::EditorCapabilities {
        ClapLoaded::editor_capabilities(self, main)
    }

    /// `gui.set_scale` through [`ClapLoaded::rescale_editor`]; a logical-pixel
    /// window, a plugin with no `set_scale` or one that refused is
    /// [`ScaleUnsupported`](tutti_plugin_types::EditorError::ScaleUnsupported).
    fn set_editor_scale(
        &mut self,
        main: MainThreadMarker,
        scale: tutti_plugin_types::ContentScale,
    ) -> tutti_plugin_types::PluginResult<()> {
        match ClapLoaded::rescale_editor(self, main, scale) {
            Ok(true) => Ok(()),
            Ok(false) => Err(tutti_plugin_types::PluginError::Editor(
                tutti_plugin_types::EditorError::ScaleUnsupported,
            )),
            Err(e) => Err(plugin_error(e)),
        }
    }

    /// `gui.adjust_size` and `gui.set_size` through [`ClapLoaded::resize_editor`].
    fn set_editor_size(
        &mut self,
        main: MainThreadMarker,
        requested: dpi::Size,
    ) -> PluginResult<dpi::Size> {
        ClapLoaded::resize_editor(self, main, requested).map_err(plugin_error)
    }

    /// The plugin's pending `gui.request_resize`, once
    /// ([`ClapLoaded::take_editor_resize_request`]).
    fn poll_editor_resize_request(&mut self, _main: MainThreadMarker) -> Option<dpi::Size> {
        ClapLoaded::take_editor_resize_request(self)
    }
}

/// The filesystem path an id names, or `None` when it names none.
///
/// A free function so the decision is testable on its own: `load_preset` answers
/// `Unsupported` for `None`, where a plugin that refuses a path answers `Refused`.
fn preset_path(id: &PresetId) -> Option<&Path> {
    match id {
        PresetId::Location(p) => Some(p.as_path()),
        PresetId::Number(_) | PresetId::Program { .. } => None,
    }
}

impl Wraps for ClapController {
    type Plugin = ClapLoaded;

    /// A write goes to the Processor alone: the activated plugin's parameters
    /// are the audio thread's.
    const WRITES_PLUGIN: bool = false;

    fn plugin(&self) -> &ClapLoaded {
        self.loaded()
    }

    fn plugin_mut(&mut self) -> &mut ClapLoaded {
        self.loaded_mut()
    }

    /// What the slots hold that no block has applied.
    fn pending(&mut self) -> Vec<(ParamId, Normalized)> {
        self.pending_edits()
    }

    /// Applied at the head of the Processor's next block: the slot of the
    /// parameter keeps the latest value.
    fn queue_write(&mut self, _main: MainThreadMarker, id: ParamId, value: Normalized) {
        self.queue_edit(id, value);
    }

    /// A `Number` or `Program` id is `Unsupported` without touching the plugin.
    fn load_preset(&mut self, main: MainThreadMarker, id: &PresetId) -> Result<(), PresetError> {
        preset_path(id).ok_or(PresetError::Unsupported)?;
        self.restore_preset(main, id)
    }

    /// The writes queued before the load are stale, voided before it runs.
    fn before_restore(&mut self, _main: MainThreadMarker) {
        self.reset_edits();
    }

    /// What the plugin's `process` told the host of its own parameters, in
    /// order: each output `CLAP_EVENT_PARAM_VALUE` as a change, and
    /// `CLAP_EVENT_PARAM_GESTURE_BEGIN` and `_END` as a gesture's ends, which
    /// carry no value in CLAP.
    fn collect_reports(&mut self, _main: MainThreadMarker, out: &mut Vec<ParamEdit>, _from: usize) {
        self.reported.drain(|edit| out.push(edit));
    }

    fn lost_reports(&self) -> u64 {
        self.reports_dropped
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// An `INFO` or `ALL` rescan changed what the parameters are, so the ranges
    /// the Processor denormalizes against are read again and republished.
    fn republish_ranges(&mut self, _main: MainThreadMarker) {
        let table = self.loaded().params.ranges().clone();
        self.ranges.publish(table);
    }

    fn tick(&mut self, _main: MainThreadMarker) {
        self.reclaim();
    }
}

#[allow(dead_code)]
fn _error_is_used(_: PluginError) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A floating-only plugin reports an editor.
    ///
    /// The user-visible half of the floating-window gap: `Features::EDITOR`
    /// drives whether the DAW offers to open a UI at all, and keying it on the
    /// embedded answer alone hid every floating-only plugin's editor behind a
    /// button that was never drawn.
    #[test]
    fn a_floating_only_plugin_reports_an_editor() {
        assert!(
            editor_bits(false, true).has_editor,
            "floating-only means the plugin has a UI, just not an embeddable one"
        );
    }

    /// ...but does not advertise resize.
    ///
    /// The pair that keeps the union from being applied to both bits. Every
    /// resize entry point is `[!floating]`, so a host acting on this bit for a
    /// floating window would be calling what the spec forbids.
    #[test]
    fn a_floating_only_plugin_does_not_advertise_resize() {
        assert!(
            !editor_bits(false, true).resize_allowed,
            "can_resize/adjust_size/set_size are all !floating — a floating \
             window is the plugin's to size"
        );
    }

    /// Floating is reported only when embedding is *unavailable*.
    ///
    /// The rule that keeps the host in control of its own window management: a
    /// plugin supporting both is embedded, so the session can place, size and
    /// stack it. Reading `EDITOR_FLOATING` as "the plugin would like to float"
    /// instead would scatter windows the host can no longer manage — and
    /// `ext/gui.h:113` explicitly calls the preference a hint the host need not
    /// honour.
    #[test]
    fn floating_is_reported_only_when_embedding_is_unavailable() {
        assert!(
            editor_bits(false, true).floating,
            "floating-only: nothing else is possible, so the host must float it"
        );
        assert!(
            !editor_bits(true, true).floating,
            "supports both: embed it, because that is the mode the host can manage"
        );
        assert!(
            !editor_bits(true, false).floating,
            "embed-only is not floating"
        );
        assert!(
            !editor_bits(false, false).floating,
            "no editor at all is not a floating editor"
        );
    }

    /// An embeddable plugin gets both bits, and a plugin with neither gets none.
    ///
    /// The two ends. Without the second, `editor_bits` returning `(true, true)`
    /// unconditionally would satisfy every other case here.
    #[test]
    fn editor_bits_track_the_plugin() {
        let embed_only = editor_bits(true, false);
        assert!(embed_only.has_editor && embed_only.resize_allowed);

        let both = editor_bits(true, true);
        assert!(
            both.has_editor && both.resize_allowed,
            "supporting both is still embeddable, so resize stays available"
        );

        let neither = editor_bits(false, false);
        assert!(
            !neither.has_editor && !neither.resize_allowed,
            "no editor either way means no editor — this is the case \
             `Features::EDITOR` must still be able to report"
        );
    }

    /// Only a filesystem location names a CLAP preset: the other ids address
    /// nothing here, and are refused rather than coerced.
    ///
    /// Asserted on the guard, so no loaded plugin is needed.
    #[test]
    fn only_a_location_is_a_clap_preset() {
        assert_eq!(
            preset_path(&PresetId::Number(0)),
            None,
            "an AU selector / VST2 index addresses no CLAP preset"
        );
        assert_eq!(
            preset_path(&PresetId::Program {
                list_id: 0,
                index: 0
            }),
            None,
            "a VST3 program id addresses no CLAP preset"
        );
        assert_eq!(
            preset_path(&PresetId::Location("/x.clap-preset".into())),
            Some(Path::new("/x.clap-preset")),
            "a path-shaped id reaches the plugin verbatim"
        );
    }
}
