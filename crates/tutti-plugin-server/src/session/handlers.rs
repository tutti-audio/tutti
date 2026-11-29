//! The handlers of the control messages: one [`Handle`] per plain row of the
//! table, which `serve` picks by the request, and a [`HandleAttached`] for each
//! attached row the session takes, which the server's loop calls with the object
//! it read (the loop opens the lane, so `OpenLane` has none).

use super::{Session, editor_wire_error, load_failure};
use crate::audio_pipeline::Clock;
use crate::render::ToRender;
use crate::served::{AnyServer, lost};
use tutti_plugin_ipc::{
    AppMidiMapApplied, ArmPluginMidiLearn, AudioSlab, CloseEditor, CurrentPreset, EditorOpened,
    EditorSized, GetCurrentPreset, GetParameter, GetParameterList, GetParameterNormalized,
    GetParameterPlain, GetParameterText, GetParameterValueFromText, GetPresetList, GetWiring,
    Handle, HandleAttached, Handling, HostEdit, LoadPlugin, LoadPreset, LoadState, ModeOutcome,
    OpenEditor, ParameterList, ParameterNormalized, ParameterPlain, ParameterText, ParameterValue,
    ParameterValueFromText, PluginLoaded, PluginMidiLearn, PresetList, PresetLoaded, RenderModeSet,
    SampleRateSet, SaveState, SavedState, SetAppMidiMap, SetAutomationState, SetEditorSize,
    SetRenderMode, SetSampleRate, SetTrackInfo, SetupSharedMemory, SharedMemoryReady, Shutdown,
    SlabHandle, StageState, StateLoaded, StateStaged, Stop, Wiring, Working,
};
use tutti_plugin_types::{
    MAX_STATE_BYTES, MainThreadMarker, MidiMapApplied, ParameterQueue, PluginLearnError, PluginRef,
    PresetError, ServerError, StateError,
};

impl Handle<LoadPlugin> for Session {
    /// Opens the plugin the message names, replacing the one held.
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        LoadPlugin {
            path,
            format,
            plugin,
            sample_rate,
            block_size,
            preferred_format,
            state: declared,
        }: LoadPlugin,
    ) -> Result<PluginLoaded, ServerError> {
        let main = cx.main;
        // What a host staged for this load, restored before the activation: only
        // when the load declares exactly it. Staged here or declared here and not
        // the other, or of another length, is a host that is out of step with
        // this server (or a stage left by another load), and restoring it would
        // hand a plugin a state nobody meant for it.
        let staged = self.staged.take();
        // A load replaces what the server held, whether or not it succeeds:
        // a refused one must not leave the old plugin answering a host that
        // was told the load failed (and holding its instance while the next
        // one loads).
        self.drop_plugin(main);
        self.rate_refused = None;
        match (&declared, &staged) {
            (None, None) => {}
            (Some(d), Some(bytes)) if d.len == bytes.len() as u64 => {}
            (declared, staged) => {
                return Err(ServerError::StateLengthMismatch {
                    declared: declared.map(|d| d.len),
                    staged: staged.as_ref().map(|s| s.len() as u64),
                });
            }
        }
        let mut restoring = || cx.interim(Working::Restoring);
        let (mut plugin, state_error, seat) = match AnyServer::load(
            main,
            &self.work_handle,
            &PluginRef::of(path, plugin),
            format,
            sample_rate,
            block_size,
            preferred_format,
            staged.as_deref().zip(declared.map(|d| d.state_use)),
            &mut restoring,
            self.render.ties().clone(),
        ) {
            Ok(loaded) => loaded,
            Err(e) => return Err(load_failure(&e)),
        };
        let Some(id) = plugin.plugin().origin().id().cloned() else {
            return Err(ServerError::NoPluginId);
        };
        let descriptor = plugin.plugin().descriptor().clone();
        let loaded = plugin.plugin().loaded().clone();
        let negotiated = plugin.plugin().negotiated(preferred_format);
        self.clock = Clock { format: negotiated };
        self.max_block = block_size;
        // The plugin's own parameter output is held in fixed storage
        // reserved here, before its first block: a queue per
        // parameter, each within a block's chunk room
        // (`ParameterChanges::reserved`).
        self.render.set_format(negotiated);
        self.render.reserve_params(
            plugin
                .plugin_mut()
                .control_mut()
                .map_or(0, |control| control.parameter_count(main)),
            ParameterQueue::chunk_room(block_size),
        );
        self.plugin = Some(plugin);
        self.rate_refused = None;
        self.publish();
        self.declare_informs(main);
        if let Err(e) = self.render.send(ToRender::Seat(seat)) {
            // The load is not answered as done: the render thread has no
            // plugin to run, and every block would be refused.
            return Err(ServerError::NotSeated {
                reason: e.to_string(),
            });
        }
        Ok(PluginLoaded {
            id,
            descriptor: Box::new(descriptor),
            loaded: Box::new(loaded),
            negotiated_format: negotiated,
            state_error: state_error.map(StateError::from),
        })
    }
}

