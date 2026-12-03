//! An in-process plugin of any [`InProcess`] format, behind a handle: its
//! parameter, state and main-thread calls, the render mode and its liveness,
//! as one object over the plugin's lifecycle erased behind [`Resident`].
//!
//! The calls are over the plugin's [`Control`]
//! surface ([`Lifecycle::control`](tutti_plugin_types::Lifecycle::control),
//! which reaches it whether the plugin is loaded or active). Holds the plugin's
//! control side, the `Arc<Mutex<Instance<L>>>` the node's `shape` and
//! `prepare` also take. Control-thread calls take the lock for the duration of
//! one plugin operation — short for parameter / state methods, potentially long
//! for editor ones. The audio thread never takes it: it renders through the
//! Processor lent to the node, so a slow `editor_idle` cannot underrun audio.
//!
//! # Threads
//!
//! Every [`Control`] entry is a main-thread call that takes a
//! [`MainThreadMarker`]. The calls that take none (a parameter question, a
//! state call, the render mode) work from any thread through `on_main`: on the
//! main thread the call runs at once; off it the
//! work is posted to the owner's [`MainWork`](tutti_plugin_types::MainWork) and the
//! caller waits for the answer, which costs one main-thread tick (`Session::update`
//! runs the session's `MainWork` every tick). The wait has
//! a deadline ([`OFF_MAIN_DEADLINE`]): the host's main thread must keep
//! pumping, and a host that blocks its main thread on such a call (joining the
//! task from the main thread) gets the "unavailable" answer (`None`,
//! `Err`, `false`) when it expires. A timed-out call's work still runs at the
//! next tick. Fire-and-forget writes post and do not wait.

use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::task::Poll;
use std::time::Duration;
use tutti_platform::Instant;
use tutti_plugin_types::{
    EditOutcome, MainThreadMarker, MainWorkHandle, ParamEdit, ParamRole, PluginClass, PluginState,
    PluginValue, StateUse,
};

use tutti_rt::{Mutex, PushError};

use super::instance::{Changes, Instance, Lost};
use super::off_main_wait::{OffMainWait, await_answer};
use crate::ParameterChangeSink;
use tutti_plugin_types::{
    Answer, AnswerSender, AutomationMode, AutomationModeError, BypassWrite, ContentScale, Control,
    EditorCapabilities, EditorError, EditorOpened, EditorSize, KeyEvent, KeyUse, OwnBypass,
    ParamAskError, ParamWriteError, PluginError, PluginLearnError, PluginPreset, PluginWiring,
    PresetError, PresetId, StateError, TrackInfo, Wakeups, WindowHandle, Writes, is_bypassed,
};
use tutti_plugin_types::{InProcess, ParameterInfo, PluginFailure, RenderMode};
use tutti_units::Normalized;
use tutti_units::ParamId;

/// The plugin's lifecycle as the control side reaches it: what
/// [`ControlBackend`] calls under the instance's lock, so one object serves a
/// plugin of any format. Implemented by [`Instance`], which the node's typed
/// `Arc<Mutex<Instance<L>>>` coerces from.
pub(super) trait Resident: Send {
    /// The plugin's `Control` surface wherever it is in its life; `None` once
    /// it is lost.
    fn control(&mut self) -> Option<&mut dyn Control>;
    /// The plugin's [`Writes`] wherever it is in its life; `None` once it is
    /// lost.
    fn writes(&mut self) -> Option<&mut dyn Writes>;
    /// The plugin's [`EditPasses`](tutti_plugin_types::EditPasses); `None`
    /// once it is lost.
    fn edit_passes(&mut self) -> Option<&mut dyn tutti_plugin_types::EditPasses>;
    /// What the plugin re-reported since the last pump
    /// ([`Instance::pump`]).
    fn pump(&mut self, main: MainThreadMarker) -> Changes;
    /// The plugin's parameter changes since the last call
    /// ([`Instance::drain_param_changes`]).
    fn drain_param_changes(&mut self, main: MainThreadMarker)
    -> Vec<tutti_plugin_types::ParamEdit>;
    /// Sets the render mode the plugin runs in ([`Instance::set_render_mode`]),
    /// with no node's Processor to hand back.
    fn set_render_mode(&mut self, main: MainThreadMarker, mode: RenderMode) -> bool;
}

impl<L> Resident for Instance<L>
where
    L: InProcess + 'static,
    L::Processor: 'static,
{
    fn control(&mut self) -> Option<&mut dyn Control> {
        Instance::control(self)
    }

    fn writes(&mut self) -> Option<&mut dyn Writes> {
        Instance::writes(self)
    }

    fn edit_passes(&mut self) -> Option<&mut dyn tutti_plugin_types::EditPasses> {
        Instance::edit_passes(self)
    }

    fn pump(&mut self, main: MainThreadMarker) -> Changes {
        Instance::pump(self, main)
    }

    fn drain_param_changes(
        &mut self,
        main: MainThreadMarker,
    ) -> Vec<tutti_plugin_types::ParamEdit> {
        Instance::drain_param_changes(self, main)
    }

    fn set_render_mode(&mut self, main: MainThreadMarker, mode: RenderMode) -> bool {
        Instance::set_render_mode(self, main, mode, None)
    }
}

/// Bundles the shared Mutex with the parameter-change sink so editor
/// idle calls can drain plugin-internal automation events and notify
/// the user-installed callback.
pub(crate) struct ControlBackend {
    pub(super) inner: Arc<Mutex<dyn Resident>>,
    pub(super) param_sink: ParameterChangeSink,
    /// The host's parameter writes, which the node drains at the head of its
    /// next block (`host_edits`).
    pub(super) edits: super::host_edits::EditPost,
    /// Where what a pump finds is delivered: a re-read that found the
    /// plugin's latency, tail or pins moved, what it asked of the transport
    /// (`PluginHandle::subscribe`).
    pub(super) reporting: Reporting,
    /// Whether the plugin is lost, and why: what the handle's health reads.
    pub(super) lost: Arc<Lost>,
    /// The writes the plugin's Processor refused when it took them
    /// ([`Control::refused_edits`]), across activations.
    pub(super) refused: tutti_rt::Tally<u64>,
    /// Where the host's gestures toward the plugin are posted, for a format
    /// that defines one ([`tutti_plugin_types::Driven::host_edits`]); the plugin's own list, read
    /// when it was wired.
    pub(super) host_edits: Option<Arc<tutti_plugin_types::HostEdits>>,
    /// The plugin's format name, for the refusal of an advisory the plugin
    /// does not take.
    pub(super) format: &'static str,
    /// The plugin's class, which says what host gesture its format defines.
    pub(super) class: PluginClass,
    /// The collector of the plugin's owner: where an off-main call posts its
    /// work for the main thread's next tick.
    pub(super) work: MainWorkHandle,
}

