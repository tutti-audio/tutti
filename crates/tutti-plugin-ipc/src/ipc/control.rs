//! A served plugin's calls over the bridge, for a plugin loaded ([`Ipc`]) or
//! active ([`IpcController`]): what the lifecycle drives of either, and the
//! calls a handle makes of the active one.
//!
//! None of the handle's calls reads its [`MainThreadMarker`] token: the bridge
//! answers from any thread, and the token is the in-process trait's proof, not
//! a hop. A caller with no token uses the bridge directly ([`Ipc::bridge`]).

use dpi::Size;
use tutti_platform::Instant;
use tutti_plugin_ipc_ffi::Ready;
use tutti_plugin_types::{
    Answer, AutomationMode, AutomationModeError, ContentScale, Driven, EditOutcome, EditPasses,
    EditorCapabilities, EditorError, EditorOpened, EditorSize, Features, Health, KeyEvent, KeyUse,
    MainThreadCalls, MainThreadMarker, MidiAssignment, MidiMapApplied, ModeAnswer, ModeTold,
    OutOfProcessCalls, ParamAskError, ParamEdit, ParamRole, ParamWriteError, ParameterCalls,
    ParameterInfo, PipelineCounts, PluginFailure, PluginLearnError, PluginPreset, PluginTail,
    PluginWiring, PresetError, PresetId, ProcessWake, RateRefusal, RenderMode, RenderModeSupport,
    Request, Samples, StateCalls, StateError, StateUse, TerminationReason, Told, TrackInfo,
    Wakeups, WindowHandle,
};
use tutti_rt::PushError;
use tutti_units::Normalized;
use tutti_units::ParamId;

use super::{Ipc, IpcController};

/// `$ty`'s [`Driven`] and [`EditPasses`], all through its `link`: what the
/// lifecycle drives of a served plugin, loaded or active.
macro_rules! served_driver {
    ($ty:ty) => {
        impl Driven for $ty {
            fn wiring(&self, _main: MainThreadMarker) -> PluginWiring {
                // The buses are the activation's; the declared controller table is
                // the server's, read now.
                let mut wiring = self.wiring_now();
                if let Some(live) = self.link.bridge.audio().wiring() {
                    wiring.assignments = live.assignments;
                    wiring.assignments_applied = live.assignments_applied;
                }
                wiring
            }

            /// What the plugin re-reported since the last call (a latency or
            /// a tail), as the requests the lifecycle answers by re-reading.
            fn take_requests(&mut self, _main: MainThreadMarker, out: &mut Vec<Request>) {
                let mut asked = self.link.events.requests.lock();
                out.append(&mut asked);
            }

            /// What the server answered to the rate and render mode the host
            /// told it since the last call.
            fn take_answers(&mut self, _main: MainThreadMarker, out: &mut Vec<Told>) {
                out.append(&mut self.link.events.told.lock());
            }

            /// What the server's `ProcessRequested` raises, from the bridge's
            /// thread.
            fn bind_wake(&self, wake: ProcessWake) {
                let _ = self.link.events.wake.set(wake);
            }

            /// `Live` from here wherever the plugin has a mode: the server
            /// tells it or activates it again itself and answers, so the host
            /// never reactivates a served plugin for its mode.
            fn render_mode_support(&self, _main: MainThreadMarker) -> RenderModeSupport {
                if self.link.loaded.features.contains(Features::RENDER_MODE) {
                    RenderModeSupport::Live
                } else {
                    RenderModeSupport::Unsupported
                }
            }

            /// Queued for the server, which answers later.
            fn set_render_mode(&mut self, _main: MainThreadMarker, mode: RenderMode) -> ModeTold {
                if self.link.set_render_mode(mode) {
                    ModeTold::Asked
                } else {
                    ModeTold::Answered(ModeAnswer::Refused)
                }
            }

            /// The plugin's own latency as it reports it now. The pipeline's chunk,
            /// which out-of-process audio adds (it is submitted now and collected a
            /// chunk later), is the Processor's ([`Processor::latency`](tutti_plugin_types::Processor::latency)): the
            /// node declares both, and that is what turns the chunk into compensated delay.
            fn latency(&self, _main: MainThreadMarker) -> Samples {
                self.link.latency()
            }

            fn tail(&self, _main: MainThreadMarker) -> PluginTail {
                self.link.tail()
            }
        }

        impl EditPasses for $ty {
            /// Retries the gesture steps a full control queue kept back, and
            /// flushes the host's writes no block is carrying.
            fn flush_edits(&mut self, _main: MainThreadMarker) {
                self.link.bridge.flush_host_edits();
                self.link.bridge.audio().flush_idle_writes();
            }

            /// The edits the host lost: counted by the bridge, which forwards
            /// a served plugin's edits through its listener
            /// ([`Ipc::forward_events`]).
            fn dropped_reported_edits(&self) -> u64 {
                self.link.bridge.audio().dropped_parameter_events()
            }
        }
    };
}