impl Handle<SaveState> for Session {
    /// Answer `SaveState` with the state as an object.
    ///
    /// An object because a plugin's state is the one payload whose size the
    /// plugin picks, and a sample-embedding instrument's exceeds what a frame
    /// carries. The empty cases are an empty object: a host waits for the
    /// answer, so answering nothing would hang it rather than tell it there is
    /// no state.
    ///
    /// **A save never silences a block and never waits for one.** The writes
    /// the plugin's control holds that no block has applied (a preset load's,
    /// say) are stated beside the bytes, read before them; the host's own
    /// writes are the client's to state.
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        SaveState { state_use }: SaveState,
    ) -> Result<SavedState, StateError> {
        let Some(plugin) = self.plugin.as_mut().map(AnyServer::plugin_mut) else {
            return Ok(SavedState {
                bytes: Vec::new(),
                pending: Vec::new(),
            });
        };
        // The writes are read before the bytes: the controller's while the
        // plugin renders, which no block has applied. A `None` is a plugin lost
        // to a panic in a call into it (`ServerPlugin::is_lost`): the dying
        // server's, so `PluginCrashed` (`lost()`) is the right variant.
        let saved = match plugin.writes_mut() {
            Some(writes) => Ok(writes.pending()),
            None => Err(lost()),
        }
        .and_then(|pending| {
            let control = plugin.control_mut().ok_or_else(lost)?;
            Ok((control.save_state(cx.main, state_use)?, pending))
        });
        // A plugin that fails to serialise is not a transport problem: one
        // `StateRefused` frame carrying the typed state failure.
        let (bytes, pending) = saved.map_err(StateError::from)?;
        // Refuse an over-limit state here rather than sending a gigabyte the
        // host is only going to reject.
        if bytes.len() > MAX_STATE_BYTES {
            return Err(StateError::TooLarge {
                bytes: bytes.len(),
                limit: MAX_STATE_BYTES,
            });
        }
        Ok(SavedState { bytes, pending })
    }
}

impl Handle<SetAutomationState> for Session {
    fn handle(&mut self, cx: &mut Handling<'_>, SetAutomationState { mode }: SetAutomationState) {
        // Whether the plugin took the mode is not counted: `false` is the format
        // having no such call (AU's every time), not a refusal.
        if let Some(control) = self.control() {
            let _ = control.set_automation_state(cx.main, mode);
        }
    }
}

impl Handle<HostEdit> for Session {
    /// Posted to the plugin's list; the main loop's flush drains it in order.
    fn handle(&mut self, _cx: &mut Handling<'_>, HostEdit { edit }: HostEdit) {
        if let Some(list) = self
            .plugin
            .as_mut()
            .and_then(|plugin| plugin.plugin_mut().control_mut()?.host_edits().cloned())
        {
            list.post(edit);
        }
    }
}

impl Handle<SetTrackInfo> for Session {
    fn handle(&mut self, cx: &mut Handling<'_>, SetTrackInfo { info }: SetTrackInfo) {
        // The wire has no reply to this, so what the plugin's `Control` answers
        // is not sent back: a track info that did not reach the plugin is counted
        // ([`Losses::edits_refused`](crate::render::Losses)).
        let Some(control) = self.control() else {
            return;
        };
        let delivered = control.set_track_info(cx.main, &info);
        self.ties()
            .edits_refused
            .writer()
            .add(u64::from(delivered.is_err()));
    }
}

impl Handle<SetAppMidiMap> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        SetAppMidiMap { app }: SetAppMidiMap,
    ) -> Result<AppMidiMapApplied, ServerError> {
        let applied = self.control().map_or(MidiMapApplied::Host, |control| {
            control.set_app_midi_map(cx.main, &app)
        });
        Ok(AppMidiMapApplied { applied })
    }
}