/// The listeners what a pump finds is delivered to: the invalidations
/// ([`InvalidateSink`](crate::InvalidateSink)) and the plugin's requests of the
/// transport ([`TransportSink`](crate::TransportSink)).
#[derive(Clone, Debug)]
pub(crate) struct Reporting {
    pub(crate) invalidate: crate::InvalidateSink,
    pub(crate) transport: crate::TransportSink,
    /// Deliver only what the instance reports of a setting (a refused rate,
    /// its restoring, a mode not applied): an out-of-process plugin's own
    /// listener reports the rest.
    pub(crate) settings_only: bool,
}

impl Reporting {
    /// Delivers what a pump found, in the order the plugin did it: what the
    /// instance reported of itself (a refused rate, a death), the figures an
    /// activation re-read, the pins, then the transport requests. Never under
    /// the instance's lock: a callback may call back.
    pub(super) fn deliver(&self, changes: Changes) {
        use tutti_plugin_types::PluginInvalidation;
        let Changes {
            latency,
            tail,
            io,
            transport,
            reports,
        } = changes;
        for report in reports {
            if !self.settings_only
                || matches!(
                    report,
                    PluginInvalidation::RateRefused(_)
                        | PluginInvalidation::RateRestored
                        | PluginInvalidation::RenderModeNotApplied { .. }
                )
            {
                self.invalidate.fire(report);
            }
        }
        if self.settings_only {
            return;
        }
        if let Some(samples) = latency {
            self.invalidate
                .fire(PluginInvalidation::Latency { samples });
        }
        if let Some(tail) = tail {
            self.invalidate.fire(PluginInvalidation::Tail { tail });
        }
        if io {
            self.invalidate.fire(PluginInvalidation::Io);
        }
        for request in transport {
            self.transport.fire(request);
        }
    }
}

/// How long an off-main-thread call waits for the main thread to run its work
/// (see the module docs, "Threads"). A collector that has never run
/// ([`MainWorkHandle::is_pumped`]) is not waited for at all: the call answers
/// "unavailable" at once, as a call with no main thread does, and a post is
/// refused rather than queued without bound. The decision is [`OffMainWait`]'s.
const OFF_MAIN_DEADLINE: Duration = Duration::from_secs(2);

impl ControlBackend {
    /// Runs `work` on the plugin on the main thread, under the instance lock,
    /// from whichever thread asks. `None` when it cannot be answered: the
    /// collector has never run, or the main thread did not run the work within
    /// [`OFF_MAIN_DEADLINE`].
    fn on_main<R: Send + 'static>(
        &self,
        work: impl FnOnce(MainThreadMarker, &mut dyn Resident) -> R + Send + 'static,
    ) -> Option<R> {
        if let Some(main) = MainThreadMarker::new() {
            return Some(work(main, &mut *self.inner.lock()));
        }
        if !self.work.is_pumped() {
            return None;
        }
        let (answer, wait) = sync_channel(1);
        let inner = Arc::clone(&self.inner);
        self.work.defer(move |main| {
            let _ = answer.send(work(main, &mut *inner.lock()));
        });
        await_answer(
            &wait,
            OffMainWait::new(OFF_MAIN_DEADLINE, Instant::now()),
            Instant::now,
        )
    }

    /// `work` on the plugin on the main thread, answered into an [`Answer`]
    /// and never waited for: at once when this is the main thread, else by the
    /// main-thread job queued here, which the main thread's next tick runs, the
    /// first one included: a question asked before any tick stays pending until
    /// it, as a served plugin's does until its reply. Nothing here bounds the
    /// wait: the session's timer does, for a parameter question. A job dropped unrun cancels the answer.
    fn on_main_answer<R: Send + 'static>(
        &self,
        work: impl FnOnce(MainThreadMarker, &mut dyn Resident) -> R + Send + 'static,
    ) -> Answer<R> {
        let (tx, answer) = Answer::channel();
        if let Some(main) = MainThreadMarker::new() {
            // The receiver is held here: the send cannot fail.
            drop(tx.send(work(main, &mut *self.inner.lock())));
        } else {
            let inner = Arc::clone(&self.inner);
            self.work.defer(move |main| {
                // A dropped receiver has no one to tell.
                drop(tx.send(work(main, &mut *inner.lock())));
            });
        }
        answer
    }

    /// `work`, a state or preset load, on the plugin's [`Writes`] on the main
    /// thread, answered into an [`Answer`] and never waited for: at once when
    /// this is the main thread, else by the job the main thread's next tick
    /// runs. The values the host's writes so far were made against are replaced
    /// by the load: those writes are made stale, and a write made while `work`
    /// runs applies after it. A node that is draining the writes holds the
    /// claim the load needs for the length of one drain: the job queues itself
    /// for the next tick until it has it, or until its answer is dropped.
    /// `lost` answers a lost plugin.
    fn restoring<R: Send + 'static>(
        &self,
        lost: R,
        work: impl FnOnce(MainThreadMarker, &mut dyn Writes) -> R + Send + 'static,
    ) -> Answer<R> {
        let (tx, answer) = Answer::channel();
        let job = Restoring {
            inner: Arc::clone(&self.inner),
            edits: self.edits.clone(),
            queue: self.work.clone(),
            tx,
            lost,
            work: Box::new(work),
        };
        match MainThreadMarker::new() {
            Some(main) => job.run(main),
            None => self.work.defer(move |main| job.run(main)),
        }
        answer
    }

    /// A question about a parameter, answered by the plugin's `Control`:
    /// [`ParamAskError::Lost`] for a lost plugin and
    /// [`Unsupported`](ParamAskError::Unsupported) when `ask` has no figure.
    fn ask_parameter<R: Send + 'static>(
        &self,
        ask: impl FnOnce(MainThreadMarker, &mut dyn Control) -> Option<R> + Send + 'static,
    ) -> Answer<Result<R, ParamAskError>> {
        self.on_main_answer(move |main, instance| match instance.control() {
            None => Err(ParamAskError::Lost),
            Some(control) => ask(main, control).ok_or(ParamAskError::Unsupported),
        })
    }

    /// Queues the main-thread job that tells the plugin's edit controller of
    /// the host's writes, unless one is queued: the controller hears each
    /// parameter's newest value when the main thread runs, the way the
    /// Processor heard it through a block. A collector that has never run has no
    /// main thread to tell it: the writes wait for the next `editor_idle`.
    fn inform_controller_later(&self) {
        if !self.edits.claim_job() {
            return;
        }
        if !self.work.is_pumped() {
            self.edits.release_job();
            return;
        }
        let inner = Arc::clone(&self.inner);
        queue_inform(
            self.work.clone(),
            self.edits.clone(),
            Arc::new(move |main, told| {
                let Some(mut instance) = inner.try_lock() else {
                    return false;
                };
                if let Some(writes) = instance.writes() {
                    for &(id, value) in told {
                        writes.inform_controller(main, id, value);
                    }
                }
                true
            }),
        );
    }

    /// `work` on the plugin now, when this is the main thread and the instance is
    /// not locked; `None` otherwise. Never waits.
    fn try_main<R>(
        &self,
        work: impl FnOnce(MainThreadMarker, &mut dyn Resident) -> R,
    ) -> Option<R> {
        let main = MainThreadMarker::new()?;
        let mut instance = self.inner.try_lock()?;
        Some(work(main, &mut *instance))
    }
}