/// The parameter calls a handle makes have **one** body, each a request on the
/// bridge's control lane.
impl ParameterCalls for IpcController {
    fn parameter_descriptors(&self) -> Answer<Result<Vec<ParameterInfo>, ParamAskError>> {
        self.link.bridge.audio().parameters_answer()
    }

    /// The host's newest write the server has not answered for rides
    /// beside the value ([`PluginValue`](tutti_plugin_types::PluginValue)).
    fn parameter_value(
        &self,
        id: ParamId,
    ) -> Answer<Result<tutti_plugin_types::PluginValue, ParamAskError>> {
        self.link.bridge.audio().parameter_answer(id)
    }

    /// Stored in the parameter's slot and sent with the next block as a
    /// change on its first frame ([`AudioBridge::write_parameter`]), so
    /// it is never refused for a full queue, and the latest write to a
    /// parameter wins. The server's own `Writes::set_parameter` policy
    /// refuses a write to a read-only parameter, and writes nothing.
    ///
    /// A control-side call: it takes a lock, and is not for the audio
    /// thread.
    ///
    /// Stays `Normalized` to the wire, which carries its `f64`.
    /// The server's decode refuses a value outside 0..=1 (NaN
    /// included): the wire is a foreign boundary and the peer is
    /// another process.
    ///
    /// [`AudioBridge::write_parameter`]: crate::AudioBridge
    fn set_parameter_value(&self, id: ParamId, value: Normalized) -> Result<(), ParamWriteError> {
        self.link.bridge.set_parameter_value(id, value)
    }

    /// Sent to the server on the control path, where its main loop
    /// drains the plugin's list in the order the steps arrive. The
    /// format is the descriptor's: a format with no host gesture sends
    /// nothing.
    fn edit(&self, edit: ParamEdit, role: ParamRole) -> EditOutcome {
        let outcome = self.link.descriptor.class.host_edit(role);
        if outcome == EditOutcome::Queued {
            self.link.bridge.host_edit(edit);
        }
        outcome
    }