impl Handle<GetWiring> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        GetWiring: GetWiring,
    ) -> Result<Wiring, ServerError> {
        // With no plugin the answer is the refusal, which the host reads as
        // "no wiring" and keeps the one it has.
        let plugin = self
            .plugin
            .as_mut()
            .map(AnyServer::plugin_mut)
            .ok_or(ServerError::NoPlugin)?;
        // A plugin with no control (lost) answers the wiring it last had.
        let wiring = match plugin.control_mut() {
            Some(control) => control.wiring(cx.main),
            None => plugin.loaded().clone(),
        };
        Ok(Wiring { wiring })
    }
}

impl Handle<ArmPluginMidiLearn> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        ArmPluginMidiLearn { armed }: ArmPluginMidiLearn,
    ) -> Result<PluginMidiLearn, ServerError> {
        let result = self
            .control()
            .ok_or(PluginLearnError::Lost)
            .and_then(|control| control.arm_plugin_midi_learn(cx.main, armed));
        Ok(PluginMidiLearn { result })
    }
}

impl Handle<GetParameter> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        GetParameter { param_id }: GetParameter,
    ) -> Result<ParameterValue, ServerError> {
        let value = self
            .control()
            .and_then(|control| control.parameter(cx.main, param_id));
        Ok(ParameterValue { value })
    }
}

impl Handle<GetParameterList> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        GetParameterList: GetParameterList,
    ) -> Result<ParameterList, ServerError> {
        let parameters = self
            .control()
            .map(|control| control.parameters(cx.main))
            .unwrap_or_default();
        Ok(ParameterList { parameters })
    }
}

impl Handle<GetPresetList> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        GetPresetList: GetPresetList,
    ) -> Result<PresetList, ServerError> {
        // `unwrap_or_default` — an empty list, matching
        // `GetParameterList` above. A request arriving before a plugin
        // is loaded is a host sequencing error, not something to report
        // as a preset-less plugin, and the same shape already covers it
        // for parameters.
        let presets = self
            .control()
            .map(|control| control.presets(cx.main))
            .unwrap_or_default();
        Ok(PresetList { presets })
    }
}

impl Handle<LoadPreset> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        LoadPreset { id }: LoadPreset,
    ) -> Result<PresetLoaded, ServerError> {
        self.forget_informs();
        let result = self
            .writes()
            .ok_or(PresetError::Lost)
            .and_then(|writes| writes.load_preset(cx.main, &id));
        self.forget_informs();
        Ok(PresetLoaded { result })
    }
}

impl Handle<GetCurrentPreset> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        GetCurrentPreset: GetCurrentPreset,
    ) -> Result<CurrentPreset, ServerError> {
        let id = self
            .control()
            .and_then(|control| control.current_preset(cx.main));
        Ok(CurrentPreset { id })
    }
}

impl Handle<GetParameterPlain> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        GetParameterPlain { param_id, value }: GetParameterPlain,
    ) -> Result<ParameterPlain, ServerError> {
        let plain = self
            .control()
            .and_then(|control| control.parameter_plain(cx.main, param_id, value));
        Ok(ParameterPlain { plain })
    }
}

impl Handle<GetParameterNormalized> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        GetParameterNormalized { param_id, plain }: GetParameterNormalized,
    ) -> Result<ParameterNormalized, ServerError> {
        let value = self
            .control()
            .and_then(|control| control.parameter_normalized(cx.main, param_id, plain));
        Ok(ParameterNormalized { value })
    }
}

impl Handle<GetParameterText> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        GetParameterText { param_id, value }: GetParameterText,
    ) -> Result<ParameterText, ServerError> {
        let text = self
            .control()
            .and_then(|control| control.parameter_text(cx.main, param_id, value));
        Ok(ParameterText { text })
    }
}

impl Handle<GetParameterValueFromText> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        GetParameterValueFromText { param_id, text }: GetParameterValueFromText,
    ) -> Result<ParameterValueFromText, ServerError> {
        let value = self
            .control()
            .and_then(|control| control.parameter_value_from_text(cx.main, param_id, &text));
        Ok(ParameterValueFromText { value })
    }
}

