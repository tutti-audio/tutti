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
//! [`MainThreadMarker`]. The calls that take none work from any thread and
//! never wait for the main thread: a question (`on_main_answer`) is answered
//! into an [`Answer`] at the owner's next tick
//! ([`MainWork`](tutti_plugin_types::MainWork); `Session::update` runs it
//! every tick), and an advisory (the render mode, the automation mode) is a
//! level owed to the main thread beside the host's parameter writes
//! ([`Owed`]): the newest of each is kept, one job tells the plugin all that is
//! owed, and the call answers that it was accepted.

use std::sync::Arc;
use std::task::Poll;
use tutti_plugin_types::{
    EditOutcome, MainThreadMarker, MainWorkHandle, ParamEdit, ParamRole, PluginClass, PluginState,
    PluginValue, StateUse,
};

use tutti_platform::Instant;
use tutti_rt::{Mutex, PushError};

use super::host_edits::{Level, Owed};
use super::instance::{Changes, Instance, Lost};
use crate::ParameterChangeSink;
use tutti_plugin_types::{
    Answer, AnswerSender, AutomationMode, BypassWrite, ContentScale, Control, EditorCapabilities,
    EditorError, EditorOpened, EditorSize, KeyEvent, KeyUse, OwnBypass, ParamAskError,
    ParamWriteError, PluginError, PluginPreset, PluginWiring, PresetError, PresetId, StateError,
    TrackInfo, Wakeups, WindowHandle, Writes, is_bypassed,
};
use tutti_plugin_types::{InProcess, ParameterInfo, PluginFailure, RenderMode};
use tutti_units::Normalized;
use tutti_units::ParamId;

/// The plugin's lifecycle as the control side reaches it: what
/// [`ControlBackend`] calls under the instance's lock, so one object serves a
/// plugin of any format. Implemented by [`Instance`], which the node's typed
/// `Arc<Mutex<Instance<L>>>` coerces from.
pub(crate) trait Resident: Send {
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
    /// Tells the plugin the render mode it runs in ([`Instance::tell_render_mode`]),
    /// with no node's Processor to hand back.
    fn tell_render_mode(&mut self, main: MainThreadMarker, mode: RenderMode);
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

    fn tell_render_mode(&mut self, main: MainThreadMarker, mode: RenderMode) {
        Instance::tell_render_mode(self, main, mode);
    }
}

/// Bundles the shared Mutex with the parameter-change sink so editor
/// idle calls can drain plugin-internal automation events and notify
/// the user-installed callback.
pub(crate) struct ControlBackend {
    pub(crate) inner: Arc<Mutex<dyn Resident>>,
    pub(crate) param_sink: ParameterChangeSink,
    /// The host's parameter writes, which the node drains at the head of its
    /// next block (`host_edits`).
    pub(crate) edits: super::host_edits::EditPost,
    /// Where what a pump finds is delivered: a re-read that found the
    /// plugin's latency, tail or pins moved (`PluginHandle::subscribe`).
    pub(crate) reporting: Reporting,
    /// Whether the plugin is lost, and why: what the handle's health reads.
    pub(crate) lost: Arc<Lost>,
    /// The writes the plugin's Processor refused when it took them
    /// ([`Control::refused_edits`]), across activations.
    pub(crate) refused: tutti_rt::Tally<u64>,
    /// Where the host's gestures toward the plugin are posted, for a format
    /// that defines one ([`tutti_plugin_types::Driven::host_edits`]); the plugin's own list, read
    /// when it was wired.
    pub(crate) host_edits: Option<Arc<tutti_plugin_types::HostEdits>>,
    /// The queue of the plugin's transport requests, for a format that has
    /// them and a host that built one
    /// ([`tutti_plugin_types::Driven::transport_cells`]); the plugin's own,
    /// read when it was wired.
    pub(crate) transport_cells: Option<tutti_plugin_types::TransportCells>,
    /// The plugin's class, which says what host gesture its format defines.
    pub(crate) class: PluginClass,
    /// The collector of the plugin's owner: where an off-main call posts its
    /// work for the main thread's next tick.
    pub(crate) work: MainWorkHandle,
}