    fn parameter_plain(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<f64, ParamAskError>> {
        self.link.bridge.audio().parameter_plain_answer(id, value)
    }

    fn parameter_normalized(
        &self,
        id: ParamId,
        plain: f64,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        self.link
            .bridge
            .audio()
            .parameter_normalized_answer(id, plain)
    }

    fn parameter_text(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<String, ParamAskError>> {
        self.link.bridge.audio().parameter_text_answer(id, value)
    }

    /// Asked of the audio instance, like every other parameter read.
    /// On VST2 this also *writes* that instance (`effString2Parameter`
    /// parses by applying), the instance `set_parameter_value`
    /// targets; the editor's mirror follows through the existing
    /// `PluginParamValuesChanged` refresh.
    fn parameter_value_from_text(
        &self,
        id: ParamId,
        text: &str,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        self.link
            .bridge
            .audio()
            .parameter_value_from_text_answer(id, text)
    }
}

impl OutOfProcessCalls for IpcController {
    fn mirror_state(&self, main: MainThreadMarker, state: &[u8]) {
        self.link.bridge.mirror_state(main, state);
    }

    fn tell_render_mode(&self, mode: RenderMode) -> bool {
        self.link.set_render_mode(mode)
    }
}

/// Each call is a request on the bridge's control lane, answered at
/// the server's reply or at its deadline. The host's writes the server
/// has not answered for, and the server's own control's, are stated
/// beside a save's bytes; a save never waits for a block.
impl StateCalls for IpcController {
    fn save_state(
        &self,
        state_use: StateUse,
    ) -> Answer<Result<tutti_plugin_types::PluginState, StateError>> {
        self.link.bridge.audio().save_state(state_use)
    }

    fn load_state(&self, state: &[u8]) -> Answer<Result<(), StateError>> {
        self.link
            .bridge
            .audio()
            .load_state(state, StateUse::Project)
    }

    fn load_preset(&self, id: &PresetId) -> Answer<Result<(), PresetError>> {
        self.link.bridge.audio().load_preset(id.clone())
    }
}

/// Each call goes to the bridge, which answers from any thread: the token is
/// the trait's, not a hop.
impl MainThreadCalls for IpcController {
    /// Delivered to both the audio subprocess and the in-process GUI
    /// (the knob-glow lives in the GUI). `Ok` says the command was
    /// *queued*; no format confirms the plugin
    /// visibly reacted.
    fn set_automation_mode(&self, mode: AutomationMode) -> Result<(), AutomationModeError> {
        if self.link.bridge.audio().is_crashed() {
            return Err(AutomationModeError::PluginDead);
        }
        self.link
            .bridge
            .set_automation_state_rt(mode)
            .map_err(AutomationModeError::from)
    }

    /// Sent to the server, whose format answers the plugin's reads
    /// from it: queued, refused because the queue is full
    /// ([`PushError::Full`]) or because the plugin is gone
    /// ([`PushError::Disconnected`]).
    fn set_track_info(&self, _main: MainThreadMarker, info: &TrackInfo) -> Result<(), PushError> {
        self.link.bridge.audio().set_track_info(info)
    }

    fn wiring(&self, main: MainThreadMarker) -> Option<PluginWiring> {
        Some(Driven::wiring(self, main))
    }

    /// Sent to the server's plugin, which answers who applies the
    /// entries.
    fn set_app_midi_map(&self, _main: MainThreadMarker, app: &[MidiAssignment]) -> MidiMapApplied {
        self.link.bridge.audio().set_app_midi_map(app)
    }

    fn arm_plugin_midi_learn(
        &self,
        _main: MainThreadMarker,
        armed: bool,
    ) -> Result<(), PluginLearnError> {
        self.link.bridge.audio().arm_plugin_midi_learn(armed)
    }

    fn presets(&self, _main: MainThreadMarker) -> Result<Vec<PluginPreset>, PresetError> {
        Ok(self.link.presets.clone())
    }

    fn current_preset(&self, _main: MainThreadMarker) -> Option<PresetId> {
        // This main-thread call blocks, bounded by the lane's deadline, on the
        // answer: `MainThreadCalls::current_preset` is not yet an `Answer`.
        futures_lite::future::block_on(self.link.bridge.audio().current_preset())
            .and_then(Result::ok)
            .flatten()
    }

    fn open_editor(
        &self,
        main: MainThreadMarker,
        parent: WindowHandle,
        scale: ContentScale,
    ) -> Result<EditorOpened<Size>, EditorError> {
        self.link.bridge.editor().open_editor(main, parent, scale)
    }

    fn open_floating_editor(
        &self,
        main: MainThreadMarker,
    ) -> Result<EditorOpened<()>, EditorError> {
        self.link.bridge.editor().open_floating_editor(main)
    }

    fn set_editor_scale(
        &self,
        main: MainThreadMarker,
        scale: ContentScale,
    ) -> Result<(), EditorError> {
        self.link.bridge.editor().set_editor_scale(main, scale)
    }

    /// A served editor takes no keys: the server's window is the plugin's own.
    fn editor_key(&self, _main: MainThreadMarker, _event: KeyEvent) -> Result<KeyUse, EditorError> {
        Err(EditorError::KeysUnsupported)
    }

    fn close_editor(&self, main: MainThreadMarker) {
        let _ = self.link.bridge.editor().close_editor(main);
    }

    fn editor_idle(&self, main: MainThreadMarker) {
        self.link.bridge.editor().editor_idle(main);
    }

    fn editor_wakeups(&self, main: MainThreadMarker, out: &mut Wakeups) {
        self.link.bridge.editor().wakeups(main, out);
    }

    fn editor_wake(&self, main: MainThreadMarker, ready: &[Ready], now: Instant) {
        self.link.bridge.editor().wake(main, ready, now);
    }

    fn set_editor_size(
        &self,
        main: MainThreadMarker,
        requested: EditorSize,
    ) -> Result<Size, EditorError> {
        // The wire carries the size as the format counts it.
        self.link
            .bridge
            .editor()
            .set_editor_size(main, requested.get())
    }

    fn editor_capabilities(&self, main: MainThreadMarker) -> EditorCapabilities {
        self.link.bridge.editor().editor_capabilities(main)
    }

    fn poll_editor_resize_request(&self, main: MainThreadMarker) -> Option<Size> {
        self.link.bridge.editor().poll_editor_resize_request(main)
    }

    /// The edits the host lost: counted by the bridge, which forwards a served
    /// plugin's edits through its listener ([`Ipc::forward_events`]).
    fn dropped_parameter_events(&self) -> tutti_units::Losses {
        tutti_units::Losses::lost(self.link.bridge.audio().dropped_parameter_events())
    }

    /// The off-thread callbacks the plugin server refused, as its
    /// latest `News::ServerLosses` told.
    fn refused_off_thread_calls(&self) -> tutti_units::Calls {
        self.link.counters.server_losses().refused_off_thread_calls
    }

    /// The callbacks the plugin server contained a panic in, as its
    /// latest `News::ServerLosses` told.
    fn panicked_callbacks(&self) -> tutti_units::Calls {
        self.link.counters.server_losses().panicked_callbacks
    }

    /// The plugin's log lines lost before the node could log them: what
    /// the server lost before a reply carried them, as its latest
    /// `News::ServerLosses` told, and what this side lost between a
    /// reply and the node's call. Both are cumulative, so the sum is.
    fn log_lines_lost(&self) -> tutti_units::Losses {
        let counters = &self.link.counters;
        counters.server_losses().log_lines_lost + tutti_units::Losses::lost(counters.lines_lost())
    }
}

served_driver!(Ipc);
served_driver!(IpcController);

/// A served plugin's liveness, from the bridge and the server's guard.
impl Health for IpcController {
    fn is_crashed(&self) -> bool {
        self.link.bridge.audio().is_crashed()
    }

    fn crash_cause(&self) -> Option<PluginFailure> {
        self.link.bridge.audio().crash_cause()
    }

    fn rate_refusal(&self) -> Option<RateRefusal> {
        self.link.bridge.audio().rate_refusal()
    }

    fn block_counts(&self) -> PipelineCounts {
        self.link.bridge.audio().block_counts()
    }

    fn refused_edits(&self) -> tutti_units::Losses {
        // Two counts of one kind, each in the place that sees it: the server
        // counts the edits its plugin refused when applied
        // (`ServerLosses::edits_refused`), the client counts the writes a flush
        // the server answered as not applied did not deliver
        // (`AudioBridge::unapplied_edits`).
        tutti_units::Losses::refused(
            self.link.counters.server_losses().edits_refused
                + self.link.bridge.audio().unapplied_edits(),
        )
    }

    fn terminate(&self, reason: TerminationReason) {
        // The cause first: the kill makes the bridge thread read an EOF, and
        // the first cause latched wins.
        self.link
            .bridge
            .audio()
            .mark_crashed(PluginFailure::Terminated { reason });
        self.link.guard.terminate();
    }
}