/// A state or preset load waiting for the claim it needs
/// ([`ControlBackend::restoring`]).
struct Restoring<R> {
    inner: Arc<Mutex<dyn Resident>>,
    edits: super::host_edits::EditPost,
    queue: MainWorkHandle,
    tx: AnswerSender<R>,
    lost: R,
    work: Box<dyn FnOnce(MainThreadMarker, &mut dyn Writes) -> R + Send>,
}

impl<R: Send + 'static> Restoring<R> {
    /// Runs the load on the main thread if no drain holds the claim, else
    /// queues itself again; ends unrun when its answer was dropped.
    fn run(self, main: MainThreadMarker) {
        if self.tx.is_canceled() {
            return;
        }
        let Poll::Ready(_held) = self.edits.restoring() else {
            let queue = self.queue.clone();
            queue.defer(move |main| self.run(main));
            return;
        };
        let answer = match self.inner.lock().writes() {
            Some(writes) => (self.work)(main, writes),
            None => self.lost,
        };
        // A dropped answer has no one to tell.
        drop(self.tx.send(answer));
    }
}

/// The writes no block has applied: the plugin's own record
/// ([`tutti_plugin_types::Writes::pending`]) under the host's, which is the newer for a parameter
/// both hold.
pub(super) fn pending_writes(
    post: &super::host_edits::EditPost,
    writes: &mut dyn Writes,
) -> Vec<(ParamId, Normalized)> {
    tutti_plugin_types::overlay_writes(writes.pending(), post.pending())
}

/// Tells the plugin's edit controller of the host's writes on the main thread's
/// next tick, through `tell`, which answers whether it could (`false`: the
/// instance is locked, as it is while the main thread is inside a call of its
/// own). A job whose `tell` could not puts what it took back and queues another,
/// so no write waits on a lock for good.
pub(super) fn queue_inform(
    work: MainWorkHandle,
    post: super::host_edits::EditPost,
    tell: Arc<dyn Fn(MainThreadMarker, &[(ParamId, Normalized)]) -> bool + Send + Sync>,
) {
    let again = work.clone();
    work.defer(move |main| {
        let told = post.take_inform();
        if told.is_empty() {
            return;
        }
        if !tell(main, &told) {
            post.give_back(told);
        }
        // Written since the take, or not told: another job is owed.
        if post.claim_job() {
            queue_inform(again, post, tell);
        }
    });
}

impl ControlBackend {
    /// [`Lost`](ParamAskError::Lost) for a lost plugin,
    /// [`Unsupported`](ParamAskError::Unsupported) for a plugin that exposes no
    /// value to read or an id it does not have. The host's write to `id` that no
    /// block has applied is stated beside the plugin's value, read first so a
    /// block between the two is not missed.
    pub(crate) fn parameter_value(
        &self,
        id: ParamId,
    ) -> Answer<Result<PluginValue, ParamAskError>> {
        let post = self.edits.clone();
        self.on_main_answer(move |main, instance| {
            let pending = pending_writes(&post, instance.writes().ok_or(ParamAskError::Lost)?);
            let plugin = instance
                .control()
                .ok_or(ParamAskError::Lost)?
                .parameter(main, id)
                .ok_or(ParamAskError::Unsupported)?;
            Ok(PluginValue {
                plugin,
                pending: pending
                    .into_iter()
                    .find_map(|(known, value)| (known == id).then_some(value)),
            })
        })
    }

    pub(crate) fn parameter_descriptors(
        &self,
    ) -> Answer<Result<Vec<ParameterInfo>, ParamAskError>> {
        self.on_main_answer(|main, instance| {
            Ok(instance
                .control()
                .ok_or(ParamAskError::Lost)?
                .parameters(main))
        })
    }

    pub(crate) fn parameter_normalized(
        &self,
        id: ParamId,
        plain: f64,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        self.ask_parameter(move |main, control| control.parameter_normalized(main, id, plain))
    }