/// Where what a pump finds is delivered: the invalidations
/// ([`InvalidateSink`](crate::InvalidateSink)) and the bell of the taker of the
/// plugin's transport requests.
#[derive(Clone, Debug)]
pub(crate) struct Reporting {
    pub(crate) invalidate: crate::InvalidateSink,
    /// The taker's bell, rung by a pump that finds a transport request waiting.
    pub(crate) transport: tutti_plugin_types::BellSlot,
    /// Deliver only what the instance reports of a setting (a refused rate,
    /// its restoring, a mode not applied): an out-of-process plugin's own
    /// listener reports the rest.
    pub(crate) settings_only: bool,
}

impl Reporting {
    /// Delivers what a pump found, in the order the plugin did it: what the
    /// instance reported of itself (a refused rate, a death), the figures an
    /// activation re-read, the pins, then the transport bell. Never under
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
        if transport {
            self.transport.ring();
        }
    }
}

impl ControlBackend {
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
    /// runs applies after it (`post.restoring()` holds the claim the writes are
    /// drained under for the length of the load, so the load is ordered before
    /// any write made while it runs; a call off main defers the job and is
    /// unchanged). A node that is draining the writes holds the
    /// claim the load needs for the length of one drain: the job queues itself
    /// for the next tick until it has it, or until its answer is dropped.
    ///
    /// The outer error is `lost` for a plugin already lost at the call: nothing
    /// was started, as the served hosting refuses a gone plugin. A plugin lost
    /// after the job is queued answers `lost` in the answer.
    fn restoring<T: Send + 'static, E: Send + 'static>(
        &self,
        lost: fn() -> E,
        work: impl FnOnce(MainThreadMarker, &mut dyn Writes) -> Result<T, E> + Send + 'static,
    ) -> Result<Answer<Result<T, E>>, E> {
        if self.lost.is_lost() {
            return Err(lost());
        }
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
        Ok(answer)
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
        queue_tell(
            Arc::clone(&self.inner),
            self.edits.clone(),
            self.work.clone(),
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
struct Restoring<T, E> {
    inner: Arc<Mutex<dyn Resident>>,
    edits: super::host_edits::EditPost,
    queue: MainWorkHandle,
    tx: AnswerSender<Result<T, E>>,
    lost: fn() -> E,
    work: Box<dyn FnOnce(MainThreadMarker, &mut dyn Writes) -> Result<T, E> + Send>,
}

impl<T: Send + 'static, E: Send + 'static> Restoring<T, E> {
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
            None => Err((self.lost)()),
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

/// Tells the plugin what is owed it on the main thread's next tick, through
/// `tell`, which answers whether it could (`false`: the instance is locked, as it
/// is while the main thread is inside a call of its own). A job whose `tell`
/// could not puts what it took back and queues another, so nothing owed waits on
/// a lock for good.
pub(super) fn queue_owed(
    work: MainWorkHandle,
    post: super::host_edits::EditPost,
    tell: Arc<dyn Fn(MainThreadMarker, &Owed) -> bool + Send + Sync>,
) {
    queue_job(
        work,
        Arc::new(move |main, requeue| {
            let owed = post.take_owed();
            if owed.is_empty() {
                return false;
            }
            if !tell(main, &owed) {
                post.give_back(owed);
            }
            // Owed since the take, or not told: another job is owed.
            requeue && post.claim_job()
        }),
    );
}

/// [`queue_owed`] telling `inner`: the job of whatever claimed the post's job.
fn queue_tell(
    inner: Arc<Mutex<dyn Resident>>,
    post: super::host_edits::EditPost,
    work: MainWorkHandle,
) {
    queue_owed(
        work,
        post,
        Arc::new(move |main, owed| {
            let Some(mut instance) = inner.try_lock() else {
                return false;
            };
            tell_owed(main, &mut *instance, owed);
            true
        }),
    );
}

/// Tells the plugin what is owed it: the host's writes to its edit controller,
/// then the render mode and the automation mode (what the plugin does with the
/// automation mode is its own). Main thread, with the instance locked.
fn tell_owed(main: MainThreadMarker, instance: &mut dyn Resident, owed: &Owed) {
    if let Some(writes) = instance.writes() {
        for &(id, value) in &owed.writes {
            writes.inform_controller(main, id, value);
        }
    }
    if let Some(mode) = owed.render_mode {
        instance.tell_render_mode(main, mode);
    }
    if let Some(mode) = owed.automation
        && let Some(control) = instance.control()
    {
        control.set_automation_state(main, mode);
    }
}

/// Wants `level` told to the plugin on the main thread: at once when this is the
/// main thread and the instance is free (replacing a level of its kind still
/// waiting), else owed to the one job the main thread's next tick runs, the
/// first one included. Never waits.
pub(super) fn tell_level(
    inner: &Arc<Mutex<dyn Resident>>,
    post: &super::host_edits::EditPost,
    work: &MainWorkHandle,
    level: Level,
) {
    if let Some(main) = MainThreadMarker::new()
        && let Some(mut instance) = inner.try_lock()
    {
        post.supersede(level);
        tell_owed(main, &mut *instance, &Owed::from(level));
        return;
    }
    post.owe(level);
    if post.claim_job() {
        queue_tell(Arc::clone(inner), post.clone(), work.clone());
    }
}

/// One main-thread step of a job that owes more work: `requeue` says whether
/// another job may follow this one, and the answer is whether one is owed (the
/// step has claimed it).
type JobStep = Arc<dyn Fn(MainThreadMarker, bool) -> bool + Send + Sync>;

std::thread_local! {
    /// This thread is inside [`MainWorkHandle::defer`] of [`queue_job`].
    static DEFERRING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Queues `step` on the main thread, and again each time it answers that it is
/// owed. A collector that is gone runs the job inside `defer` at once and can
/// run no later one: that run is given `requeue == false`, so a step that stays
/// busy ends instead of recursing, and its debt waits for the next ask.
fn queue_job(work: MainWorkHandle, step: JobStep) {
    let again = work.clone();
    let owed = Arc::clone(&step);
    let was = DEFERRING.replace(true);
    work.defer(move |main| {
        let inline = DEFERRING.get();
        if step(main, !inline) {
            queue_job(again, owed);
        }
    });
    DEFERRING.set(was);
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

    pub(crate) fn load_state(
        &self,
        state: &[u8],
    ) -> Result<Answer<Result<(), StateError>>, StateError> {
        let state = state.to_vec();
        self.restoring(
            || StateError::PluginCrashed,
            move |main, writes| {
                writes
                    .load_state(main, &state, StateUse::Project)
                    .map_err(StateError::from)
            },
        )
    }

    pub(crate) fn load_preset(
        &self,
        id: &PresetId,
    ) -> Result<Answer<Result<(), PresetError>>, PresetError> {
        let id = id.clone();
        self.restoring(
            || PresetError::Lost,
            move |main, writes| writes.load_preset(main, &id),
        )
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

    /// Wants the plugin in `mode`: told live where its format takes it (VST2
    /// always does: the host answers `audioMasterGetCurrentProcessLevel`
    /// whenever the plugin asks), else reconfigured through the lifecycle so
    /// the next activation carries it (`Instance::tell_render_mode`).
    ///
    /// On the main thread the plugin is told at once; off it the mode is owed to
    /// the one job the main thread's next tick runs, which tells the newest mode
    /// asked (the first tick included: a call before any tick is queued for it).
    /// The answer is whether the ask was accepted: `false` for a lost plugin.
    /// A plugin that declines the mode raises
    /// [`PluginInvalidation::RenderModeNotApplied`](tutti_plugin_types::PluginInvalidation::RenderModeNotApplied).
    pub(crate) fn set_render_mode(&self, mode: RenderMode) -> bool {
        tell_level(
            &self.inner,
            &self.edits,
            &self.work,
            Level::RenderMode(mode),
        );
        !self.lost.is_lost()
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
    /// ([`Control::set_automation_state`]), owed to the one job the main
    /// thread's next tick runs from any other thread, which tells the newest
    /// mode asked. What the plugin does with it is its own.
    pub(crate) fn set_automation_mode(&self, mode: AutomationMode) {
        tell_level(
            &self.inner,
            &self.edits,
            &self.work,
            Level::Automation(mode),
        );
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

    pub(crate) fn off_context_calls(&self) -> tutti_units::Calls {
        self.with_control(|c| c.off_context_calls())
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
                    // What no job told the plugin of (writes made before the
                    // collector first ran), then the values the graph drove: the
                    // plugin's editor shows what it runs.
                    tell_owed(main, &mut *instance, &self.edits.take_owed());
                    if let Some(writes) = instance.writes() {
                        for (id, value) in self.edits.take_driven() {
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

    /// A fake whose controller is told through `queue_owed`, and the post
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
    ) -> Arc<dyn Fn(MainThreadMarker, &Owed) -> bool + Send + Sync> {
        let controller = Arc::clone(controller);
        Arc::new(move |main, told| {
            let Some(mut controller) = controller.try_lock() else {
                return false;
            };
            for &(id, value) in &told.writes {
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
        queue_owed(work.clone(), post.clone(), tell_of(&controller));
        assert!(
            informs(&fake).is_empty(),
            "nothing before the main thread runs"
        );
        collector.run(main_thread());
        assert_eq!(informs(&fake), [(one, 0.75), (two, 0.5)]);

        post.write(two, Normalized::of(0.125)).unwrap();
        assert!(post.claim_job());
        queue_owed(work, post, tell_of(&controller));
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
        queue_owed(work, post, tell_of(&controller));
        let held = controller.lock();
        collector.run(main_thread());
        assert!(informs(&fake).is_empty(), "busy: nothing told yet");
        drop(held);
        collector.run(main_thread());
        assert_eq!(informs(&fake), [(one, 0.25)]);
    }

    /// **The render mode and the automation mode are owed like a write: a
    /// burst is one job with the newest of each, a busy instance keeps them owed
    /// and the job queues itself again until it is told.**
    #[test]
    fn a_busy_tell_keeps_the_modes_owed_and_a_newer_ask_replaces_an_older() {
        use super::super::host_edits::{Level, host_edits};
        let (collector, work) = MainWork::new();
        let (post, _port) = host_edits([]);
        let told = Arc::new(Mutex::new(Vec::new()));
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let tell: Arc<dyn Fn(MainThreadMarker, &Owed) -> bool + Send + Sync> = {
            let (told, busy) = (Arc::clone(&told), Arc::clone(&busy));
            Arc::new(move |_, owed| {
                if busy.load(std::sync::atomic::Ordering::Relaxed) {
                    return false;
                }
                told.lock().push((owed.render_mode, owed.automation));
                true
            })
        };
        post.owe(Level::RenderMode(RenderMode::Offline));
        assert!(post.claim_job());
        post.owe(Level::RenderMode(RenderMode::Realtime));
        post.owe(Level::Automation(AutomationMode::Reading));
        assert!(!post.claim_job(), "a burst is one job");
        queue_owed(work, post, tell);
        assert_eq!(collector.run(main_thread()), 1);
        assert!(told.lock().is_empty(), "the instance was busy");
        busy.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            collector.run(main_thread()),
            1,
            "the busy job queued itself again"
        );
        assert_eq!(
            *told.lock(),
            [(Some(RenderMode::Realtime), Some(AutomationMode::Reading))],
            "the newest of each, told once"
        );
        assert_eq!(collector.run(main_thread()), 0, "nothing is owed after it");
    }

    /// **A told call that panics leaves the claim free**: the claim is released
    /// when the job takes what is owed, ahead of the call, so a later ask queues
    /// a job again.
    #[test]
    fn a_told_call_that_panics_leaves_the_claim_free() {
        use super::super::host_edits::{Level, host_edits};
        let (collector, work) = MainWork::new();
        let (post, _port) = host_edits([]);
        post.owe(Level::Automation(AutomationMode::Writing));
        assert!(post.claim_job());
        queue_owed(
            work,
            post.clone(),
            Arc::new(|_, _| panic!("the plugin panicked in the told call")),
        );
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            collector.run(main_thread())
        }));
        assert!(ran.is_err(), "the panic left the job");
        post.owe(Level::Automation(AutomationMode::Off));
        assert!(post.claim_job(), "the claim is free");
    }

    /// **A write made before the main thread has ever run is told to the
    /// controller by the first tick that runs after it**, not left until
    /// another write comes.
    #[test]
    fn a_write_made_before_the_first_pump_reaches_the_controller_at_the_next_tick() {
        let (collector, work) = MainWork::new();
        let (fake, backend) = backend_over_fake(work);
        let id = ParamId::new(1);
        let main = main_thread();
        backend
            .set_parameter_value(id, Normalized::of(0.25))
            .expect("declared");
        collector.run(main);
        assert!(informs(&fake).is_empty(), "no job was queued unpumped");
        backend.editor_idle(main);
        assert_eq!(informs(&fake), [(id, 0.25)]);
    }

    /// **A restore is sent (`Ok`) for a live plugin and is the call's own error
    /// (`Err`) for a lost one**, as the served hosting
    /// answers a plugin that is gone: nothing is queued, so nothing ends.
    #[test]
    fn a_restore_is_refused_at_the_call_only_for_a_lost_plugin() {
        use tutti_plugin_types::Request;
        let (collector, work) = MainWork::new();
        let (fake, backend) = backend_over_fake(work);
        let main = main_thread();
        let sent = backend.load_state(&[1]).expect("a live plugin is sent");
        collector.run(main);
        assert!(futures_lite::future::block_on(sent).is_some());
        fake.panic_in_latency(true);
        assert!(Request::LatencyChanged.raise(fake.request_flags()));
        backend.inner.lock().pump(main);
        assert!(backend.lost.is_lost());
        assert!(matches!(
            backend.load_state(&[1]),
            Err(StateError::PluginCrashed)
        ));
        assert!(matches!(
            backend.load_preset(&PresetId::Number(1)),
            Err(PresetError::Lost)
        ));
    }

    /// A backend over a fake plugin that declares parameter 1, and the fake.
    fn backend_over_fake(work: MainWorkHandle) -> (FakePlugin, ControlBackend) {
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
            transport_cells: None,
            inner,
            param_sink: ParameterChangeSink::new(),
            edits: post,
            reporting: Reporting {
                invalidate: crate::InvalidateSink::new(),
                transport: tutti_plugin_types::BellSlot::default(),
                settings_only: false,
            },
            class: descriptor.class,
            work,
        };
        (fake, backend)
    }
}

/// Tests of the handle that reach the node's internals: the host's edit port,
/// the node's MIDI translation and the instance lock.
#[cfg(test)]
mod handle_internals_tests {
    use tutti_fixtures::main_thread;
    use tutti_plugin_types::{MainWork, StateUse};
    use tutti_units::{Normalized, ParamId, SampleRate};
    use tutti_vst2_host::Vst2Loaded;

    /// The node of the probe, prepared and driven by hand.
    type Unit = tutti_node_contract::Direct<crate::PluginNode<Vst2Loaded>>;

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

        let mut waiting = handle.load_state(&bytes).expect("sent");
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

    /// **An app entry written to the node's translation moves its parameter at
    /// the next block**: a Control Change on any channel lands on parameter 1 by
    /// the word over the full 32-bit scale.
    #[test]
    fn an_app_midi_entry_written_to_the_translation_moves_its_parameter() {
        let (collector, work) = MainWork::new();
        let (client, handle) = crate::load_client::<Vst2Loaded, f32>(
            main_thread(),
            &work,
            &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
        let mut unit = Unit::new(client.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
        handle
            .send_parameter(ParamId::new(1), Normalized::of(0.75))
            .expect("a declared parameter");
        unit.block();
        let _pump = tutti_fixtures::pump(collector);
        let word = 0x4000_0000_u32;
        unit.node
            .client
            .midi_translation()
            .write_app(&[tutti_plugin_types::MidiAssignment {
                channel: None,
                source: tutti_plugin_types::MidiSource::ControlChange(tutti_ump::U7::of(1)),
                param: ParamId::new(1),
            }]);
        let port = tutti_graph_node::Node::shape(&*unit.node)
            .event_input(0)
            .expect("an event input");
        unit.events(
            port,
            &[tutti_graph_node::Event::midi(
                tutti_graph_node::Offset::of(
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
        let (client, handle) = crate::load_client::<Vst2Loaded, f32>(
            main_thread(),
            &work,
            &tutti_plugin_types::PluginRef::file(tutti_fixtures::vst2_probe()),
            SampleRate::SR_48K,
        )
        .unwrap_or_else(|e| panic!("in-process load of the probe: {e:?}"));
        let mut unit = Unit::new(client.bind(tutti_fixtures::tempo()), SampleRate::SR_48K, 64);
        handle
            .send_parameter(ParamId::new(1), Normalized::of(0.75))
            .expect("a declared parameter");
        unit.block();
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
}