impl Handle<SetSampleRate> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        SetSampleRate { rate }: SetSampleRate,
    ) -> Result<SampleRateSet, ServerError> {
        // A rate no clock can run at is refused by the wire itself: a
        // `SampleRate` does not decode from one.
        // A refusal leaves it silent (`handle_process` publishes nothing) and
        // the host is told, because a rolled-back plugin would
        // otherwise render at its old rate against the host's blocks.
        let refusal = match self.plugin.as_mut() {
            Some(plugin) => match plugin.plugin_mut().set_sample_rate(cx.main, rate) {
                Ok(()) => None,
                Err(e) => {
                    tracing::warn!(requested = %rate, "sample rate not applied: {e}");
                    Some(e.cause)
                }
            },
            None => None,
        };
        self.rate_refused = refusal.clone();
        Ok(SampleRateSet { rate, refusal })
    }
}

impl Handle<SetRenderMode> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        SetRenderMode { mode }: SetRenderMode,
    ) -> Result<RenderModeSet, ServerError> {
        // A server with no plugin has nothing to tell the mode to, as a
        // plugin not yet prepared has not: it did not take it.
        let outcome = match self.plugin.as_mut() {
            Some(plugin) => plugin.plugin_mut().set_render_mode(cx.main, mode),
            None => ModeOutcome::Refused,
        };
        if outcome == ModeOutcome::Refused {
            tracing::debug!(?mode, "plugin did not accept the render mode");
        }
        Ok(RenderModeSet { mode, outcome })
    }
}

impl Handle<OpenEditor> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        OpenEditor { parent, scale }: OpenEditor,
    ) -> Result<EditorOpened, ServerError> {
        let result = self
            .open_editor(cx.main, parent, scale)
            .map_err(editor_wire_error);
        Ok(EditorOpened { result })
    }
}

impl Handle<CloseEditor> for Session {
    fn handle(&mut self, cx: &mut Handling<'_>, CloseEditor: CloseEditor) {
        self.close_editor(cx.main);
    }
}

impl Handle<SetEditorSize> for Session {
    fn handle(
        &mut self,
        cx: &mut Handling<'_>,
        SetEditorSize { size }: SetEditorSize,
    ) -> Result<EditorSized, ServerError> {
        let result = self
            .set_editor_size(cx.main, size)
            .map_err(editor_wire_error);
        Ok(EditorSized { result })
    }
}

/// A slab the server cannot open, or a render thread that does not take it, is
/// the host's to hear of as a reply, not the end of the session: the answer is
/// `SharedMemoryReady` only once the render thread holds the slab.
impl HandleAttached<SetupSharedMemory> for Session {
    type Object = SlabHandle;

    fn handle_attached(
        &mut self,
        _: MainThreadMarker,
        SetupSharedMemory { layout, .. }: SetupSharedMemory,
        slab: SlabHandle,
    ) -> Result<SharedMemoryReady, ServerError> {
        let opened = AudioSlab::open(&slab, layout).map_err(|e| ServerError::SlabNotOpened {
            reason: e.to_string(),
        })?;
        // The scratch is sized by the attach, to the most a block may carry;
        // the render thread refuses any block longer.
        self.render
            .attach_slab(opened)
            .map_err(|e| ServerError::SlabNotTaken {
                reason: e.to_string(),
            })?;
        Ok(SharedMemoryReady)
    }
}

/// Keeps the state for the next load: nothing is applied until `LoadPlugin`.
impl HandleAttached<StageState> for Session {
    type Object = Vec<u8>;

    fn handle_attached(
        &mut self,
        _: MainThreadMarker,
        _: StageState,
        state: Vec<u8>,
    ) -> Result<StateStaged, ServerError> {
        self.staged = Some(state);
        Ok(StateStaged { error: None })
    }
}

/// Applies the state to the plugin that is open.
///
/// Always answers, so the host's waiting caller is never left guessing: every
/// path produces a `StateLoaded`, "no plugin loaded" included, which is a
/// refusal rather than a silence.
impl HandleAttached<LoadState> for Session {
    type Object = Vec<u8>;

    fn handle_attached(
        &mut self,
        main: MainThreadMarker,
        LoadState { state_use, .. }: LoadState,
        state: Vec<u8>,
    ) -> Result<StateLoaded, ServerError> {
        self.forget_informs();
        let error = match self.plugin.as_mut() {
            None => Some(StateError::NoPlugin),
            Some(plugin) => match plugin.plugin_mut().writes_mut() {
                Some(writes) => writes.load_state(main, &state, state_use).err(),
                None => Some(lost()),
            }
            .map(StateError::from),
        };
        self.forget_informs();
        self.publish();
        Ok(StateLoaded { error })
    }
}

impl Handle<Shutdown> for Session {
    fn handle(&mut self, _: &mut Handling<'_>, Shutdown: Shutdown) -> Stop {
        Stop
    }
}