    /// Stored in the parameter's slot, from any thread, with no instance lock
    /// and no hop to the main thread: the node applies it at the head of its
    /// next block (`host_edits`). A write is never skipped for a locked
    /// instance, and a newer one replaces one no block has taken.
    ///
    /// The slot holds a `Normalized`, so no out-of-range or NaN value reaches
    /// the plugin. A read-only parameter is written like any other: the
    /// session checks that policy before it hands a write over.
    pub(crate) fn set_parameter_value(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Result<(), ParamWriteError> {
        if self.lost.is_lost() {
            // No node drains a lost plugin's slots: the write is refused at the
            // call, not stored and not counted.
            return Err(ParamWriteError::Lost(id));
        }
        self.edits.write(id, value)?;
        self.inform_controller_later();
        Ok(())
    }

    /// Posted to the plugin's list, which its next main-thread tick drains
    /// ([`tutti_plugin_types::EditPasses::flush_edits`]); a format with no list answers
    /// [`EditOutcome::NotDefined`].
    pub(crate) fn edit(&self, edit: ParamEdit, role: ParamRole) -> EditOutcome {
        match &self.host_edits {
            Some(list)
                if !self.lost.is_lost() && self.class.host_edit(role) == EditOutcome::Queued =>
            {
                list.post(edit);
                EditOutcome::Queued
            }
            _ => EditOutcome::NotDefined,
        }
    }

    /// The format's own conversion ([`Control::parameter_plain`]).
    pub(crate) fn parameter_plain(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<f64, ParamAskError>> {
        self.ask_parameter(move |main, control| control.parameter_plain(main, id, value))
    }

    /// The plugin's display string for `value`, as
    /// [`Control::parameter_text`]
    /// answers it (VST2's only for the value it currently holds).
    pub(crate) fn parameter_text(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<String, ParamAskError>> {
        self.ask_parameter(move |main, control| control.parameter_text(main, id, value))
    }

    /// Parse through the plugin's own parser
    /// ([`Control::parameter_value_from_text`]).
    /// **On VST2 this writes**, since its opcode parses by applying.
    pub(crate) fn parameter_value_from_text(
        &self,
        id: ParamId,
        text: &str,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        let text = text.to_owned();
        self.ask_parameter(move |main, control| control.parameter_value_from_text(main, id, &text))
    }

    /// The plugin's own failure, forwarded rather than dropped, so the caller
    /// can tell "the plugin has no state" from "asking it failed". The host's
    /// writes no block has applied are stated beside the bytes, read before
    /// them so a block between the two is in both rather than neither; nothing
    /// waits for a block.
    pub(crate) fn save_state(
        &self,
        state_use: StateUse,
    ) -> Answer<Result<PluginState, StateError>> {
        let post = self.edits.clone();
        self.on_main_answer(move |main, instance| {
            let pending =
                pending_writes(&post, instance.writes().ok_or(StateError::PluginCrashed)?);
            instance
                .control()
                .ok_or(StateError::PluginCrashed)?
                .save_state(main, state_use)
                .map(|bytes| PluginState { bytes, pending })
                .map_err(StateError::from)
        })
    }

    pub(crate) fn load_state(&self, state: &[u8]) -> Answer<Result<(), StateError>> {
        let state = state.to_vec();
        self.restoring(Err(StateError::PluginCrashed), move |main, writes| {
            writes
                .load_state(main, &state, StateUse::Project)
                .map_err(StateError::from)
        })
    }

    pub(crate) fn load_preset(&self, id: &PresetId) -> Answer<Result<(), PresetError>> {
        let id = id.clone();
        self.restoring(Err(PresetError::Lost), move |main, writes| {
            writes.load_preset(main, &id)
        })
    }

    /// The bypass the plugin holds now, read without waiting for the instance:
    /// `None` when it is locked or this is not the main thread, so a control
    /// tick skips a busy plugin instead of waiting on it.
    pub(crate) fn bypassed(&self, site: OwnBypass) -> Option<bool> {
        self.try_main(|main, instance| {
            let control = instance.control()?;
            match site {
                OwnBypass::Parameter(id) => control.parameter(main, id).map(is_bypassed),
                OwnBypass::Property => control.bypassed(main),
            }
        })
        .flatten()
    }

    /// A property bypass is written on the main thread and only there: the
    /// write runs at once and is [`Lost`](BypassWrite::Lost) when the instance
    /// is locked (a long `editor_idle`), and off the main thread without waiting
    /// for it: an in-process plugin's own property bypass is kept only by a
    /// session ticked on the main thread, where the session makes it.
    pub(crate) fn set_property_bypass(&self, bypassed: bool) -> BypassWrite {
        self.try_main(|main, instance| Some(instance.writes()?.set_bypassed(main, bypassed)))
            .flatten()
            .unwrap_or(BypassWrite::Lost)
    }

    /// Whether the plugin runs in `mode` now: told live where its format takes
    /// it (VST2 always does: the host answers
    /// `audioMasterGetCurrentProcessLevel` whenever the plugin asks), else
    /// reconfigured through the lifecycle so the next activation carries it
    /// (`Instance::set_render_mode`).
    ///
    /// Off the main thread it runs on the main thread's next tick, and is
    /// `false` if that does not come within the deadline.
    /// `InProcessClient::set_render_mode` is the same call on the node's side.
    pub(crate) fn set_render_mode(&self, mode: RenderMode) -> bool {
        self.on_main(move |main, instance| instance.set_render_mode(main, mode))
            .unwrap_or(false)
    }

    /// Whether the plugin is dead: a panic out of a call into it latches the
    /// instance's [`Lost`], which this reads with no lock. A plugin that takes
    /// the host down with it is not observed.
    pub(crate) fn is_crashed(&self) -> bool {
        self.lost.is_lost()
    }

    /// Why the plugin died, latched where the panic was caught.
    pub(crate) fn crash_cause(&self) -> Option<PluginFailure> {
        self.lost.cause()
    }

    /// What the Processor refused when it took the host's writes (an
    /// undeclared or read-only parameter), read from the count it adds to. A
    /// write refused at the call
    /// ([`set_parameter_value`](Self::set_parameter_value)) is not counted.
    pub(crate) fn refused_edits(&self) -> tutti_units::Losses {
        tutti_units::Losses::refused(self.refused.get())
    }
}

/// A plugin's error as the editor's.
fn editor_error(error: PluginError) -> EditorError {
    match error {
        PluginError::Editor(editor) => editor,
        other => EditorError::PluginError(other.to_string()),
    }
}

impl ControlBackend {
    /// `f` on the plugin's `Control` under the instance's lock; `None` when the
    /// plugin is lost.
    fn with_control<R>(&self, f: impl FnOnce(&mut dyn Control) -> R) -> Option<R> {
        self.inner.lock().control().map(f)
    }

    /// An editor call on the plugin's `Control`, its failure as the editor's.
    fn editor<R>(
        &self,
        f: impl FnOnce(&mut dyn Control) -> tutti_plugin_types::PluginResult<R>,
    ) -> Result<R, EditorError> {
        self.with_control(f)
            .unwrap_or(Err(PluginError::Editor(EditorError::PluginCrashed)))
            .map_err(editor_error)
    }

    /// The format's automation-state call, on the main thread
    /// ([`Control::set_automation_state`]): [`Unsupported`](AutomationModeError::Unsupported)
    /// for a plugin without the channel, [`PluginDead`](AutomationModeError::PluginDead)
    /// once it is lost, and [`Dropped`](AutomationModeError::Dropped) when the
    /// main thread does not run the call (nothing pumps it, or it did not
    /// within the deadline); a later call may land.
    pub(crate) fn set_automation_mode(
        &self,
        mode: AutomationMode,
    ) -> Result<(), AutomationModeError> {
        match self.on_main(move |main, instance| {
            instance
                .control()
                .map(|control| control.set_automation_state(main, mode))
        }) {
            Some(Some(true)) => Ok(()),
            Some(Some(false)) => Err(AutomationModeError::Unsupported {
                format: self.format.to_string(),
            }),
            Some(None) => Err(AutomationModeError::PluginDead),
            None => Err(AutomationModeError::Dropped),
        }
    }

    pub(crate) fn set_track_info(
        &self,
        main: MainThreadMarker,
        info: &TrackInfo,
    ) -> Result<(), PushError> {
        self.with_control(|c| c.set_track_info(main, info))
            .unwrap_or(Err(PushError::Disconnected))
    }

    pub(crate) fn wiring(&self, main: MainThreadMarker) -> Option<PluginWiring> {
        self.with_control(|c| c.wiring(main))
    }

    pub(crate) fn arm_plugin_midi_learn(
        &self,
        main: MainThreadMarker,
        armed: bool,
    ) -> Result<(), PluginLearnError> {
        self.with_control(|c| c.arm_plugin_midi_learn(main, armed))
            .unwrap_or(Err(PluginLearnError::Lost))
    }

    pub(crate) fn presets(&self, main: MainThreadMarker) -> Result<Vec<PluginPreset>, PresetError> {
        self.with_control(|c| c.presets(main))
            .ok_or(PresetError::Lost)
    }

    pub(crate) fn current_preset(&self, main: MainThreadMarker) -> Option<PresetId> {
        self.with_control(|c| c.current_preset(main)).flatten()
    }

    pub(crate) fn open_editor(
        &self,
        main: MainThreadMarker,
        parent: WindowHandle,
        scale: ContentScale,
    ) -> Result<EditorOpened<dpi::Size>, EditorError> {
        self.editor(|c| c.open_editor(main, parent, scale))
    }

    pub(crate) fn open_floating_editor(
        &self,
        main: MainThreadMarker,
    ) -> Result<EditorOpened<()>, EditorError> {
        self.editor(|c| c.open_floating_editor(main))
    }

    pub(crate) fn set_editor_scale(
        &self,
        main: MainThreadMarker,
        scale: ContentScale,
    ) -> Result<(), EditorError> {
        self.editor(|c| c.set_editor_scale(main, scale))
    }

    pub(crate) fn editor_key(
        &self,
        main: MainThreadMarker,
        event: KeyEvent,
    ) -> Result<KeyUse, EditorError> {
        self.editor(|c| c.editor_key(main, event))
    }

    pub(crate) fn close_editor(&self, main: MainThreadMarker) {
        let _ = self.with_control(|c| c.close_editor(main));
    }

    pub(crate) fn editor_wakeups(&self, main: MainThreadMarker, out: &mut Wakeups) {
        let _ = self.with_control(|c| c.wakeups(main, out));
    }

    pub(crate) fn editor_wake(
        &self,
        main: MainThreadMarker,
        ready: &[tutti_plugin_ipc_ffi::Ready],
        now: Instant,
    ) {
        let _ = self.with_control(|c| c.wake(main, ready, now));
    }

    pub(crate) fn set_editor_size(
        &self,
        main: MainThreadMarker,
        requested: EditorSize,
    ) -> Result<dpi::Size, EditorError> {
        self.editor(|c| c.set_editor_size(main, requested.get()))
    }

    pub(crate) fn editor_capabilities(&self, main: MainThreadMarker) -> EditorCapabilities {
        self.with_control(|c| c.editor_capabilities(main))
            .unwrap_or_default()
    }

    pub(crate) fn poll_editor_resize_request(&self, main: MainThreadMarker) -> Option<dpi::Size> {
        self.with_control(|c| c.poll_editor_resize_request(main))
            .flatten()
    }

    pub(crate) fn dropped_parameter_events(&self) -> tutti_units::Losses {
        tutti_units::Losses::lost(
            self.inner
                .lock()
                .edit_passes()
                .map_or(0, |passes| passes.dropped_reported_edits()),
        )
    }

    pub(crate) fn refused_off_thread_calls(&self) -> tutti_units::Calls {
        self.with_control(|c| c.refused_off_thread_calls())
            .unwrap_or(tutti_units::Calls::ZERO)
    }

    pub(crate) fn panicked_callbacks(&self) -> tutti_units::Calls {
        self.with_control(|c| c.panicked_callbacks())
            .unwrap_or(tutti_units::Calls::ZERO)
    }

    pub(crate) fn log_lines_lost(&self) -> tutti_units::Losses {
        self.with_control(|c| c.log_lines_lost())
            .unwrap_or(tutti_units::Losses::NONE)
    }

    pub(crate) fn editor_idle(&self, main: MainThreadMarker) {
        let (changes, param_changes) = {
            let mut instance = self.inner.lock();
            // What the plugin changed about itself since the last pump: the
            // figures an activation read (a rate change that finished here, once
            // the audio thread handed its Processor back), and what the plugin
            // asked for. Re-read here, on the main thread, where a latency or
            // tail query belongs.
            let changes = instance.pump(main);
            let param_changes = match instance.control() {
                Some(control) => {
                    control.editor_idle(main);
                    // The host writes no job told the controller of (made before
                    // the collector first ran), then the values the graph drove:
                    // the plugin's editor shows what it runs.
                    if let Some(writes) = instance.writes() {
                        let told = self.edits.take_inform();
                        for (id, value) in told.into_iter().chain(self.edits.take_driven()) {
                            writes.inform_controller(main, id, value);
                        }
                    }
                    instance.drain_param_changes(main)
                }
                // A lost plugin has nothing to idle; what it reported is told.
                None => Vec::new(),
            };
            (changes, param_changes)
        };
        // Drain any plugin-internal parameter changes (knob movement on
        // the editor surface) and forward them to the user sink. Fires
        // on the GUI thread — same threading contract as the parameter
        // sink callback for the subprocess backend (which fires on the
        // bridge thread). After the lock is released: a callback may call back.
        self.param_sink.fire_all(param_changes);
        self.reporting.deliver(changes);
    }
}

/// The main-thread job that tells a plugin's edit controller of the host's
/// writes, over the fake controller that records what it is told.
#[cfg(test)]
mod inform_tests {
    use super::*;
    use tutti_fixtures::main_thread;
    use tutti_plugin_types::fake::{Call, FakePlugin};
    use tutti_plugin_types::{Activation, Loaded, MainWork, MaxBlock, Prepare};

    /// A fake whose controller is told through `queue_inform`, and the post
    /// that feeds it.
    fn rig() -> (
        FakePlugin,
        super::super::host_edits::EditPost,
        Arc<Mutex<tutti_plugin_types::fake::FakeController>>,
    ) {
        let (fake, loaded) = FakePlugin::new();
        fake.declare(&[(ParamId::new(1), false), (ParamId::new(2), false)]);
        let prepare = Prepare::new(
            tutti_units::SampleRate::SR_48K,
            MaxBlock::new(tutti_plugin_types::Samples::new(64)).expect("a block"),
        );
        let Ok(Activation {
            processor: _processor,
            controller,
            ..
        }) = loaded.activate(main_thread(), prepare)
        else {
            panic!("the fake activates");
        };
        let (post, _port) =
            super::super::host_edits::host_edits([ParamId::new(1), ParamId::new(2)]);
        (fake, post, Arc::new(Mutex::new(controller)))
    }

    fn informs(fake: &FakePlugin) -> Vec<(ParamId, f64)> {
        fake.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::InformController(id, value) => Some((id, value.get())),
                _ => None,
            })
            .collect()
    }

    /// The `tell` of a controller that is always free.
    fn tell_of(
        controller: &Arc<Mutex<tutti_plugin_types::fake::FakeController>>,
    ) -> Arc<dyn Fn(MainThreadMarker, &[(ParamId, Normalized)]) -> bool + Send + Sync> {
        let controller = Arc::clone(controller);
        Arc::new(move |main, told| {
            let Some(mut controller) = controller.try_lock() else {
                return false;
            };
            for &(id, value) in told {
                tutti_plugin_types::Writes::inform_controller(&mut *controller, main, id, value);
            }
            true
        })
    }

    /// **A host write reaches the edit controller on the main thread, one value
    /// per parameter, the newest.** Three writes to two parameters before the
    /// main thread runs tell the controller of two values; a later write is told
    /// by the next job.
    #[test]
    fn the_controller_is_told_each_parameters_newest_write_on_the_main_thread() {
        let (collector, work) = MainWork::new();
        let (fake, post, controller) = rig();
        let (one, two) = (ParamId::new(1), ParamId::new(2));
        post.write(one, Normalized::of(0.25)).unwrap();
        post.write(two, Normalized::of(0.5)).unwrap();
        post.write(one, Normalized::of(0.75)).unwrap();
        assert!(post.claim_job());
        queue_inform(work.clone(), post.clone(), tell_of(&controller));
        assert!(
            informs(&fake).is_empty(),
            "nothing before the main thread runs"
        );
        collector.run(main_thread());
        assert_eq!(informs(&fake), [(one, 0.75), (two, 0.5)]);

        post.write(two, Normalized::of(0.125)).unwrap();
        assert!(post.claim_job());
        queue_inform(work, post, tell_of(&controller));
        collector.run(main_thread());
        assert_eq!(informs(&fake).last(), Some(&(two, 0.125)));
    }

    /// **A job that finds the instance busy waits for the next tick and loses
    /// nothing.**
    #[test]
    fn a_busy_instance_is_told_on_the_next_tick() {
        let (collector, work) = MainWork::new();
        let (fake, post, controller) = rig();
        let one = ParamId::new(1);
        post.write(one, Normalized::of(0.25)).unwrap();
        assert!(post.claim_job());
        queue_inform(work, post, tell_of(&controller));
        let held = controller.lock();
        collector.run(main_thread());
        assert!(informs(&fake).is_empty(), "busy: nothing told yet");
        drop(held);
        collector.run(main_thread());
        assert_eq!(informs(&fake), [(one, 0.25)]);
    }

    /// **A write made before the main thread has ever run is told to the
    /// controller by the first tick that runs after it**, not left until
    /// another write comes.
    #[test]
    fn a_write_made_before_the_first_pump_reaches_the_controller_at_the_next_tick() {
        let (collector, work) = MainWork::new();
        let (fake, loaded) = FakePlugin::new();
        let id = ParamId::new(1);
        fake.declare(&[(id, false)]);
        let main = main_thread();
        let wiring = tutti_plugin_types::Driven::wiring(&loaded, main);
        let descriptor = loaded.info().clone();
        let prepare = Prepare::new(
            tutti_units::SampleRate::SR_48K,
            MaxBlock::new(tutti_plugin_types::Samples::new(64)).expect("a block"),
        );
        let Ok(activation) = loaded.activate(main, prepare) else {
            panic!("the fake activates");
        };
        let client = crate::client_over::<tutti_plugin_types::fake::FakeLoaded, f32>(
            activation,
            prepare,
            descriptor.clone(),
            &wiring,
            [id],
            0,
            None,
        )
        .expect("the fake is narrow");
        let inner = Arc::clone(&client.inner);
        let (post, _port) = super::super::host_edits::host_edits([id]);
        let lost = inner.lock().lost_latch();
        let backend = ControlBackend {
            lost,
            refused: tutti_rt::tally(),
            host_edits: None,
            inner,
            param_sink: ParameterChangeSink::new(),
            edits: post,
            reporting: Reporting {
                invalidate: crate::InvalidateSink::new(),
                transport: crate::TransportSink::new(),
                settings_only: false,
            },
            format: descriptor.class.format_name(),
            class: descriptor.class,
            work,
        };

        backend
            .set_parameter_value(id, Normalized::of(0.25))
            .expect("declared");
        collector.run(main);
        assert!(informs(&fake).is_empty(), "no job was queued unpumped");
        backend.editor_idle(main);
        assert_eq!(informs(&fake), [(id, 0.25)]);
    }
}

/// The off-main-thread routing of the handle's methods (`on_main`), against the
/// reference VST2 plugin. The expiry rule is `off_main_wait`'s, tested there
/// over constructed instants.
#[cfg(test)]
mod off_main_tests {
    use tutti_fixtures::main_thread;
    use tutti_plugin_types::{
        AutomationMode, AutomationModeError, MainWork, MainWorkHandle, ParamAskError, PluginState,
        PluginValue, RenderMode, StateUse,
    };
    use tutti_units::ParamId;
    use tutti_units::{Normalized, SampleRate};
    use tutti_vst2_host::Vst2Loaded;

