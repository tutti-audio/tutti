//! A served plugin's calls over the bridge, for a plugin loaded ([`Ipc`]) or
//! active ([`IpcController`]): what the lifecycle drives of either, and the
//! calls a handle makes of the active one.
//!
//! No call needs its [`MainThreadMarker`] token to reach the bridge, which
//! answers from any thread: `presets`, `current_preset`, `editor_key`,
//! `set_track_info` and the [`Driven`] and [`EditPasses`]
//! impls ignore it, and the rest pass it on without a hop. A caller with no token uses the bridge directly ([`Ipc::bridge`]).

use dpi::Size;
use tutti_platform::Instant;
use tutti_plugin_ipc_ffi::Ready;
use tutti_plugin_types::{
    Answer, AutomationMode, AutomationModeError, ContentScale, Driven, EditOutcome, EditPasses,
    EditorCapabilities, EditorError, EditorOpened, EditorSize, Features, KeyEvent, KeyUse,
    MainThreadMarker, ModeAnswer, ModeTold, ParamAskError, ParamEdit, ParamRole, ParamWriteError,
    ParameterInfo, PipelineCounts, PluginFailure, PluginPreset, PluginTail, PluginWiring,
    PresetError, PresetId, ProcessWake, RateRefusal, RenderMode, RenderModeSupport, Request,
    Samples, StateError, StateUse, TerminationReason, Told, TrackInfo, Wakeups, WindowHandle,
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
                // the one the server last pushed.
                self.wiring_now()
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
impl IpcController {
    /// The static parameter catalog (id, name, range, flags), answered at the server's reply.
    ///
    /// # Errors
    ///
    /// [`ParamAskError::Lost`] when the plugin is lost, [`Busy`](ParamAskError::Busy)
    /// when the control queue refused the question (the plugin was not asked),
    /// [`Stalled`](ParamAskError::Stalled) when it was asked and did not answer in
    /// time. Every parameter call below answers the same errors. A dropped sender
    /// cancels the answer (`None`), which a caller reads as lost too.
    pub fn parameter_descriptors(&self) -> Answer<Result<Vec<ParameterInfo>, ParamAskError>> {
        self.link.bridge.audio().parameters_answer()
    }

    /// The host's newest write the server has not answered for rides
    /// beside the value ([`PluginValue`](tutti_plugin_types::PluginValue)).
    pub fn parameter_value(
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
    /// # Errors
    ///
    /// [`ParamWriteError::Undeclared`] when the table of the plugin's parameters
    /// holds no `id`, [`Lost`](ParamWriteError::Lost) for a crashed plugin and
    /// [`Unanswered`](ParamWriteError::Unanswered) while the table is read again.
    ///
    /// [`AudioBridge::write_parameter`]: crate::AudioBridge
    pub fn set_parameter_value(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Result<(), ParamWriteError> {
        self.link.bridge.set_parameter_value(id, value)
    }

    /// Sent to the server on the control path, where its main loop
    /// drains the plugin's list in the order the steps arrive. The
    /// format is the descriptor's: a format with no host gesture sends
    /// nothing.
    pub fn edit(&self, edit: ParamEdit, role: ParamRole) -> EditOutcome {
        let outcome = self.link.descriptor.class.host_edit(role);
        if outcome == EditOutcome::Queued {
            self.link.bridge.host_edit(edit);
        }
        outcome
    }

    /// The plain value `value` stands for, converted by the plugin's format
    /// ([`Control::parameter_plain`](tutti_plugin_types::Control::parameter_plain)).
    pub fn parameter_plain(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<f64, ParamAskError>> {
        self.link.bridge.audio().parameter_plain_answer(id, value)
    }

    /// The inverse of [`parameter_plain`](Self::parameter_plain)
    /// ([`Control::parameter_normalized`](tutti_plugin_types::Control::parameter_normalized)).
    pub fn parameter_normalized(
        &self,
        id: ParamId,
        plain: f64,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        self.link
            .bridge
            .audio()
            .parameter_normalized_answer(id, plain)
    }

    /// The plugin's own display string for `value`, such as `"800 Hz"`.
    pub fn parameter_text(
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
    pub fn parameter_value_from_text(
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

impl IpcController {
    /// Loads `state` into the plugin's in-process editor instance alone, the one
    /// an Audio Unit's editor runs in, so its display follows a state the server
    /// took ([`load_state`](Self::load_state)). Best effort: a plugin whose editor
    /// instance cannot take it shows its defaults.
    pub fn mirror_state(&self, main: MainThreadMarker, state: &[u8]) {
        self.link.bridge.mirror_state(main, state);
    }

    /// Queues the render mode for the server and returns whether it was queued: the
    /// server answers later. The handle announces a mode through the plugin's
    /// lifecycle, which records the want and calls this as its tell, so the server's
    /// answer settles it.
    pub fn set_render_mode(&self, mode: RenderMode) -> bool {
        self.link.set_render_mode(mode)
    }
}

/// Each call is a request on the bridge's control lane, answered at
/// the server's reply or at its deadline. The host's writes the server
/// has not answered for, and the server's own control's, are stated
/// beside a save's bytes; a save never waits for a block.
impl IpcController {
    /// Serializes the plugin's state for `state_use`: the server's bytes with the
    /// host writes the server has not answered for beside them
    /// ([`PluginState`](tutti_plugin_types::PluginState)). Never waits for a block.
    /// A `None` answer is a call cancelled before the server answered: the bridge
    /// ended.
    ///
    /// # Errors
    ///
    /// A [`StateError`] saying why no state was produced: the plugin crashed,
    /// refused, the state exceeds the transport's limit, or the transfer stalled.
    pub fn save_state(
        &self,
        state_use: StateUse,
    ) -> Answer<Result<tutti_plugin_types::PluginState, StateError>> {
        self.link.bridge.audio().save_state(state_use)
    }

    /// Puts a project's state `state` back into the plugin. A request that is
    /// sent makes every host write made before the call stale; the answer is the
    /// plugin's own. A dropped [`Answer`] cancels nothing already sent.
    ///
    /// # Errors
    ///
    /// A [`StateError`] when nothing was sent (the plugin is gone, the state is
    /// too large, the queue is full): the host's writes are as they were. In the
    /// answer, the state was not applied; a plugin declining a chunk
    /// ([`StateError::Rejected`]) is routine.
    pub fn load_state(&self, state: &[u8]) -> Result<Answer<Result<(), StateError>>, StateError> {
        self.link
            .bridge
            .audio()
            .load_state(state, StateUse::Project)
    }

    /// Asks the plugin to load the preset `id`, by an id its list produced. As
    /// [`load_state`](Self::load_state), a request that is sent makes every host
    /// write made before the call stale.
    ///
    /// # Errors
    ///
    /// [`PresetError::Lost`] when the plugin is gone and [`PresetError::Busy`]
    /// when the queue is full: nothing was sent. In the answer, what the plugin
    /// answered.
    pub fn load_preset(
        &self,
        id: &PresetId,
    ) -> Result<Answer<Result<(), PresetError>>, PresetError> {
        self.link.bridge.audio().load_preset(id.clone())
    }
}

/// Each call goes to the bridge, which answers from any thread: a method that
/// takes a main-thread token takes it as the in-process arm does; `presets`,
/// `current_preset`, `editor_key` and `set_track_info`
/// ignore it and the rest pass it to the bridge, which does not hop.
impl IpcController {
    /// Delivered to both the audio subprocess and the in-process GUI
    /// (the knob-glow lives in the GUI). `Ok` says the command was
    /// *queued*; no format confirms the plugin
    /// visibly reacted.
    ///
    /// # Errors
    ///
    /// [`AutomationModeError::PluginDead`] once the plugin is lost, and the
    /// bridge's refusal of the command otherwise.
    pub fn set_automation_mode(&self, mode: AutomationMode) -> Result<(), AutomationModeError> {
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
    ///
    /// # Errors
    ///
    /// [`PushError::Full`] when the queue is full, [`PushError::Disconnected`]
    /// when the plugin is gone.
    pub fn set_track_info(
        &self,
        _main: MainThreadMarker,
        info: &TrackInfo,
    ) -> Result<(), PushError> {
        self.link.bridge.audio().set_track_info(info)
    }

    /// Every preset the plugin advertises, in its own order: the list is read once
    /// at load.
    ///
    /// # Errors
    ///
    /// Never fails here; the `Result` is the in-process hosting's, where a lost
    /// plugin answers [`PresetError::Lost`].
    pub fn presets(&self, _main: MainThreadMarker) -> Result<Vec<PluginPreset>, PresetError> {
        Ok(self.link.presets.clone())
    }

    /// The preset the plugin considers current, when it will say: `None` when the
    /// format has no query for it, the plugin declined or it is lost. Blocks, bounded
    /// by the lane's deadline, on the answer.
    pub fn current_preset(&self, _main: MainThreadMarker) -> Option<PresetId> {
        // This main-thread call blocks, bounded by the lane's deadline, on the
        // answer: `IpcController::current_preset` is not yet an `Answer`.
        futures_lite::future::block_on(self.link.bridge.audio().current_preset())
            .and_then(Result::ok)
            .flatten()
    }

    /// Embeds the plugin's editor into `parent` and returns the size it asked for
    /// ([`EditorWindow::open_editor`](tutti_plugin_types::EditorWindow::open_editor)).
    ///
    /// # Errors
    ///
    /// [`EditorError`]: the plugin is lost, has no editor, or refuses it.
    pub fn open_editor(
        &self,
        main: MainThreadMarker,
        parent: WindowHandle,
        scale: ContentScale,
    ) -> Result<EditorOpened<Size>, EditorError> {
        self.link.bridge.editor().open_editor(main, parent, scale)
    }

    /// Opens the editor as a window the plugin owns
    /// ([`EditorWindow::open_floating_editor`](tutti_plugin_types::EditorWindow::open_floating_editor)).
    ///
    /// # Errors
    ///
    /// As [`open_editor`](Self::open_editor).
    pub fn open_floating_editor(
        &self,
        main: MainThreadMarker,
    ) -> Result<EditorOpened<()>, EditorError> {
        self.link.bridge.editor().open_floating_editor(main)
    }

    /// Tells the open editor its window's backing-store scale changed.
    ///
    /// # Errors
    ///
    /// [`EditorError::ScaleUnsupported`] for a format that takes the scale only at
    /// open, and otherwise as [`open_editor`](Self::open_editor).
    pub fn set_editor_scale(
        &self,
        main: MainThreadMarker,
        scale: ContentScale,
    ) -> Result<(), EditorError> {
        self.link.bridge.editor().set_editor_scale(main, scale)
    }

    /// A served editor takes no keys: the server's window is the plugin's own.
    ///
    /// # Errors
    ///
    /// Always [`EditorError::KeysUnsupported`].
    pub fn editor_key(
        &self,
        _main: MainThreadMarker,
        _event: KeyEvent,
    ) -> Result<KeyUse, EditorError> {
        Err(EditorError::KeysUnsupported)
    }

    /// Closes the editor, if one is open.
    pub fn close_editor(&self, main: MainThreadMarker) {
        let _ = self.link.bridge.editor().close_editor(main);
    }

    /// The editor's tick: the format's idle tick.
    pub fn editor_idle(&self, main: MainThreadMarker) {
        self.link.bridge.editor().editor_idle(main);
    }

    /// What the plugin wants the host's main loop to wait on, added to `out`
    /// ([`EditorWindow::wakeups`](tutti_plugin_types::EditorWindow::wakeups)).
    pub fn editor_wakeups(&self, main: MainThreadMarker, out: &mut Wakeups) {
        self.link.bridge.editor().wakeups(main, out);
    }

    /// Hands the plugin what fired of what [`editor_wakeups`](Self::editor_wakeups)
    /// asked ([`EditorWindow::wake`](tutti_plugin_types::EditorWindow::wake)).
    pub fn editor_wake(&self, main: MainThreadMarker, ready: &[Ready], now: Instant) {
        self.link.bridge.editor().wake(main, ready, now);
    }

    /// Asks the plugin to resize its editor and returns the size it applied.
    ///
    /// # Errors
    ///
    /// As [`open_editor`](Self::open_editor), and an editor that cannot be resized.
    pub fn set_editor_size(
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

    /// What the open editor supports: resizing, DPI scaling and the rest.
    pub fn editor_capabilities(&self, main: MainThreadMarker) -> EditorCapabilities {
        self.link.bridge.editor().editor_capabilities(main)
    }

    /// A size the plugin asked its window to take since the last poll.
    pub fn poll_editor_resize_request(&self, main: MainThreadMarker) -> Option<Size> {
        self.link.bridge.editor().poll_editor_resize_request(main)
    }

    /// The edits the host lost: counted by the bridge, which forwards a served
    /// plugin's edits through its listener ([`Ipc::forward_events`]).
    pub fn dropped_parameter_events(&self) -> tutti_units::Losses {
        tutti_units::Losses::lost(self.link.bridge.audio().dropped_parameter_events())
    }

    /// The off-context callbacks the plugin server counted, as its
    /// latest `News::ServerLosses` told.
    pub fn off_context_calls(&self) -> tutti_units::Calls {
        self.link.counters.server_losses().off_context_calls
    }

    /// The callbacks the plugin server contained a panic in, as its
    /// latest `News::ServerLosses` told.
    pub fn panicked_callbacks(&self) -> tutti_units::Calls {
        self.link.counters.server_losses().panicked_callbacks
    }

    /// Makes `bell` the one a queued transport request rings, and returns the
    /// queue the plugin's requests wait in, as they arrive from the server and
    /// the editor instance, the slot the bell is in, and a reader of the
    /// requests the server refused at a full queue, as its latest
    /// `News::ServerLosses` told (the requests this side refused are the
    /// queue's own). The reader holds no link to the server: it does not keep
    /// the plugin's process alive.
    ///
    /// # Errors
    ///
    /// [`Attached`](tutti_plugin_types::Attached) while a bell is attached.
    pub fn attach_transport(
        &self,
        bell: tutti_rt::Bell,
    ) -> Result<
        (
            tutti_plugin_types::TransportCells,
            tutti_plugin_types::BellSlot,
            tutti_rt::Tally<u64>,
        ),
        tutti_plugin_types::Attached,
    > {
        let (cells, slot) = self.link.bridge.audio().attach_transport(bell)?;
        Ok((cells, slot, self.link.counters.transport_refused_tally()))
    }

    /// The plugin's log lines lost before the node could log them: what
    /// the server lost before a reply carried them, as its latest
    /// `News::ServerLosses` told, and what this side lost between a
    /// reply and the node's call. Both are cumulative, so the sum is.
    pub fn log_lines_lost(&self) -> tutti_units::Losses {
        let counters = &self.link.counters;
        counters.server_losses().log_lines_lost + tutti_units::Losses::lost(counters.lines_lost())
    }
}

served_driver!(Ipc);
served_driver!(IpcController);

/// A served plugin's liveness, from the bridge and the server's guard.
impl IpcController {
    /// `true` if the plugin is gone: the bridge latched a death.
    pub fn is_crashed(&self) -> bool {
        self.link.bridge.audio().is_crashed()
    }

    /// Why the plugin died, when it can say. `Some` only when
    /// [`is_crashed`](Self::is_crashed) is `true`; latched at the detection site, so
    /// it answers even for a crash before the host listened.
    pub fn crash_cause(&self) -> Option<PluginFailure> {
        self.link.bridge.audio().crash_cause()
    }

    /// The refusal of the sample rate, while the plugin refuses it.
    pub fn rate_refusal(&self) -> Option<RateRefusal> {
        self.link.bridge.audio().rate_refusal()
    }

    /// Blocks the audio path gave up waiting for, and replies it took (on time or
    /// late), over the plugin's life: a plugin that stays alive but never returns from
    /// `process()` shows as the first growing while the second does not.
    pub fn block_counts(&self) -> PipelineCounts {
        self.link.bridge.audio().block_counts()
    }

    /// Host parameter writes the plugin did not take, over its life: a write
    /// refused when it was applied (a read-only or withdrawn parameter). A write
    /// to a plugin that was already lost is refused at
    /// [`set_parameter_value`](Self::set_parameter_value) and not counted.
    pub fn refused_edits(&self) -> tutti_units::Losses {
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

    /// Ends the plugin's server process, latching
    /// [`PluginFailure::Terminated`] with `reason` as why it is dead (unless it
    /// already died of something else).
    pub fn terminate(&self, reason: TerminationReason) {
        // The cause first: the kill makes the bridge thread read an EOF, and
        // the first cause latched wins.
        self.link
            .bridge
            .audio()
            .mark_crashed(PluginFailure::Terminated { reason });
        self.link.guard.terminate();
    }
}