    use crate::PluginHandle;

    /// The node of the probe, prepared and driven by hand.
    type Unit = tutti_graph::contract::Direct<crate::PluginNode<Vst2Loaded>>;

    /// The probe, loaded in process on this thread, which is not the main thread
    /// (the harness runs tests on threads it spawns), with a thread standing in for
    /// the main thread's tick: every call through the handle hops to it.
    fn loaded() -> (Unit, PluginHandle, tutti_fixtures::Pump) {
        let (collector, work) = MainWork::new();
        let pump = tutti_fixtures::pump(collector);
        let (unit, handle) = load(&work);
        (unit, handle, pump)
    }

    /// The state the plugin saves for a project, waited for.
    fn saved(handle: &PluginHandle) -> PluginState {
        futures_lite::future::block_on(handle.save_state(StateUse::Project))
            .expect("answered")
            .expect("the probe saves")
    }

    /// The probe, loaded in process, with parameter 1 written to 0.75 and one
    /// block run, which applies it; its main-thread work goes to `work`.
    fn load(work: &MainWorkHandle) -> (Unit, PluginHandle) {
        let (client, handle) = crate::load_client::<Vst2Loaded, f32>(
            main_thread(),
            work,
            &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
        let mut unit = Unit::new(client.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
        handle
            .send_parameter(ParamId::new(1), Normalized::of(0.75))
            .expect("a declared parameter");
        unit.block();
        (unit, handle)
    }

    /// **A pool thread's call on the handle is answered by the main thread's
    /// tick**, with the real values: the state equals one saved on the main
    /// thread, and the parameter reads what was written. This is what the
    /// session's snapshot and parameter-mirror tasks do.
    #[test]
    fn a_pool_threads_calls_are_answered_by_the_main_threads_tick() {
        let (_unit, handle, _pump) = loaded();
        let expected = saved(&handle);
        let id = ParamId::new(1);
        let job = {
            let handle = handle.clone();
            std::thread::spawn(move || {
                (
                    saved(&handle),
                    futures_lite::future::block_on(handle.parameter_value(id)).and_then(Result::ok),
                )
            })
        };
        let (state, value) = job.join().expect("the job returns");
        assert_eq!(state, expected, "saved off the main thread");
        assert_eq!(value.map(|v| v.plugin.get()), Some(0.75));
    }

    /// **With a collector that has never run, an off-main question is queued
    /// and answered by the first pump**, a state save and a preset load as a
    /// parameter read.
    #[test]
    fn a_never_run_collector_queues_the_question_for_the_first_pump() {
        let (collector, work) = MainWork::new();
        let (_unit, handle) = load(&work);
        let id = ParamId::new(1);
        let (state, value) = std::thread::spawn(move || {
            (
                handle.save_state(StateUse::Project),
                handle.parameter_value(id),
            )
        })
        .join()
        .expect("the job returns");
        assert_eq!(collector.run(main_thread()), 2, "both were queued");
        let state = futures_lite::future::block_on(state)
            .expect("the first pump answered")
            .expect("saved");
        assert!(!state.bytes.is_empty());
        assert_eq!(
            futures_lite::future::block_on(value)
                .and_then(Result::ok)
                .map(|v| v.plugin.get()),
            Some(0.75)
        );
    }

    /// **A state load waits for the claim a drain holds, runs on the tick that
    /// finds it free, and is never run once its answer is dropped.** The
    /// host's writes are made stale by a load that runs, so a write still
    /// pending after a tick says no load ran.
    #[test]
    fn a_restore_waits_for_a_drain_and_a_dropped_one_never_runs() {
        use futures_lite::future::{block_on, poll_once};
        let (collector, work) = MainWork::new();
        let main = main_thread();
        let (client, handle) = crate::load_client::<Vst2Loaded, f32>(
            main,
            &work,
            &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
        let port = client
            .edits
            .clone()
            .expect("an in-process client has host edits");
        let id = ParamId::new(1);
        let pending = |collector: &MainWork| {
            let save = handle.save_state(StateUse::Project);
            collector.run(main);
            block_on(save).expect("answered").expect("saved").pending
        };
        let save = handle.save_state(StateUse::Project);
        collector.run(main);
        let bytes = block_on(save).expect("answered").expect("saved").bytes;
        handle
            .send_parameter(id, Normalized::of(0.5))
            .expect("a declared parameter");

        // A load whose answer was dropped before its tick never runs: the
        // write it would make stale is still pending.
        drop(handle.load_state(&bytes));
        collector.run(main);
        assert_eq!(
            pending(&collector),
            [(id, Normalized::of(0.5))],
            "a dropped load did not run"
        );

        let mut waiting = handle.load_state(&bytes);
        // The drain holds the claim for the length of its callback.
        let drained = port.drain(|_, _, _| {
            assert_eq!(
                collector.run(main),
                1,
                "the job ran and found the claim held"
            );
            assert!(
                block_on(poll_once(&mut waiting)).is_none(),
                "the load is not answered while a drain holds the claim"
            );
        });
        assert!(drained.is_some(), "the drain took the write");
        assert_eq!(
            collector.run(main),
            1,
            "the tick after the drain ran the load"
        );
        assert_eq!(block_on(waiting), Some(Ok(())));
        assert!(
            pending(&collector).is_empty(),
            "the load made the host's write stale"
        );
    }

    /// **The parameter reads answer on the main thread**: the catalog lists
    /// the probe's parameters, the value is the one written, and the text
    /// and parse are the plugin's own (a text it cannot parse is `None`, never a
    /// default that looks like an answer).
    #[test]
    fn the_parameter_reads_answer_on_the_main_thread() {
        let (_unit, handle, _pump) = loaded();
        let catalog = futures_lite::future::block_on(handle.parameter_descriptors())
            .expect("answered")
            .expect("the probe lists");
        assert!(catalog.iter().any(|p| p.id() == ParamId::new(1)));
        assert_eq!(
            futures_lite::future::block_on(handle.parameter_value(ParamId::new(1)))
                .and_then(Result::ok)
                .map(|v| v.plugin.get()),
            Some(0.75)
        );
        let text = futures_lite::future::block_on(
            handle.parameter_text(ParamId::new(1), Normalized::of(0.75)),
        );
        assert!(
            matches!(&text, Some(Ok(t)) if t.contains("0.75")),
            "the plugin's own display string: {text:?}"
        );
        assert_eq!(
            futures_lite::future::block_on(
                handle.parameter_value_from_text(ParamId::new(1), "no such value")
            ),
            Some(Err(ParamAskError::Unsupported)),
            "a text the plugin cannot parse leaves the field where it was"
        );
    }

    /// **A parameter write lands on the plugin** at the head of the next block.
    #[test]
    fn a_parameter_write_lands_on_the_plugin() {
        let (mut unit, handle, _pump) = loaded();
        handle
            .send_parameter(ParamId::new(1), Normalized::of(0.25))
            .expect("a declared parameter");
        unit.block();
        assert_eq!(
            futures_lite::future::block_on(handle.parameter_value(ParamId::new(1)))
                .and_then(Result::ok)
                .map(|v| v.plugin.get()),
            Some(0.25)
        );
    }

    /// **An app entry written to the node's translation moves its parameter at
    /// the next block**: a Control Change on any channel lands on parameter 1 by
    /// the word over the full 32-bit scale.
    #[test]
    fn an_app_midi_entry_written_to_the_translation_moves_its_parameter() {
        let (mut unit, handle, _pump) = loaded();
        let word = 0x4000_0000_u32;
        unit.node
            .client
            .midi_translation()
            .write_app(&[tutti_plugin_types::MidiAssignment {
                channel: None,
                source: tutti_plugin_types::MidiSource::ControlChange(tutti_ump::U7::of(1)),
                param: ParamId::new(1),
            }]);
        let port = tutti_graph::Node::shape(&*unit.node)
            .event_input(0)
            .expect("an event input");
        unit.events(
            port,
            &[tutti_graph::Event::midi(
                tutti_graph::Offset::of(
                    tutti_plugin_types::Samples::new(0),
                    tutti_plugin_types::Samples::new(64),
                ),
                tutti_fixtures::midi::cc(
                    tutti_ump::MidiChannel::of(5),
                    tutti_ump::CCNumber::MOD_WHEEL,
                    word,
                ),
            )],
        );
        unit.block();
        let read = futures_lite::future::block_on(handle.parameter_value(ParamId::new(1)))
            .and_then(Result::ok)
            .map(|v| v.plugin.get())
            .expect("a declared parameter");
        let expected = f64::from(word) / f64::from(u32::MAX);
        assert!((read - expected).abs() < 1e-6, "{read} against {expected}");
    }

    /// **A write made while the instance is locked is not lost**: the instance
    /// is held (as a long `editor_idle` holds it), a write is made and the main
    /// thread ticks, and once the lock is released the next block applies the
    /// write. A write that was posted to the main thread and skipped on a busy
    /// instance would leave the plugin at the value before it.
    #[test]
    fn a_write_made_while_the_instance_is_locked_lands_on_the_next_block() {
        let (collector, work) = MainWork::new();
        // Run once, so a post is queued rather than refused as unpumped.
        collector.run(main_thread());
        let (mut unit, handle) = load(&work);
        let instance = std::sync::Arc::clone(&unit.node.client.inner);
        let held = instance.lock();
        handle
            .send_parameter(ParamId::new(1), Normalized::of(0.25))
            .expect("a declared parameter");
        collector.run(main_thread());
        drop(held);
        unit.block();
        let _pump = tutti_fixtures::pump(collector);
        assert_eq!(
            futures_lite::future::block_on(handle.parameter_value(ParamId::new(1)))
                .and_then(Result::ok)
                .map(|v| v.plugin.get()),
            Some(0.25)
        );
    }

    /// **A read after a write with no block answers the plugin's old value and
    /// the new one pending, and a block makes it the plugin's.** The read waits
    /// for no block: the plugin reads what it held, the host's record says what
    /// was written since.
    #[test]
    fn a_read_after_a_write_with_no_block_states_the_write_pending() {
        let (mut unit, handle, _pump) = loaded();
        let id = ParamId::new(1);
        let read = || {
            futures_lite::future::block_on(handle.parameter_value(id))
                .and_then(Result::ok)
                .expect("a declared parameter")
        };
        assert_eq!(read(), PluginValue::new(Normalized::of(0.75)));
        handle
            .send_parameter(id, Normalized::of(0.25))
            .expect("a declared parameter");
        assert_eq!(
            read(),
            PluginValue {
                plugin: Normalized::of(0.75),
                pending: Some(Normalized::of(0.25)),
            },
            "no block has run: the plugin still holds the old value"
        );
        unit.block();
        assert_eq!(read(), PluginValue::new(Normalized::of(0.25)));
    }

    /// **A save after a write with no block states the write in `pending`, and
    /// a block makes it the plugin's.** The bytes are the plugin's as it holds
    /// it (the chunk of this probe does not follow its parameters); the write is
    /// beside them, and a state restored with it replays it.
    #[test]
    fn a_save_after_a_write_with_no_block_states_the_write_pending() {
        let (mut unit, handle, _pump) = loaded();
        let id = ParamId::new(1);
        let applied = saved(&handle);
        assert!(
            applied.pending.is_empty(),
            "the load's block applied its write"
        );
        handle
            .send_parameter(id, Normalized::of(0.25))
            .expect("a declared parameter");
        let held = saved(&handle);
        assert_eq!(held.pending, [(id, Normalized::of(0.25))]);
        assert_eq!(held.bytes, applied.bytes, "the plugin has not changed");
        unit.block();
        let after = saved(&handle);
        assert!(after.pending.is_empty(), "the block applied the write");
    }

    /// **A write to a parameter the plugin does not declare fails at the call**,
    /// naming it, from any thread.
    #[test]
    fn a_write_to_an_unknown_parameter_fails_at_the_call() {
        let (_unit, handle, _pump) = loaded();
        assert_eq!(
            handle.send_parameter(ParamId::new(9_999), Normalized::of(0.5)),
            Err(tutti_plugin_types::ParamWriteError::Undeclared(
                ParamId::new(9_999)
            ))
        );
    }

    /// **The state saved on the main thread is the plugin's own**: not
    /// `Unavailable` (nothing waited) and not empty.
    #[test]
    fn the_state_saves_on_the_main_thread() {
        let (_unit, handle, _pump) = loaded();
        let state = saved(&handle);
        assert!(!state.bytes.is_empty());
    }

    /// **The render mode is accepted** (VST2 answers the process level from a
    /// host callback, so there is nothing to decline).
    #[test]
    fn the_render_mode_is_accepted_on_the_main_thread() {
        let (_unit, handle, _pump) = loaded();
        assert!(handle.announce_render_mode(RenderMode::Offline));
        assert!(handle.announce_render_mode(RenderMode::Realtime));
    }

    /// **A VST2 plugin that advertises the soft bypass and refuses it claims no
    /// bypass of its own**: the reference plugin answers `canDo(bypass)` and
    /// declines `effSetBypass`, so its node keeps the executor's bypass and the
    /// handle writes nothing.
    #[test]
    fn a_plugin_that_refuses_its_soft_bypass_claims_no_bypass_of_its_own() {
        let (_unit, handle, _pump) = loaded();
        assert_eq!(handle.loaded().own_bypass, None);
        assert_eq!(
            handle.set_bypassed(true),
            tutti_plugin_types::BypassWrite::NoOwnBypass
        );
    }

    /// **The automation advisory reaches an in-process plugin that takes it**:
    /// the reference VST2 plugin carries the channel, so the call on the handle
    /// answers `Ok` from a thread that is not the main one (the pump runs it).
    #[test]
    fn the_automation_advisory_is_delivered_in_process() {
        let (_unit, handle, _pump) = loaded();
        assert_eq!(handle.set_automation_mode(AutomationMode::Writing), Ok(()));
    }

    /// **A healthy in-process plugin reads alive, with no refusal and zero
    /// block counts, and a `terminate` ends nothing**: there is no process to
    /// end.
    #[test]
    fn a_healthy_in_process_plugin_reads_alive() {
        let (_unit, handle, _pump) = loaded();
        assert!(!handle.is_crashed());
        assert!(matches!(handle.status(), crate::PluginStatus::Alive));
        assert_eq!(
            handle.block_counts(),
            tutti_plugin_types::PipelineCounts::default()
        );
        handle.terminate(tutti_plugin_types::TerminationReason::Hung {
            blocks: 16,
            held: std::time::Duration::from_secs(5),
        });
        assert!(
            matches!(handle.status(), crate::PluginStatus::Alive),
            "there is no process to end"
        );
    }
    /// **The calls that wait for the main thread refuse when nothing has ever
    /// pumped it, and the questions stay pending until the first pump answers
    /// them**: a render mode is refused (`false`) and the advisory is `Dropped`,
    /// never a default that looks like an answer, while the catalog, the text and
    /// the parse are asked and answered by the pump that comes, as a served
    /// plugin's are by its reply.
    #[test]
    fn an_unpumped_main_thread_refuses_the_calls_it_waits_for_and_answers_the_questions_at_its_first_pump()
     {
        let (collector, work) = MainWork::new();
        let (_unit, handle) = load(&work);
        let (catalog, text, from_text, mode, automation) = std::thread::spawn(move || {
            (
                handle.parameter_descriptors(),
                handle.parameter_text(ParamId::new(1), Normalized::of(0.75)),
                handle.parameter_value_from_text(ParamId::new(1), "0.5"),
                handle.announce_render_mode(RenderMode::Offline),
                handle.set_automation_mode(AutomationMode::Off),
            )
        })
        .join()
        .expect("the job returns");
        assert!(!mode);
        assert_eq!(automation, Err(AutomationModeError::Dropped));
        // Asked before any pump: nothing has answered yet.
        let mut text = std::pin::pin!(text);
        assert_eq!(
            futures_lite::future::block_on(futures_lite::future::poll_once(&mut text)),
            None,
            "pending, not refused"
        );
        collector.run(main_thread());
        assert!(
            futures_lite::future::block_on(catalog)
                .and_then(Result::ok)
                .is_some_and(|list| list.iter().any(|p| p.id() == ParamId::new(1)))
        );
        assert!(matches!(
            futures_lite::future::block_on(text),
            Some(Ok(t)) if t.contains("0.75")
        ));
        // The probe declines `effString2Parameter` unless its switch is set, so
        // the pumped parse answers that the plugin has no parse for the text.
        assert_eq!(
            futures_lite::future::block_on(from_text),
            Some(Err(ParamAskError::Unsupported))
        );
    }
}
