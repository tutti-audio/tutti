//! RT-safe audio bridge between the host audio thread and the
//! plugin-server subprocess.
//!
//! Composition:
//! - [`Channels`] — the lock-free queues (the audio lane's blocks, the control
//!   lane's requests, audio responses) plus the shared newest-sequence and
//!   sample-rate cells. Unsolicited events never cross threads: the control
//!   lane's thread buffers them itself.
//!   Payload recycling lives in [`PayloadPool`]; the batcher owns the block
//!   sequence.
//! - [`Lifecycle`] — running/crashed flags.
//!
//! The bulk audio transport (the slab) is not the bridge's: the batcher owns the
//! one it writes and reads, and the bridge only asks the server to open a new one
//! ([`AudioBridge::setup_shared_memory`]).
//!
//! The bridge's threads live in [`IpcThread`] (the audio lane's, which owns the
//! control lane's); its `Drop` shuts them down. **A block never waits behind a
//! control request**: each lane has its own thread, queue and wake-up.

mod ask;
mod channels;
mod dispatch;
mod lifecycle;
mod messages;
mod payload_pool;
mod thread;

use crate::ControlStream;
use crate::Refusals;
use crate::ServerWatch;
use crate::SlabHandle;
use crate::SlabLayout;
use crate::transport::control::{Announced, Announces, Detached};
use crate::{
    Alone, Answered, CloseEditor, CurrentPreset, GetCurrentPreset, GetParameter, GetParameterList,
    GetParameterNormalized, GetParameterPlain, GetParameterText, GetParameterValueFromText,
    HostEdit, LoadPreset, LoadState, OpenEditor, PresetLoaded, SaveState, SetAutomationState,
    SetEditorSize, SetSampleRate, SetTrackInfo, SetupSharedMemory, StateLoaded, StateReady,
    Unanswered,
};
use dpi::Size;
use tutti_platform::Executor;
use tutti_plugin_types::{Answer, ParamAskError};
use tutti_plugin_types::{
    BlockStatus, ContentScale, EditWriter, EditorError, IpcResult, ParamWriteError, PluginFailure,
    PresetError, StateError, StateUse, edit_slots,
};
use tutti_plugin_types::{
    Changes, ChordValue, MidiEventVec, NoteExpressionChanges, NoteExpressionIntValue,
    NoteExpressionTextValue, ParameterChanges, ParameterInfo, PresetId, ScaleValue,
    TransportChanges, TransportInfo,
};
use tutti_plugin_types::{RateRefusal, RateRefusalCause};
use tutti_units::Normalized;
use tutti_units::ParamId;
use tutti_units::SampleRate;

/// VST3 sequencer-context inputs for one process block, bundled to keep
/// `AudioBridge::submit`'s signature manageable. All default to empty.
#[derive(Debug, Default, Clone)]
pub(crate) struct HarmonyInputs {
    /// Chord changes in the block.
    pub chords: Changes<ChordValue>,
    /// Scale changes in the block.
    pub scales: Changes<ScaleValue>,
    /// Text note expressions in the block.
    pub expr_texts: Changes<NoteExpressionTextValue>,
    /// Integer note expressions in the block.
    pub expr_ints: Changes<NoteExpressionIntValue>,
}

/// What `AudioBridge::submit` did with a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submitted {
    /// Nothing went: the bridge is crashed or its queue is full, and the
    /// caller still holds its parameter changes.
    Refused,
    /// The bridge accepted the block (its output is collectable later), and
    /// the caller's parameter changes stayed with the caller: no free buffer
    /// to swap them into.
    Block,
    /// The bridge accepted the block, and it carries the caller's parameter
    /// changes (trivially, when there were none).
    BlockAndParams,
}

impl Submitted {
    /// Whether the bridge accepted the block, never that its output is ready.
    pub(crate) fn accepted(self) -> bool {
        !matches!(self, Self::Refused)
    }

    /// Whether the block carries the caller's parameter changes.
    pub(crate) fn took_params(self) -> bool {
        matches!(self, Self::BlockAndParams)
    }
}

use ask::Ask;
#[cfg(test)]
pub(crate) use channels::COMMAND_QUEUE_SIZE;
pub use channels::Replies;
pub(crate) use channels::response_ring;
pub(crate) use channels::{BATCH_OUTCOMES, BatchOutcome};
use channels::{CallHold, Channels};
use lifecycle::Lifecycle;
use messages::{
    Allowance, Asked, AudioCommand, AudioResponse, Call, ControlCommand, Lost, Outcome, Received,
    Setting,
};
pub use payload_pool::{PARAM_BUFFERS, PayloadPool};
use std::sync::Arc;
use std::time::Duration;
use tutti_plugin_ipc_ffi::Blob;
use tutti_plugin_types::Timeouts;
use tutti_rt::{Mutex, PushError};

pub use messages::IpcEvent;
pub use thread::IpcThread;

/// Waits up to `wait` for the bridge's answer to a query. The callers pass a
/// [`Timeouts`] wait (`param_wait`, `settle_wait`), which is the bridge's own
/// deadline and a margin: the bridge replies into its one-shot `Ask` at its
/// deadline, so a wait that ended there would give up as the answer arrived.
fn await_reply<T>(
    ask: ask::Ask<T>,
    wait: Duration,
) -> std::result::Result<T, std::sync::mpsc::RecvTimeoutError> {
    ask.recv_timeout(wait)
}

/// Listener for plugin-originated unsolicited events. Invoked on either lane's
/// thread (plain OS threads, so it can be called concurrently) — blocking is
/// OK, but prefer posting to a channel and returning promptly.
pub(crate) type IpcListener = Arc<dyn Fn(IpcEvent) + Send + Sync>;

pub(super) type ListenerSlot = Arc<Mutex<Option<IpcListener>>>;

/// The audio side of a served plugin: the realtime-safe command and response
/// bus to the server, and the control-thread queries answered over it. Clone
/// is cheap (Arc-based).
#[derive(Clone)]
pub struct AudioBridge {
    channels: Channels,
    payloads: PayloadPool,
    lifecycle: Lifecycle,
    /// The plugin's transport requests, in the order it made them: the server's
    /// news and the editor instance's own join here, and the app's facet takes
    /// them.
    transport: tutti_plugin_types::TransportCells,
    /// The bell of the taker of `transport`, rung when requests are queued.
    transport_bell: tutti_plugin_types::BellSlot,
    listener: ListenerSlot,
    /// The count of audio responses the response ring lost to being full.
    responses_lost: tutti_rt::Counter<u64>,
    /// The writer of the host's parameter slots, built from the plugin's
    /// declared parameters at the launch and again after each change of its
    /// list; its reader is the audio lane's
    /// ([`Channels::install_host_edits`]). Control side.
    host_edits: Arc<Mutex<Option<HostEdits>>>,
    /// Where the re-read of the parameter list stands after the plugin said it
    /// changed: at most one is asked at a time.
    refresh: Arc<Mutex<Refresh>>,
    /// The host's gesture steps toward the plugin, not yet on the control
    /// queue: an `End` is kept until the queue takes it, never dropped, and the
    /// order is the order posted.
    gesture_outbox: Arc<tutti_plugin_types::HostEdits>,
}

/// Where the re-read of the plugin's parameter list stands.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Refresh {
    /// None is asked.
    #[default]
    Idle,
    /// One is asked and not answered.
    Asked,
    /// One is asked, and the plugin said its list changed again since: the
    /// answer may be of the old list, so another is asked after it.
    Stale,
}

/// The host's parameter slots, as the control side writes them.
struct HostEdits {
    writer: EditWriter,
    /// A write was made since the last flush was asked for: a flush with none
    /// asks the audio lane for nothing.
    written: bool,
    /// The newest block sequence pushed when the latest write was made
    /// ([`Channels::pushed`]): a block pushed after it takes every write.
    written_after: u64,
}

impl std::fmt::Debug for AudioBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioBridge")
            .field("crashed", &self.is_crashed())
            .finish_non_exhaustive()
    }
}

impl Replies {
    /// Drain every reply the bridge has queued into `midi_out` (appended):
    /// block `seq`'s MIDI-out at its own frame offsets, and any earlier
    /// block's (a reply that missed its own collection) at offset 0, since it
    /// is already late. Returns whether `seq`'s reply (processed or failed)
    /// was among them.
    ///
    /// These carry only the plugin's MIDI-out: whether the *audio* is there
    /// is settled by the slab's sequence numbers, not by a reply arriving.
    /// Draining rather than taking one: a reply for an abandoned block can
    /// still be sitting here, and leaving it would put the queue one behind
    /// forever. Lock-free; `midi_out` is inline and capped (a full one drops
    /// the rest).
    ///
    /// The plugin's log lines of every drained reply are appended to `lines`,
    /// and those it has no room for are added to `lines_dropped`.
    ///
    /// `status` is set to what the plugin said of itself at the end of block
    /// `seq` when its reply was among them, and left as it was otherwise: an
    /// earlier block's status is about an earlier block, and is dropped.
    pub(crate) fn take(
        &mut self,
        seq: u64,
        midi_out: &mut MidiEventVec,
        status: &mut BlockStatus,
        refusals: &mut Option<Refusals>,
        lines: &mut tutti_plugin_types::LineVec,
        lines_dropped: &mut u64,
    ) -> bool {
        let mut answered = false;
        while let Some(resp) = self.pop() {
            match resp {
                AudioResponse::AudioProcessed {
                    seq: s,
                    midi_out: events,
                    status: said,
                    refusals: refused,
                    lines: said_lines,
                } => {
                    answered |= s == seq;
                    // Every drained reply's refusals happened, whichever
                    // chunk it answers.
                    refusals.get_or_insert_default().add(&refused);
                    // Every drained reply's lines happened too: the ones past
                    // the block's room are counted, not dropped quietly.
                    for line in said_lines {
                        if lines.try_push(line).is_err() {
                            *lines_dropped += 1;
                        }
                    }
                    if s == seq {
                        *status = said;
                    }
                    for mut e in events {
                        if s != seq {
                            e.offset = 0;
                        }
                        if midi_out.try_push(e).is_err() {
                            break;
                        }
                    }
                }
                AudioResponse::Error { seq: s } => answered |= s.is_none_or(|s| s == seq),
            }
        }
        answered
    }
}

impl AudioBridge {
    /// Starts the bridge's lanes on `executor`, which speak for the queues on the
    /// server's `audio` lane and its `control` connection; dropping the
    /// [`IpcThread`] stops them. The bridge keeps no handle to `executor`.
    ///
    /// # Errors
    ///
    /// The bridge thread cannot be spawned.
    pub(crate) fn new(
        executor: &Executor,
        audio: ControlStream,
        control: ControlStream,
        sample_rate: SampleRate,
        watch: Arc<ServerWatch>,
        timeouts: Timeouts,
    ) -> IpcResult<(Self, IpcThread, Replies)> {
        // The rate lives on `Channels`, not here: the bridge thread sizes its
        // own reply timeout from the same block period, and two copies of the
        // rate would let the two timeouts drift apart.
        let (channels, waits) = Channels::new(sample_rate, Arc::clone(watch.wake()))?;
        // An end of the server declared by anyone (the process guard, the host)
        // wakes both lanes' threads, which each wait on their own wake-up and not on the
        // watch's gate.
        watch.on_declared(channels.waker());
        let payloads = PayloadPool::new(
            sample_rate,
            channels.refusal_writer(),
            channels.leak_writer(),
        );
        let lifecycle = Lifecycle::new(watch, timeouts);
        let listener: ListenerSlot = Arc::new(Mutex::new(None));
        let transport = tutti_plugin_types::TransportCells::new();
        let (responses, replies, responses_lost) = response_ring();
        let thread = IpcThread::spawn(
            executor,
            channels.clone(),
            responses,
            waits,
            payloads.clone(),
            lifecycle.clone(),
            transport.clone(),
            Arc::clone(&listener),
            audio,
            control,
        )?;
        let bridge = Self {
            channels,
            payloads,
            lifecycle,
            transport,
            transport_bell: tutti_plugin_types::BellSlot::default(),
            listener,
            responses_lost,
            host_edits: Arc::default(),
            refresh: Arc::default(),
            gesture_outbox: std::sync::Arc::new(tutti_plugin_types::HostEdits::new()),
        };
        Ok((bridge, thread, replies))
    }

    /// Reserve the buffers a block's parameter changes travel in, each with
    /// room for `queues` parameter queues (the plugin's parameter count, and
    /// some) of `points` points each (the node's per-chunk budget). Control
    /// thread: allocates. See [`submit`](Self::submit) and
    /// `PayloadPool::reserve_params`.
    pub(crate) fn reserve_param_changes(&self, queues: usize, points: usize) {
        self.payloads.reserve_params(queues, points);
    }

    /// Install a listener for plugin-originated unsolicited events. Pass
    /// `None` to clear. The callback runs on a lane's thread after each
    /// dispatched command: the control lane's for the plugin's news, either's
    /// for a crash.
    pub fn set_listener(&self, listener: Option<IpcListener>) {
        *self.listener.lock() = listener;
    }

    /// Tells the listener of a parameter edit made in the editor instance the
    /// host holds (it is not the server's to report), on the calling thread.
    /// A listener must be cheap and never block, as for the bridge thread's.
    pub(super) fn report_edit(&self, edit: tutti_plugin_types::ParamEdit) {
        let listener = self.listener.lock().clone();
        if let Some(listener) = listener {
            listener(IpcEvent::ParameterChanged { edit });
        }
    }

    /// Makes `bell` the one a queued transport request rings, and returns the
    /// queue the requests wait in (the server's, as its news arrive, and the
    /// editor instance's the host holds, as
    /// [`report_transport`](Self::report_transport) pushes them) and the slot
    /// the bell is in.
    ///
    /// # Errors
    ///
    /// [`Attached`](tutti_plugin_types::Attached) when a bell is attached.
    pub(crate) fn attach_transport(
        &self,
        bell: tutti_rt::Bell,
    ) -> Result<
        (
            tutti_plugin_types::TransportCells,
            tutti_plugin_types::BellSlot,
        ),
        tutti_plugin_types::Attached,
    > {
        self.transport_bell.attach(bell)?;
        Ok((self.transport.clone(), self.transport_bell.clone()))
    }

    /// Rings the bell of the taker of the transport requests, if one is attached.
    pub(crate) fn ring_transport(&self) {
        self.transport_bell.ring();
    }

    /// Queues a transport request made in the editor instance the host holds
    /// (it is not the server's to report), after the server's own, and rings
    /// the taker's bell. A full queue refuses and counts the newest.
    pub(super) fn report_transport(&self, request: tutti_plugin_types::TransportRequest) {
        // A refusal is counted by the cells.
        let _ = self.transport.push(request);
        self.ring_transport();
    }

    /// Whether the server died or the bridge lost it. Latched.
    pub fn is_crashed(&self) -> bool {
        self.lifecycle.is_crashed()
    }

    /// The gate a thread waiting on this bridge sleeps on: it is notified when
    /// a response is queued, when the bridge thread has finished a turn, and
    /// when the server is declared gone.
    pub(crate) fn progress(&self) -> &Arc<crate::Wake> {
        self.channels.progress()
    }

    /// Why this bridge died, or `None` while it is alive.
    ///
    /// Latched at the detection site, so it answers for a crash that happened
    /// before any listener was installed — which the connect- and
    /// handshake-failure paths routinely do.
    pub(crate) fn crash_cause(&self) -> Option<PluginFailure> {
        self.lifecycle.crash_cause()
    }

    /// The server's watch: the latch the stream's end, the process's end and
    /// the host's verdict all set.
    pub(crate) fn watch(&self) -> &Arc<ServerWatch> {
        self.lifecycle.watch()
    }

    /// The sample rate (Hz) the plugin refused and its reason, while it is
    /// refused: it is loaded, renders silence, and is retried at the next
    /// rate change. `None` once it takes a rate.
    pub fn rate_refusal(&self) -> Option<RateRefusal> {
        self.lifecycle.rate_refusal()
    }

    /// Has the bridge thread offer each rate refusal to `wait`
    /// ([`OfflineWait::refusal`](crate::OfflineWait::refusal)), so the audio thread only latches a flag.
    pub(crate) fn offer_refusals_to(&self, wait: Arc<crate::OfflineWait>) {
        self.lifecycle.offer_refusals_to(wait);
    }

    /// Whether the plugin refuses its rate, as [`rate_refusal`](Self::rate_refusal)
    /// is `Some`, for the audio thread: wait-free, no lock and no allocation.
    pub(crate) fn rate_refused(&self) -> bool {
        self.lifecycle.is_rate_refused()
    }

    /// Blocks the bridge thread abandoned, owed replies it collected late,
    /// and replies it took (on time, or owed and taken back off the socket),
    /// ever. The bridge thread writes them and any thread reads them: relaxed
    /// atomics, no lock, no allocation.
    pub fn block_counts(&self) -> tutti_plugin_types::PipelineCounts {
        self.channels.block_counts()
    }

    /// Latches `cause` as the reason the bridge is dead (the first cause
    /// wins), so a host that ends the server itself reads the reason it
    /// gave.
    pub(crate) fn mark_crashed(&self, cause: PluginFailure) {
        self.lifecycle.mark_crashed(cause);
    }

    /// How many plugin-originated parameter-change events the bridge
    /// dropped, over its life, because more arrived during one command (a
    /// preset or state load) than it holds between two listener calls.
    ///
    /// Each drop also delivers a `Resync(ParamValues)`, so a listener that
    /// re-reads on it loses nothing; this says how often that happened.
    /// Latency, tail and resync events are never dropped.
    pub fn dropped_parameter_events(&self) -> u64 {
        self.channels.dropped_param_events()
    }

    /// The count of commands the audio side could not hand to the bridge
    /// thread (a full command queue, an empty payload pool, a parameter buffer
    /// with no room to return to), shared: the plugin node's controls read it.
    pub(crate) fn commands_refused_cell(&self) -> tutti_rt::Tally<u64> {
        self.channels.commands_refused_cell()
    }

    /// The host parameter writes the plugin did not get, ever: what a flush the
    /// server refused or had no Processor for left undelivered, counted when
    /// its answer comes, late or not. A flush never answered counts nothing: it
    /// may still land, and a flush in flight when the server is lost has no
    /// answer to say whether the plugin took it (the loss is the crash, which
    /// ends the plugin with everything it held). A write refused at the call is
    /// not here ([`ParamWriteError`]).
    pub(crate) fn unapplied_edits(&self) -> u64 {
        self.channels.unapplied_edits_cell().get()
    }

    /// The count of parameter buffers the audio thread leaked rather than
    /// free, shared. See `commands_refused_cell`.
    pub(crate) fn leaked_buffers_cell(&self) -> tutti_rt::Tally<u64> {
        self.channels.leaked_buffers_cell()
    }

    /// The count of audio responses the bridge thread could not queue for the
    /// audio thread, shared. See `commands_refused_cell`.
    pub(crate) fn responses_lost_cell(&self) -> tutti_rt::Counter<u64> {
        self.responses_lost.clone()
    }

    /// The count of MIDI events the bridge thread did not send (a block it
    /// skipped as stale, and the rest of every SysEx open in it), shared:
    /// the plugin node's controls read it beside the node's own.
    pub fn dropped_midi_cell(&self) -> tutti_rt::Tally<u64> {
        self.channels.dropped_midi_cell()
    }

    /// The count of chunks the bridge thread skipped as stale, shared: the
    /// pipeline's counters read it beside the batcher's own.
    pub(crate) fn skipped_cell(&self) -> tutti_rt::Tally<tutti_units::Chunks> {
        self.channels.skipped_cell()
    }

    /// What the bridge thread learned of chunk `seq`, among the last few.
    pub(crate) fn batch_outcome(&self, seq: u64) -> Option<BatchOutcome> {
        self.channels.fate(seq)
    }

    // --- The host's parameter writes ---

    /// Stores a parameter write for the plugin, to ride the next block the audio
    /// lane sends as a change on its first frame. Never dropped for lack of
    /// room: a write replaces the value of the same parameter no block has
    /// taken, so the latest wins. **A control-side call**: it takes a lock and
    /// asks the plugin for nothing.
    ///
    /// A crashed plugin stores nothing and is refused by name.
    ///
    /// # Errors
    ///
    /// [`ParamWriteError::Undeclared`] when the parameters the table holds do
    /// not include `id`. The table follows the plugin's own word that its list
    /// changed ([`refresh_host_edits`](Self::refresh_host_edits)), never a
    /// write. [`ParamWriteError::Lost`] for a crashed plugin and
    /// [`ParamWriteError::Unanswered`] while the table is being read again
    /// after such a change: the write is not made, and the caller sends it
    /// again.
    pub(crate) fn write_parameter(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Result<(), ParamWriteError> {
        if self.lifecycle.is_crashed() {
            return Err(ParamWriteError::Lost(id));
        }
        if let Some(table) = self.host_edits.lock().as_mut() {
            self.note_written(table);
            return Ok(table.writer.write(id, value)?);
        }
        // The gap: the list is being read again. A read that failed left no
        // table and nothing asked, so this write asks. The `host_edits` guard
        // above is gone by here: asking takes `refresh`, which is taken before
        // `host_edits` (`parameters_listed`), never after it.
        self.ask_parameter_list();
        Err(ParamWriteError::Unanswered(id))
    }

    /// A write is being made: a flush has something to send, and the block
    /// sequence it was made after is stamped.
    fn note_written(&self, table: &mut HostEdits) {
        table.written = true;
        table.written_after = self.channels.pushed();
    }

    /// Asks for one flush of the host's writes when no block will carry them:
    /// writes wait in the slots and no block has been pushed since the latest
    /// one. A block pushed after a write takes it, so while blocks run the
    /// writes keep riding them and nothing is asked. Coalesced: while a flush is
    /// queued, a further write rides it. **Main-thread tick** (the Control's
    /// `flush_edits`), so a write reaches the plugin and the server's
    /// controller with the device stopped, the node muted or the Processor
    /// recalled.
    ///
    /// The flush is `ApplyParameters` on the lane, serialized with `process` on
    /// the server's render thread; a CLAP plugin's `params.flush` is called only
    /// while it is not processing, which that serialization holds.
    pub(crate) fn flush_idle_writes(&self) {
        let idle =
            self.host_edits.lock().as_ref().is_some_and(|table| {
                table.written && table.written_after == self.channels.pushed()
            });
        if idle && self.channels.claim_idle_flush() && self.request_flush().is_none() {
            self.channels.release_idle_flush();
        }
    }

    /// Builds the table of the host's slots from the parameters the plugin
    /// declares (`ids`) when there is none. A table that stands is kept, with
    /// what its slots hold: it changes only when the plugin says its list did
    /// ([`refresh_host_edits`](Self::refresh_host_edits)).
    pub(crate) fn declare_host_edits(&self, ids: impl IntoIterator<Item = ParamId>) {
        let mut slot = self.host_edits.lock();
        if slot.is_none() {
            let (writer, reader) = edit_slots(ids);
            self.channels.install_host_edits(reader);
            *slot = Some(HostEdits {
                writer,
                written: false,
                written_after: 0,
            });
        }
    }

    /// The plugin is dead: it has no list, so the table goes and nothing asks
    /// for a new one. What the old slots held and no block took is dropped, and
    /// the host's mirror restores it.
    pub(crate) fn invalidate_host_edits(&self) {
        *self.host_edits.lock() = None;
    }

    /// The plugin said its parameter list changed: the table goes, writes are
    /// [`Unanswered`](ParamWriteError::Unanswered) until the list is read again,
    /// and one request for it is queued, which builds the table at its answer.
    /// What the old slots held and no block took is dropped, and the host's
    /// mirror restores it.
    ///
    /// One request is asked at a time: a change said while one is out makes it
    /// stale, and another follows its answer.
    pub(crate) fn refresh_host_edits(&self) {
        // Claimed before the table goes, so a write in between sees a refresh
        // out and asks for none.
        let claimed = self.claim_refresh(true);
        self.invalidate_host_edits();
        if claimed {
            self.send_parameter_list();
        }
    }

    /// Asks for the parameter list that builds the table, unless a request is
    /// out.
    fn ask_parameter_list(&self) {
        if self.claim_refresh(false) {
            self.send_parameter_list();
        }
    }

    /// Takes the right to ask for the list: `false` when a request is out.
    /// `changed` says the plugin's list changed since: a request out is then
    /// marked stale, since the table is not built from an answer older than the
    /// change.
    fn claim_refresh(&self, changed: bool) -> bool {
        let mut refresh = self.refresh.lock();
        match *refresh {
            Refresh::Idle => {
                *refresh = Refresh::Asked;
                true
            }
            Refresh::Asked | Refresh::Stale => {
                if changed {
                    *refresh = Refresh::Stale;
                }
                false
            }
        }
    }

    /// Queues the request [`claim_refresh`](Self::claim_refresh) gave the right
    /// to. The answer is not awaited: the lane's thread builds the table.
    fn send_parameter_list(&self) {
        let bridge = self.clone();
        drop(
            self.call_answer(GetParameterList, Allowance::Query, None, move |listed| {
                bridge.parameters_listed(listed.ok().map(|list| list.parameters));
                None::<()>
            }),
        );
    }

    /// The lane's thread has the answer to the request of
    /// [`send_parameter_list`](Self::send_parameter_list): `Some` builds the
    /// table, unless the list changed since it was asked, which asks again;
    /// `None` (no answer) leaves the writes unanswered until the next one asks.
    ///
    /// The refresh state is held from the decision to the install, so a change
    /// heard in between waits for the install and then drops the table and asks
    /// for the new list. **Lock order: `refresh`, then `host_edits`**; nothing
    /// takes them the other way round.
    fn parameters_listed(&self, listed: Option<Vec<ParameterInfo>>) {
        let mut refresh = self.refresh.lock();
        match listed {
            Some(_) if *refresh == Refresh::Stale => {
                *refresh = Refresh::Asked;
                drop(refresh);
                self.send_parameter_list();
            }
            Some(parameters) => {
                self.declare_host_edits(parameters.iter().map(ParameterInfo::id));
                *refresh = Refresh::Idle;
            }
            None => *refresh = Refresh::Idle,
        }
    }

    /// The host's writes the plugin has not applied, newest per parameter: from
    /// the writer's own record, so it never waits for the server
    /// ([`EditWriter::pending`]). Empty before the first write.
    pub fn pending_edits(&self) -> Vec<(ParamId, Normalized)> {
        self.host_edits
            .lock()
            .as_ref()
            .map(|table| table.writer.pending())
            .unwrap_or_default()
    }

    /// Asks the audio lane to send the writes no block has carried yet, in order
    /// with the blocks: the command carries none, and the lane takes them from the
    /// slots when it reaches it. `None` when the queue is full (the writes stay
    /// in their slots for the next block) or the plugin is dead.
    fn request_flush(&self) -> Option<ask::Ask<bool>> {
        if self.lifecycle.is_crashed() {
            return None;
        }
        // Nothing written since the last flush: nothing for the lane to send.
        if !self
            .host_edits
            .lock()
            .as_mut()
            .is_some_and(|table| std::mem::take(&mut table.written))
        {
            return None;
        }
        let (done_ask, done) = ask::ask::<bool>();
        if self.channels.push_block(AudioCommand::Params { done }) {
            Some(done_ask)
        } else {
            // The flush never queued: the writes are still unsent, so the next
            // request asks again.
            if let Some(table) = self.host_edits.lock().as_mut() {
                table.written = true;
            }
            None
        }
    }

    /// Queue an automation-state push, saying **why** if it did not go.
    ///
    /// The one member of this family whose answer a caller reads and turns into
    /// a user-visible message (`IpcController::set_automation_mode`). The two causes
    /// want opposite responses: a gone plugin will answer the same forever, a
    /// full queue may take the very next call.
    pub(crate) fn set_automation_state_rt(
        &self,
        mode: tutti_plugin_types::AutomationMode,
    ) -> Result<(), PushError> {
        self.tell(SetAutomationState { mode })
    }

    /// Posts one step of a host gesture and sends what the control queue takes.
    /// A step the full queue refuses stays queued in order, for
    /// [`flush_host_edits`](Self::flush_host_edits): a begin and an end are
    /// never dropped.
    pub(crate) fn host_edit(&self, edit: tutti_plugin_types::ParamEdit) {
        self.gesture_outbox.post(edit);
        self.flush_host_edits();
    }

    /// Sends the gesture steps the control queue refused before.
    pub(crate) fn flush_host_edits(&self) {
        self.gesture_outbox.drain_while(|edit| {
            self.channels
                .push_control_back(ControlCommand::tell(HostEdit { edit }))
                .is_ok()
        });
    }

    /// Queues what the host says of the plugin's track, saying **why** if it
    /// did not go. Main thread: the value is cloned here, off the audio thread.
    pub(crate) fn set_track_info(
        &self,
        info: &tutti_plugin_types::TrackInfo,
    ) -> Result<(), PushError> {
        self.tell(SetTrackInfo { info: info.clone() })
    }

    /// Asks for a rate change, ordered against the blocks. `false` only when the
    /// bridge is crashed: the request goes into a slot (the latest value), never
    /// a queue that can be full. Not for the audio thread (a lock).
    ///
    /// `true` means it is requested, not that the plugin has taken it: the audio
    /// lane holds the blocks submitted after it until the plugin has answered or
    /// its deadline passes. A change the bridge then gave up on is counted
    /// ([`BridgeLosses::unapplied_settings`](tutti_plugin_types::BridgeLosses::unapplied_settings)) and logged.
    pub(crate) fn set_sample_rate(&self, rate: SampleRate) -> bool {
        // Publish before requesting, so both the staleness bound and
        // the bridge thread's reply timeout track the new period from here on.
        self.channels.set_sample_rate(rate);
        if self.lifecycle.is_crashed() {
            return false;
        }
        self.channels.request_setting(Setting::SampleRate(rate));
        true
    }

    /// Tells the plugin `rate` and waits for its answer, which is the caller's
    /// alone: it is not filed as a [`Told`](tutti_plugin_types::Told), so the
    /// lifecycle and the listener never hear it (a restart's own rate is
    /// answered by its activation). The standing refusal is recorded as a
    /// rate change records it. Main thread; not for a block.
    ///
    /// # Errors
    ///
    /// Why the plugin does not run at `rate`.
    pub(crate) fn set_sample_rate_now(
        &self,
        rate: SampleRate,
    ) -> std::result::Result<(), tutti_plugin_types::RateRefusal> {
        self.channels.set_sample_rate(rate);
        let cause = match self.call(SetSampleRate { rate }, Allowance::Rate) {
            Ok(set) => set.refusal,
            Err(Lost::NoAnswer { after }) => Some(RateRefusalCause::NoAnswer { after }),
            Err(lost) => Some(RateRefusalCause::Deactivated {
                reason: format!("the rate was not delivered: {lost:?}"),
            }),
        };
        let refusal = cause.map(|cause| tutti_plugin_types::RateRefusal::new(rate, cause));
        self.lifecycle.set_rate_refusal(refusal.clone());
        refusal.map_or(Ok(()), Err)
    }

    /// Asks for a render-mode change, ordered against the blocks. `false` only
    /// when the bridge is crashed; the request goes into a slot, never a queue
    /// that can be full.
    ///
    /// `true` means it is requested, not that the plugin has applied it: the
    /// audio lane holds the blocks submitted after it until the server has
    /// answered a request sent after it, or its deadline passes. A change the
    /// bridge then gave up on is counted
    /// ([`BridgeLosses::unapplied_settings`](tutti_plugin_types::BridgeLosses::unapplied_settings)) and logged.
    ///
    /// Not for the audio thread (a lock): a bounce sets this once from the
    /// control thread before it starts pulling. The blocks submitted before it
    /// are sent first; a mode that overtook an in-flight block would apply to
    /// audio the caller thought was already rendered.
    pub fn set_render_mode(&self, mode: tutti_plugin_types::RenderMode) -> bool {
        if self.lifecycle.is_crashed() {
            return false;
        }
        self.channels.request_setting(Setting::RenderMode(mode));
        true
    }

    /// The cell counting the render-mode and rate changes the bridge gave up
    /// on: the plugin did not apply the change within the fence deadline. The
    /// change may still land; the blocks after it were not held for it.
    pub(crate) fn unapplied_settings_cell(&self) -> tutti_rt::Tally<u64> {
        self.channels.unapplied_cell()
    }

    /// Makes the bridge thread wait `wait` for each block's reply, in place of
    /// the few block periods a device's block is given, or the live bound again
    /// with `None`. An offline render has no deadline: a reply that comes after
    /// the live bound carries the block's MIDI-out all the same.
    pub(crate) fn set_reply_wait(&self, wait: Option<Duration>) {
        self.channels.set_reply_wait(wait);
    }

    /// Queues a reset of the plugin's processing state. Realtime-safe; `false`
    /// when it was not queued.
    pub(crate) fn reset_rt(&self) -> bool {
        !self.lifecycle.is_crashed() && self.channels.push_block(AudioCommand::Reset)
    }

    /// Queues the end of the plugin's processing, in order with the blocks.
    /// Realtime-safe; `false` when it was not queued (a refusal is counted).
    pub(crate) fn stop_rt(&self) -> bool {
        !self.lifecycle.is_crashed() && self.channels.push_block(AudioCommand::Stop)
    }

    // --- RT submit (fire-and-forget) ---

    /// Hand block `seq` to the bridge thread and return **immediately**.
    ///
    /// Lock-free, allocation-free, and it never waits — see the module doc on
    /// `Batcher` for why waiting here would overrun the audio callback.
    ///
    /// The caller collects block `seq`'s *output* on a later call, gated on the
    /// slab's sequence number rather than on a reply (see `Batcher::collectable`).
    /// [`Submitted::accepted`] means only "the bridge accepted this block", never
    /// "the output is ready".
    ///
    /// **`param_changes` is swapped, not moved.** When it holds a queue, it
    /// goes into the block and the caller's buffer is replaced with a free
    /// one of the same reserved capacity (`PayloadPool::reserve_params`), so
    /// neither side allocates. With no free buffer (every one in flight), or
    /// when the block is refused, the changes stay where they were and
    /// the result is [`Submitted::Block`]: the caller still holds them and
    /// decides what to do (the plugin node sends each parameter's latest
    /// value on its next chunk). An empty one is never swapped.
    ///
    /// What comes back through the queue, the plugin's MIDI-out, is taken
    /// with the block's audio: [`Replies::take`].
    pub(crate) fn submit(
        &self,
        seq: u64,
        num_samples: usize,
        midi_events: MidiEventVec,
        param_changes: &mut ParameterChanges,
        note_expression: NoteExpressionChanges,
        harmony: HarmonyInputs,
        transport: TransportInfo,
        transport_changes: TransportChanges,
    ) -> Submitted {
        if self.lifecycle.is_crashed() {
            return Submitted::Refused;
        }

        // An empty pool refuses the block (counted by the pool): nothing has
        // moved out of the caller's hands.
        let Some(mut payload) = self.payloads.acquire() else {
            return Submitted::Refused;
        };
        payload.seq = seq;
        payload.num_samples = num_samples;
        payload.midi_events = midi_events;
        // A pooled payload's changes are always the empty placeholder (the
        // bridge thread takes the buffer out before recycling), so the
        // assignments below drop nothing that holds memory.
        let mut params = param_changes.queues.is_empty();
        if !params && let Some(mut fresh) = self.payloads.take_params() {
            std::mem::swap(param_changes, &mut fresh);
            payload.param_changes = fresh;
            params = true;
        }
        payload.note_expression = note_expression;
        payload.chords = harmony.chords;
        payload.scales = harmony.scales;
        payload.expr_texts = harmony.expr_texts;
        payload.expr_ints = harmony.expr_ints;
        payload.transport = transport;
        payload.transport_changes = transport_changes;

        // Publish the block number *before* queueing it, so the bridge thread
        // can never dequeue a command that looks newer than what the host admits
        // to having submitted. The reverse order would leave a window where a
        // block is judged against a stale `newest` and dropped as if it were two
        // blocks old.
        self.channels.note_submitted(seq);
        let pushed = self.channels.try_push_block(AudioCommand::Process(payload));
        if pushed.is_ok() {
            self.channels.note_pushed(seq);
        }
        match pushed {
            Ok(()) if params => Submitted::BlockAndParams,
            Ok(()) => Submitted::Block,
            Err(cmd) => {
                // Refused (the queue is full): hand the changes back to the
                // caller and the buffers back to their pools, rather than
                // dropping (freeing) them on this thread.
                if let AudioCommand::Process(mut payload) = cmd {
                    if !payload.param_changes.queues.is_empty() {
                        std::mem::swap(param_changes, &mut payload.param_changes);
                    }
                    self.payloads
                        .return_params_rt(std::mem::take(&mut payload.param_changes));
                    self.payloads.recycle(payload);
                }
                Submitted::Refused
            }
        }
    }

    // --- Main-thread sync request+response ---

    /// The object a state travels as: the one copy of it the host makes, on the
    /// calling thread, which the bridge sends as it is.
    ///
    /// # Errors
    ///
    /// The plugin is dead, or the state is over [`MAX_STATE_BYTES`]
    /// (refused here, before an object is made of it), or the object could not
    /// be made.
    ///
    /// [`MAX_STATE_BYTES`]: tutti_plugin_types::MAX_STATE_BYTES
    fn state_message(
        &self,
        data: &[u8],
        state_use: StateUse,
    ) -> std::result::Result<Announced<LoadState>, StateError> {
        if self.lifecycle.is_crashed() {
            return Err(StateError::PluginCrashed);
        }
        tutti_plugin_types::check_state_len(data.len()).map_err(StateError::too_large)?;
        let blob = Blob::create(data).map_err(|e| {
            StateError::Rejected(format!("the state could not be made into an object: {e}"))
        })?;
        Ok(Announced::<LoadState>::new(blob, state_use))
    }

    /// Asks the server `msg` and waits for what `finish` makes of the lane's
    /// outcome, on the lane's thread. A request made while another owes a reply
    /// **waits for it** up to `allowance`'s wait (the caller's own timeout), in
    /// place of queueing a second request behind it on the lane or failing at
    /// once: [`Lost::Busy`] (counted) when the slot is still held then, or the
    /// queue is full. The slot is the request's until the lane's thread answers
    /// it or drops it.
    fn call_with<R: Send + 'static>(
        &self,
        command: impl FnOnce(Call) -> ControlCommand,
        allowance: Allowance,
        finish: impl FnOnce(Outcome) -> std::result::Result<R, Lost> + Send + 'static,
    ) -> std::result::Result<R, Lost> {
        if self.lifecycle.is_crashed() {
            return Err(Lost::Crashed);
        }
        let timeouts = self.lifecycle.timeouts();
        let wait = allowance.wait(timeouts);
        let Some((waiting, reply)) = self.channels.owing().ask(wait) else {
            self.channels.note_command_refused();
            return Err(Lost::Busy);
        };
        let call = Call {
            flush: None,
            allowance,
            done: Box::new(move |outcome| reply.send(finish(outcome))),
        };
        // A refused push drops the command and its reply with it: the slot is free.
        if self.channels.push_control(command(call)).is_err() {
            return Err(Lost::Busy);
        }
        // The lane answers at the request's own deadline, so this outlasts it by
        // a margin and only ends sooner if the lane is gone.
        match waiting.recv_timeout(wait) {
            Ok(answer) => answer,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(Lost::Crashed),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(Lost::NoAnswer {
                after: allowance.window(timeouts).0,
            }),
        }
    }

    /// Asks the server the answered request `M`: its reply, or why there is none.
    /// As [`call_with`](Self::call_with), with the reply read as `M::Reply` and
    /// no other kind.
    fn call<M: Alone + 'static>(
        &self,
        msg: M,
        allowance: Allowance,
    ) -> std::result::Result<M::Reply, Lost>
    where
        M::Reply: Send + 'static,
    {
        self.call_with(|call| ControlCommand::ask(msg, call), allowance, typed::<M>)
    }

    /// [`call`](Self::call) for a request that announces an object, sent with it.
    fn call_announcing<M: Announces + Answered + 'static>(
        &self,
        announced: Announced<M>,
        allowance: Allowance,
    ) -> std::result::Result<M::Reply, Lost>
    where
        M::Object: Into<Detached>,
        M::Reply: Send + 'static,
    {
        self.call_with(
            |call| ControlCommand::ask_announcing(announced, call),
            allowance,
            typed::<M>,
        )
    }

    /// Queues `msg` and returns the [`Answer`] **the control lane's thread
    /// fills** with what `finish` makes of the lane's outcome, at the server's
    /// reply or at the request's deadline. A lane that ends drops the request
    /// unanswered, which cancels the answer, as does `finish` returning `None`
    /// (a query refused by a full queue: not an answer it can give). The request
    /// takes no slot and queues behind one in flight, and the lane waits for
    /// `flush` (the audio lane's answer to the host's writes) before it sends.
    fn answer_with<T: Send + 'static>(
        &self,
        command: impl FnOnce(Call) -> ControlCommand,
        allowance: Allowance,
        flush: Option<Ask<bool>>,
        finish: impl FnOnce(Outcome) -> Option<T> + Send + 'static,
    ) -> Answer<T> {
        self.answer_sent(command, allowance, flush, finish).0
    }

    /// [`answer_with`](Self::answer_with), and whether the control queue took
    /// the request (`false`: the plugin is gone or the queue refused it, and the
    /// answer is already filled).
    fn answer_sent<T: Send + 'static>(
        &self,
        command: impl FnOnce(Call) -> ControlCommand,
        allowance: Allowance,
        flush: Option<Ask<bool>>,
        finish: impl FnOnce(Outcome) -> Option<T> + Send + 'static,
    ) -> (Answer<T>, bool) {
        if self.lifecycle.is_crashed() {
            let (answer, reply) = ask::awaited();
            if let Some(value) = finish(Err(Lost::Crashed)) {
                reply.send(value);
            }
            return (answer, false);
        }
        let (call, answer) = Self::answered_call(allowance, flush, finish);
        let sent = self.queue(command(call));
        (answer, sent)
    }

    /// The [`Call`] whose `finish` fills the [`Answer`] returned beside it.
    fn answered_call<T: Send + 'static>(
        allowance: Allowance,
        flush: Option<Ask<bool>>,
        finish: impl FnOnce(Outcome) -> Option<T> + Send + 'static,
    ) -> (Call, Answer<T>) {
        let (answer, reply) = ask::awaited();
        let call = Call {
            flush,
            allowance,
            // `None` drops the reply unanswered, which cancels the answer.
            done: Box::new(move |outcome| {
                if let Some(value) = finish(outcome) {
                    reply.send(value);
                }
            }),
        };
        (call, answer)
    }

    /// [`answer_with`](Self::answer_with) for a reply read as `M::Reply`.
    fn call_answer<M: Alone + 'static, T: Send + 'static>(
        &self,
        msg: M,
        allowance: Allowance,
        flush: Option<Ask<bool>>,
        finish: impl FnOnce(std::result::Result<M::Reply, Lost>) -> Option<T> + Send + 'static,
    ) -> Answer<T> {
        self.answer_with(
            |call| ControlCommand::ask(msg, call),
            allowance,
            flush,
            move |outcome| finish(typed::<M>(outcome)),
        )
    }

    /// Queues a request nothing answers, saying **why** if it did not go.
    fn tell(&self, msg: impl Unanswered) -> Result<(), PushError> {
        delivery(self.lifecycle.is_crashed(), || {
            self.channels.push_control(ControlCommand::tell(msg))
        })
    }

    // --- The editor in the server ---

    /// Opens the editor in the server: embedded in `parent` (the platform
    /// number of the host's window), or the plugin's own floating window for
    /// `None`. The size when it embedded, `None` for a floating one.
    ///
    /// # Errors
    ///
    /// The plugin is dead, the queue is full, the server did not answer, or the
    /// server (the plugin) refused.
    pub(crate) fn open_editor_in_server(
        &self,
        parent: Option<u64>,
        scale: ContentScale,
    ) -> std::result::Result<Option<Size>, EditorError> {
        // The server may take as long as a plugin takes to build its window; the
        // lane answers with its own refusal at `Timeouts::editor`.
        self.call(OpenEditor { parent, scale }, Allowance::Editor)
            .map_err(|lost| editor_lost(lost, self.lifecycle.is_crashed()))?
            .result
    }

    /// Closes the server's editor. No answer: an error when the command could
    /// not be queued.
    pub(crate) fn close_editor_in_server(&self) -> Result<(), PushError> {
        self.tell(CloseEditor)
    }

    /// Asks the server's editor to take `size`, and answers with the size it
    /// took.
    ///
    /// # Errors
    ///
    /// As [`open_editor_in_server`](Self::open_editor_in_server).
    pub(crate) fn set_editor_size_in_server(
        &self,
        size: Size,
    ) -> std::result::Result<Size, EditorError> {
        self.call(SetEditorSize { size }, Allowance::Editor)
            .map_err(|lost| editor_lost(lost, self.lifecycle.is_crashed()))?
            .result
    }

    /// The size the server's editor asked its window to take since the last
    /// call.
    pub(crate) fn take_editor_wants_size(&self) -> Option<Size> {
        self.lifecycle.take_editor_wants()
    }

    /// Whether the server closed its editor on its own account since the last
    /// call.
    pub(crate) fn take_editor_closed(&self) -> bool {
        self.lifecycle.take_editor_closed()
    }

    // --- Requests answered into a future ---

    /// The plugin's state for `state_use`, read through the server, with the
    /// writes stated beside it. Queues the request and returns, and **the
    /// control lane's thread fills the answer** when the server's reply lands.
    /// That lane owns the deadline: with no reply within [`Timeouts::state`]
    /// (renewed by the server's `Working`, up to the ceiling) it sends
    /// [`StateError::Stalled`] into the answer, so no caller waits and none
    /// polls. A lane that ends drops the request unanswered, which cancels the
    /// answer. The request takes no slot (`ControlSlot`) and queues behind one
    /// in flight; a save is preceded by a flush of the writes no block has
    /// carried. A fork's flush begins after its hold, so the hold keeps later
    /// writes back.
    ///
    /// The writes no block has applied are not in the bytes: they are stated
    /// beside them, read before the request. A refusal to answer is not an
    /// empty state.
    ///
    /// **A [`StateUse::Duplicate`] save (a fork's) holds the host's writes**:
    /// the control lane and the audio lane are not ordered, so a write made after
    /// this call could reach the plugin before the server saves. From this call
    /// until the answer arrives or the request is lost, the audio lane sends no
    /// write of the host's: they stay in their slots and owed, nothing waits and
    /// none is dropped, and the first block or flush after the hold ends sends them.
    /// Writes made before the call are stated pending beside the state, and are
    /// held with the rest. Nothing is marked applied for a held write. Several
    /// forks' saves overlapping hold until the last of them ends.
    pub fn save_state(
        &self,
        state_use: StateUse,
    ) -> Answer<std::result::Result<tutti_plugin_types::PluginState, StateError>> {
        let (pending, hold, flush) = self.save_settled(state_use);
        self.answer_with(
            |call| ControlCommand::ask_state(SaveState { state_use }, call),
            Allowance::State,
            flush,
            state_read(pending, hold),
        )
    }

    /// A fork's two asks of the live plugin as one command on the control lane:
    /// its current preset (when `preset`) and its saved state
    /// ([`save_state`](Self::save_state) as a [`StateUse::Duplicate`], holding
    /// the host's writes), in this order. The lane runs them in a row, so nothing
    /// another thread queued (a preset or state load, a gesture) is handled
    /// between them: the preset is the one the state belongs to. Never waits.
    pub fn duplicate_asks(&self, preset: bool) -> DuplicateAsks {
        if !preset || self.lifecycle.is_crashed() {
            return DuplicateAsks {
                preset: preset.then(|| self.current_preset()),
                state: self.save_state(StateUse::Duplicate),
            };
        }
        let (pending, hold, flush) = self.save_settled(StateUse::Duplicate);
        let (preset_call, preset) = Self::answered_call(Allowance::Query, None, |outcome| {
            current_preset_read(typed::<GetCurrentPreset>(outcome))
        });
        let (state_call, state) =
            Self::answered_call(Allowance::State, flush, state_read(pending, hold));
        let asked = Asked::alone(GetCurrentPreset, preset_call).then(Asked::returning_state(
            SaveState {
                state_use: StateUse::Duplicate,
            },
            state_call,
        ));
        self.queue(ControlCommand::Ask(Box::new(asked)));
        DuplicateAsks {
            preset: Some(preset),
            state,
        }
    }

    /// What a state save reads before it is queued: the writes no block has
    /// applied, the hold on later ones (a [`StateUse::Duplicate`] save's), and
    /// the flush the lane sends ahead of it.
    fn save_settled(
        &self,
        state_use: StateUse,
    ) -> (
        Vec<(ParamId, Normalized)>,
        Option<CallHold>,
        Option<Ask<bool>>,
    ) {
        match state_use {
            StateUse::Duplicate => {
                let (pending, hold) = self.pending_and_hold();
                (pending, Some(hold), self.request_flush())
            }
            StateUse::Project => {
                let (pending, flush) = self.settled();
                (pending, None, flush)
            }
        }
    }

    /// Restores a state saved for `state_use` in the plugin, filled and bounded
    /// as [`save_state`](Self::save_state) is: [`StateError::Stalled`] at
    /// [`Timeouts::state`]. The server may apply a state whose answer is no
    /// longer awaited. A refusal to answer is not an acceptance.
    ///
    /// **A request that is sent voids the writes made before it and holds the
    /// host's later writes until its outcome** (an answer, the plugin's refusal,
    /// a lost reply, the queue's refusal or the lane's end): the lanes are not
    /// ordered, so a write made after this call is sent after the load, by the
    /// first block or flush after the hold ends. A write the audio lane already
    /// took into a request sent before the load reaches the server first and the
    /// load replaces it. A call that never leaves (a crashed plugin, a queue that
    /// refuses it, a state over
    /// [`MAX_STATE_BYTES`], an object that could not be made) voids and holds
    /// nothing.
    ///
    /// [`MAX_STATE_BYTES`]: tutti_plugin_types::MAX_STATE_BYTES
    pub fn load_state(
        &self,
        data: &[u8],
        state_use: StateUse,
    ) -> Answer<std::result::Result<(), StateError>> {
        match self.state_message(data, state_use) {
            Ok(announced) => {
                let hold = self.begin_hold(|_| ()).1;
                let (answer, sent) = self.answer_sent(
                    |call| ControlCommand::ask_announcing(announced, call),
                    Allowance::State,
                    None,
                    move |outcome| {
                        drop(hold);
                        Some(state_loaded(typed::<LoadState>(outcome)))
                    },
                );
                if sent {
                    self.void_writes();
                }
                answer
            }
            Err(error) => Answer::ready(Err(error)),
        }
    }

    /// Asks the plugin to load a preset: what its control answered, or why the
    /// bridge has no answer ([`PresetError::Lost`], `Busy`, `Stalled`), filled
    /// and bounded as [`save_state`](Self::save_state) is:
    /// [`PresetError::Stalled`] at [`Timeouts::param`]. On an error a caller
    /// must leave its selection where it was. Voids and holds the host's writes
    /// as [`load_state`](Self::load_state) does.
    pub fn load_preset(&self, id: PresetId) -> Answer<std::result::Result<(), PresetError>> {
        let hold = self.begin_hold(|_| ()).1;
        let (answer, sent) = self.answer_sent(
            |call| ControlCommand::ask(LoadPreset { id }, call),
            Allowance::Query,
            None,
            move |outcome| {
                drop(hold);
                Some(preset_loaded(typed::<LoadPreset>(outcome)))
            },
        );
        if sent {
            self.void_writes();
        }
        answer
    }

    /// The plugin's parameter list: queued, and **the control lane's thread
    /// fills the answer** with the server's reply, or with the
    /// [`ParamAskError`] that says why there is none, at the query deadline
    /// ([`Timeouts::param`]). A lane that ends drops the request unanswered,
    /// which cancels the answer. The request takes no slot and queues behind
    /// one in flight.
    pub fn parameters_answer(
        &self,
    ) -> Answer<std::result::Result<Vec<ParameterInfo>, ParamAskError>> {
        self.ask_parameter(GetParameterList, None, |list| Some(list.parameters))
    }

    /// One parameter's value with the host's newest write the server has not
    /// answered for beside it, filled and bounded as
    /// [`parameters_answer`](Self::parameters_answer) is. The lane applies the
    /// host's writes no block has carried before it asks.
    pub fn parameter_answer(
        &self,
        param_id: ParamId,
    ) -> Answer<std::result::Result<tutti_plugin_types::PluginValue, ParamAskError>> {
        let (pending, flush) = self.settled();
        let pending = pending
            .into_iter()
            .find_map(|(id, value)| (id == param_id).then_some(value));
        self.ask_parameter(GetParameter { param_id }, flush, move |read| {
            read.value
                .map(|plugin| tutti_plugin_types::PluginValue { plugin, pending })
        })
    }

    /// The writes no block has applied, stated beside an answer, and the flush
    /// the lane sends ahead of the request: **a read or a save made after a write
    /// sees it**. The lane does not wait for the writes to apply; what is
    /// pending is read before the request, so a write applied between the two is
    /// in both rather than in neither.
    fn settled(&self) -> (Vec<(ParamId, Normalized)>, Option<Ask<bool>>) {
        (self.pending_edits(), self.request_flush())
    }

    /// The writes no block has applied, read and the hold on later ones begun at
    /// one moment, under the lock every write is made under: a write is either in
    /// the pending list or made after the hold began.
    fn pending_and_hold(&self) -> (Vec<(ParamId, Normalized)>, CallHold) {
        self.begin_hold(|table| {
            table
                .as_ref()
                .map(|table| table.writer.pending())
                .unwrap_or_default()
        })
    }

    /// Voids the writes made before a state or preset load the queue took (they
    /// were made against the values the load replaces). A refused request voids
    /// nothing.
    fn void_writes(&self) {
        if let Some(table) = self.host_edits.lock().as_mut() {
            table.writer.reset();
        }
    }

    /// Runs `under_lock` over the host's edits and begins the hold on later
    /// writes in the same critical section, the one place a hold begins. The
    /// hold's release owes the writes it kept a flush when no block follows: the
    /// idle tick asks one.
    fn begin_hold<R>(&self, under_lock: impl FnOnce(&mut Option<HostEdits>) -> R) -> (R, CallHold) {
        let mut table = self.host_edits.lock();
        let read = under_lock(&mut table);
        let (edits, channels) = (Arc::clone(&self.host_edits), self.channels.clone());
        let hold = self.channels.hold_writes(move || {
            if let Some(table) = edits.lock().as_mut() {
                table.written = true;
                table.written_after = channels.pushed();
            }
        });
        drop(table);
        (read, hold)
    }

    /// One question about a parameter, answered at the server's reply or at the
    /// query deadline ([`Timeouts::param`](tutti_plugin_types::Timeouts::param)):
    /// the lane's thread fills the answer, `read` takes the figure out of the
    /// reply (`None`: the plugin has none), and a request that got no reply is
    /// the [`ParamAskError`] that says why: [`ParamAskError::Busy`] when the
    /// control queue refused it, [`ParamAskError::Stalled`] when it was asked and
    /// not answered in time.
    fn ask_parameter<M: Alone + 'static, T: Send + 'static>(
        &self,
        msg: M,
        flush: Option<Ask<bool>>,
        read: impl FnOnce(M::Reply) -> Option<T> + Send + 'static,
    ) -> Answer<std::result::Result<T, ParamAskError>>
    where
        M::Reply: Send + 'static,
    {
        self.call_answer(msg, Allowance::Query, flush, move |reply| {
            Some(match reply {
                Ok(reply) => read(reply).ok_or(ParamAskError::Unsupported),
                Err(Lost::Crashed | Lost::Wrong) => Err(ParamAskError::Lost),
                Err(Lost::Busy) => Err(ParamAskError::Busy),
                Err(Lost::NoAnswer { .. }) => Err(ParamAskError::Stalled),
                Err(Lost::Server(_) | Lost::Object(_)) => Err(ParamAskError::Unsupported),
            })
        })
    }

    /// The plain value `value` stands for, in the plugin format's own conversion.
    pub(crate) fn parameter_plain_answer(
        &self,
        param_id: ParamId,
        value: Normalized,
    ) -> Answer<std::result::Result<f64, ParamAskError>> {
        self.ask_parameter(GetParameterPlain { param_id, value }, None, |read| {
            read.plain
        })
    }

    /// The inverse of [`parameter_plain_answer`](Self::parameter_plain_answer).
    pub(crate) fn parameter_normalized_answer(
        &self,
        param_id: ParamId,
        plain: f64,
    ) -> Answer<std::result::Result<Normalized, ParamAskError>> {
        self.ask_parameter(GetParameterNormalized { param_id, plain }, None, |read| {
            read.value
        })
    }

    /// The plugin's display string for `value`.
    pub(crate) fn parameter_text_answer(
        &self,
        param_id: ParamId,
        value: Normalized,
    ) -> Answer<std::result::Result<String, ParamAskError>> {
        self.ask_parameter(GetParameterText { param_id, value }, None, |read| read.text)
    }

    /// The value the plugin parses `text` into, asked of the audio instance
    /// like every other parameter read.
    pub(crate) fn parameter_value_from_text_answer(
        &self,
        param_id: ParamId,
        text: &str,
    ) -> Answer<std::result::Result<Normalized, ParamAskError>> {
        let text = text.to_string();
        self.ask_parameter(GetParameterValueFromText { param_id, text }, None, |read| {
            read.value
        })
    }

    /// Queues `command`; a full queue answers it `Busy`.
    fn queue(&self, command: ControlCommand) -> bool {
        let Err(refused) = self.channels.push_control_back(command) else {
            return true;
        };
        refused.refuse();
        false
    }

    /// Has the server open the slab `slab` names (laid out as `layout`) and
    /// render through it from its next block. `true` once it has; `false` when
    /// it refused, did not answer within [`Timeouts::param`](tutti_plugin_types::Timeouts::param) or is gone.
    /// Control thread; the old slab stays valid until the caller drops it.
    pub(crate) fn setup_shared_memory(&self, slab: SlabHandle, layout: SlabLayout) -> bool {
        self.call_announcing(
            Announced::<SetupSharedMemory>::new(slab, layout),
            Allowance::Query,
        )
        .is_ok()
    }

    /// Wait until every setting queued before this call (a rate change, a render
    /// mode) has been applied, the control commands already in flight to the
    /// server have been handled, and the events the server sent because of them
    /// (a `LatencyChanged` a render-mode or rate change caused) have reached the
    /// listener. Control thread.
    ///
    /// **What the fence proves is that and no more**: a settle rides the audio
    /// lane's queue behind the settings, but settings jump the control queue, so
    /// a control command still queued (a `SetParameter`, say) is not waited for.
    /// The settle holds the blocks after it for two round trips to the control
    /// lane (see `AudioCommand::Settle` for why two) and takes no request slot.
    /// Blocks for at most two settle waits and a query's.
    pub(crate) fn settle(&self) {
        if self.lifecycle.is_crashed() {
            return;
        }
        let timeouts = self.lifecycle.timeouts();
        let (done_ask, done) = ask::ask::<()>();
        if !self.channels.push_block(AudioCommand::Settle { done }) {
            return;
        }
        let wait = timeouts
            .settle_wait()
            .saturating_mul(2)
            .saturating_add(timeouts.param_wait());
        let _ = await_reply(done_ask, wait);
    }

    /// Which preset the plugin considers current, if it will say (`None`: it
    /// has no query, or declined), or why the bridge has no answer
    /// ([`PresetError::Lost`] for a plugin that is gone, `Busy`, `Stalled`):
    /// filled and bounded as [`load_preset`](Self::load_preset) is, at
    /// [`Timeouts::param`]. A lane that ends unanswered cancels the answer.
    pub fn current_preset(&self) -> Answer<std::result::Result<Option<PresetId>, PresetError>> {
        self.call_answer(
            GetCurrentPreset,
            Allowance::Query,
            None,
            current_preset_read,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state the audio lane's thread keeps, for a test that takes a flush's
    /// frame as the lane would.
    pub(super) fn lane_state() -> dispatch::AudioState {
        dispatch::AudioState::new(
            tutti_plugin_types::Timeouts::default().drain,
            channels::response_ring().0,
        )
    }

    /// A bridge with no lane thread: its commands stay in the queues for a test
    /// to take, as the lane's thread would.
    pub(super) fn bridge_without_a_lane() -> AudioBridge {
        let channels = Channels::new(SampleRate::SR_48K, Arc::default())
            .expect("the channels")
            .0;
        AudioBridge {
            payloads: PayloadPool::new(
                SampleRate::SR_48K,
                channels.refusal_writer(),
                channels.leak_writer(),
            ),
            channels,
            lifecycle: Lifecycle::new(Arc::new(ServerWatch::new()), Timeouts::default()),
            transport: tutti_plugin_types::TransportCells::new(),
            transport_bell: tutti_plugin_types::BellSlot::default(),
            listener: Arc::new(Mutex::new(None)),
            responses_lost: channels::response_ring().2,
            host_edits: Arc::default(),
            refresh: Arc::default(),
            gesture_outbox: std::sync::Arc::new(tutti_plugin_types::HostEdits::new()),
        }
    }

    /// **A change heard while a list request is out discards that request's
    /// answer and asks again**: the old answer builds no table, the second
    /// request's does, and the table then takes the new list's parameter and
    /// refuses the old list's.
    #[test]
    fn a_change_heard_while_a_list_is_asked_is_read_again_and_the_old_answer_builds_nothing() {
        let bridge = bridge_without_a_lane();
        let asked = |bridge: &AudioBridge| {
            let mut asked = 0;
            while bridge.channels.pop_control().is_some() {
                asked += 1;
            }
            asked
        };
        let (old, new) = (ParamId::new(1), ParamId::new(2));
        let half = Normalized::of(0.5);
        bridge.declare_host_edits([old]);

        bridge.refresh_host_edits();
        assert_eq!(asked(&bridge), 1, "the change asks for the list");
        bridge.refresh_host_edits();
        assert_eq!(asked(&bridge), 0, "a change while one is out asks nothing");

        bridge.parameters_listed(Some(vec![ParameterInfo::new(old, "old")]));
        assert_eq!(
            bridge.write_parameter(old, half),
            Err(ParamWriteError::Unanswered(old)),
            "the old answer built no table"
        );
        assert_eq!(asked(&bridge), 1, "the stale answer asks again");

        bridge.parameters_listed(Some(vec![ParameterInfo::new(new, "new")]));
        assert_eq!(bridge.write_parameter(new, half), Ok(()));
        assert_eq!(
            bridge.write_parameter(old, half),
            Err(ParamWriteError::Undeclared(old))
        );
        assert_eq!(asked(&bridge), 0, "nothing more is asked");

        bridge.refresh_host_edits();
        assert_eq!(asked(&bridge), 1, "a change after the install asks again");
    }

    /// **A block submitted to an empty pool is refused and counted, nothing
    /// queued and nothing allocated.** Every pooled payload is held out, as
    /// when more are out than the queue and both threads can hold.
    #[test]
    fn a_block_submitted_to_an_empty_pool_is_refused_and_counted() {
        let bridge = bridge_without_a_lane();
        let mut held = Vec::new();
        while let Some(payload) = bridge.payloads.acquire() {
            held.push(payload);
        }
        let refusals = bridge.channels.commands_refused_cell();
        let before = refusals.get();
        let mut params = ParameterChanges::new();
        let submitted = assert_no_alloc::assert_no_alloc(|| {
            bridge.submit(
                1,
                64,
                MidiEventVec::new(),
                &mut params,
                Default::default(),
                Default::default(),
                TransportInfo::new(SampleRate::SR_48K),
                Default::default(),
            )
        });
        assert_eq!(submitted, Submitted::Refused);
        assert_eq!(refusals.get(), before + 1, "the refusal is counted");
        assert!(bridge.channels.pop_block().is_none(), "nothing queued");
    }

    /// **A full command queue is `Busy`, not a crash**. A bridge
    /// whose queue nothing drains (no thread) refuses a state request once
    /// the queue is full; the plugin is not dead and a retry is reasonable.
    /// Once the bridge is crashed, the same refusal is `PluginCrashed`.
    #[test]
    fn a_full_queue_is_busy_not_a_crash() {
        let bridge = bridge_without_a_lane();
        while bridge
            .channels
            .push_control(ControlCommand::tell(crate::CloseEditor))
            .is_ok()
        {}

        assert_eq!(
            waited_state(bridge.save_state(tutti_plugin_types::StateUse::Project)),
            Err(StateError::Busy)
        );
        assert_eq!(
            waited_state(bridge.load_state(&[1, 2, 3], tutti_plugin_types::StateUse::Project)),
            Err(StateError::Busy)
        );
        bridge.lifecycle.mark_crashed(PluginFailure::StreamClosed);
        assert_eq!(
            waited_state(bridge.load_state(&[1, 2, 3], tutti_plugin_types::StateUse::Project)),
            Err(StateError::PluginCrashed)
        );
    }

    /// **A query the full queue refused is an error, not the plugin's empty
    /// answer**: an app must not read a request that was never asked as the
    /// plugin's "none".
    #[test]
    fn a_refused_ask_is_an_error_and_is_not_read_as_an_empty_answer() {
        let bridge = bridge_without_a_lane();
        while bridge
            .channels
            .push_control(ControlCommand::tell(crate::CloseEditor))
            .is_ok()
        {}
        assert!(
            matches!(
                futures_lite::future::block_on(bridge.parameters_answer()),
                Some(Err(ParamAskError::Busy))
            ),
            "the refusal is Busy, not an empty list and not Stalled"
        );
        assert_eq!(
            futures_lite::future::block_on(bridge.load_preset(PresetId::Location("/x".into()))),
            Some(Err(PresetError::Busy)),
            "a preset load says Busy"
        );
    }

    /// **The host's wait outlasts the bridge's deadline by the margin, so a bridge
    /// that answers at its own deadline is still heard.** The bridge gives up on
    /// the server at `Timeouts::param` and replies into the `ask` then (a late
    /// answer or its `None`); the host's wait is `param_wait`, a margin longer.
    /// The rule is the pure `param_wait`, and an answer already in the `ask`
    /// is heard whatever the wait.
    #[test]
    fn the_hosts_wait_outlasts_the_bridges_deadline_by_the_margin() {
        let timeouts = {
            let mut t = Timeouts::default();
            t.param = Duration::from_millis(100);
            t.reply_margin = Duration::from_millis(200);
            t
        };
        assert_eq!(
            timeouts.param_wait(),
            timeouts.param + timeouts.reply_margin
        );
        let (waiting, reply) = ask::ask::<u8>();
        reply.send(7);
        assert_eq!(await_reply(waiting, timeouts.param_wait()), Ok(7));
    }

    /// The wait is still bounded: a bridge that never answers is given up on.
    #[test]
    fn a_bridge_that_never_answers_is_given_up_on() {
        let timeouts = {
            let mut t = Timeouts::default();
            t.param = Duration::from_millis(50);
            t.reply_margin = Duration::from_millis(50);
            t
        };
        let (waiting, _reply) = ask::ask::<u8>();
        assert_eq!(
            await_reply(waiting, timeouts.param_wait()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
    }

    /// The negotiated rate is stored once and read live.
    ///
    /// The audio thread never waits, so it sizes nothing from the period. The
    /// *bridge* thread does — its reply timeout in `dispatch` reads exactly this
    /// cell — so the storage has to keep working. The test goes through the real
    /// `Channels` rather than a local atomic, so it fails if that plumbing is
    /// disconnected.
    #[test]
    fn the_sample_rate_is_stored_and_updated_live() {
        let channels = Channels::new(SampleRate::SR_48K, Arc::default())
            .expect("the channels")
            .0;
        assert_eq!(channels.sample_rate(), SampleRate::SR_48K);

        channels.set_sample_rate(SampleRate::SR_192K);
        assert_eq!(channels.sample_rate(), SampleRate::SR_192K);
    }
}

/// What a push of a command comes to: nothing is queued for a plugin that is
/// gone, and a full queue refuses it. `push` runs only for a live plugin.
/// A lane's outcome as the reply of the request `M` and no other kind: the one
/// place a caller reads a reply's variant is `M::Reply`'s [`TryFrom`].
fn typed<M: Answered>(outcome: Outcome) -> std::result::Result<M::Reply, Lost> {
    M::Reply::try_from(outcome?.reply).map_err(Lost::of)
}

/// The state a save answered with: its bytes, and the writes pending on both
/// sides, the host's (`host`, read before the request) over the server's own
/// control's.
fn saved(
    received: Received,
    host: Vec<(ParamId, Normalized)>,
) -> std::result::Result<tutti_plugin_types::PluginState, Lost> {
    let ready = StateReady::try_from(received.reply).map_err(Lost::of)?;
    Ok(tutti_plugin_types::PluginState {
        bytes: received.object,
        pending: tutti_plugin_types::overlay_writes(ready.pending, host),
    })
}

/// A state request's answer waited for on the caller's thread: one cancelled
/// before the plugin answered (its lane ended) is a crashed plugin.
pub(crate) fn waited_state<T>(
    answer: Answer<std::result::Result<T, StateError>>,
) -> std::result::Result<T, StateError> {
    futures_lite::future::block_on(answer).unwrap_or(Err(StateError::PluginCrashed))
}

/// A preset load's answer waited for on the caller's thread: one cancelled
/// before the plugin answered is a lost plugin.
pub(crate) fn waited_preset(
    answer: Answer<std::result::Result<(), PresetError>>,
) -> std::result::Result<(), PresetError> {
    futures_lite::future::block_on(answer).unwrap_or(Err(PresetError::Lost))
}

/// A state request's failure as the error its caller reads.
fn state_lost(lost: Lost) -> StateError {
    match lost {
        Lost::Busy => StateError::Busy,
        Lost::Crashed => StateError::PluginCrashed,
        Lost::NoAnswer { after } => StateError::Stalled { after },
        Lost::Object(error) => error,
        Lost::Server(error) => StateError::Rejected(error.to_string()),
        Lost::Wrong => StateError::UnexpectedReply,
    }
}

/// A [`LoadState`]'s answer: the state was taken, or the plugin's refusal.
fn state_loaded(
    answer: std::result::Result<StateLoaded, Lost>,
) -> std::result::Result<(), StateError> {
    answer.map_err(state_lost)?.error.map_or(Ok(()), Err)
}

/// An editor request's failure as the error its caller reads.
fn editor_lost(lost: Lost, crashed: bool) -> EditorError {
    match lost {
        Lost::Busy => EditorError::Busy,
        // A lane that dropped the request without a crash is a request not served.
        Lost::Crashed if !crashed => EditorError::Busy,
        Lost::Crashed => EditorError::PluginCrashed,
        Lost::NoAnswer { after } => EditorError::NoAnswer { after },
        Lost::Server(error) => EditorError::Server(error),
        Lost::Wrong | Lost::Object(_) => EditorError::UnexpectedReply,
    }
}

/// A [`LoadPreset`]'s answer: what the plugin's control answered, as it
/// answered it, or why the bridge has none. No answer within the window is not a
/// refusal: the plugin was asked and may have loaded it. A server error is the
/// server's failure and another kind of reply is a broken peer; neither is the
/// plugin declining.
fn preset_loaded(
    answer: std::result::Result<PresetLoaded, Lost>,
) -> std::result::Result<(), PresetError> {
    answer.map_err(preset_lost)?.result
}

/// What a fork asks of a live plugin ([`AudioBridge::duplicate_asks`]).
#[derive(Debug)]
pub struct DuplicateAsks {
    /// Which preset the plugin considers current; asked first, `None` when the
    /// caller asked for none.
    pub preset: Option<Answer<std::result::Result<Option<PresetId>, PresetError>>>,
    /// The plugin's state with the writes not yet applied, stated beside it.
    pub state: Answer<std::result::Result<tutti_plugin_types::PluginState, StateError>>,
}

/// A current-preset reply as the answer its caller reads.
fn current_preset_read(
    answer: std::result::Result<CurrentPreset, Lost>,
) -> Option<std::result::Result<Option<PresetId>, PresetError>> {
    Some(answer.map(|current| current.id).map_err(preset_lost))
}

/// A state save's outcome as the answer its caller reads, ending its hold with
/// the answer (or with the request if it is dropped unanswered).
fn state_read(
    pending: Vec<(ParamId, Normalized)>,
    hold: Option<CallHold>,
) -> impl FnOnce(Outcome) -> Option<std::result::Result<tutti_plugin_types::PluginState, StateError>>
+ Send
+ 'static {
    move |outcome| {
        drop(hold);
        Some(
            outcome
                .and_then(|received| saved(received, pending))
                .map_err(state_lost),
        )
    }
}

/// A preset request's failure as the error its caller reads.
fn preset_lost(lost: Lost) -> PresetError {
    match lost {
        Lost::Busy => PresetError::Busy,
        Lost::Crashed => PresetError::Lost,
        Lost::NoAnswer { after } => PresetError::Stalled { after },
        Lost::Server(error) => PresetError::Server(error),
        // These requests carry no object, so `Object` is a reply of the wrong kind.
        Lost::Wrong | Lost::Object(_) => PresetError::UnexpectedReply,
    }
}

/// What a one-way push answers: the queue's own refusal, or a gone peer when the
/// bridge has crashed (its queue is not tried).
fn delivery(crashed: bool, push: impl FnOnce() -> Result<(), PushError>) -> Result<(), PushError> {
    if crashed {
        Err(PushError::Disconnected)
    } else {
        push()
    }
}

#[cfg(test)]
mod write_tests;

#[cfg(test)]
mod delivery_tests {
    use super::*;

    /// A command that was queued is `Ok`; one the full queue refused is `Full`,
    /// which a later call may cure; a dead plugin is `Disconnected`, and its
    /// queue is not even tried.
    #[test]
    fn a_push_is_queued_full_or_to_a_gone_plugin_each_by_itself() {
        assert_eq!(delivery(false, || Ok(())), Ok(()));
        assert_eq!(
            delivery(false, || Err(PushError::Full)),
            Err(PushError::Full)
        );
        assert_eq!(
            delivery(true, || panic!("a dead plugin's queue is not tried")),
            Err(PushError::Disconnected)
        );
    }
}

#[cfg(test)]
mod preset_loaded_tests {
    use super::*;
    use std::time::Duration;
    use tutti_plugin_types::ServerError;

    /// **Only the plugin's own answer can read as `Refused`.** Each way the
    /// bridge has no answer maps to its own cause: a full queue is `Busy`, a dead
    /// bridge `Lost`, a missed window `Stalled`, a server error `Server` with the
    /// server's text, and a reply of the wrong kind (or an object a `LoadPreset`
    /// never carries) `UnexpectedReply`.
    #[test]
    fn a_preset_answer_is_refused_only_when_the_plugin_declined() {
        let after = Duration::from_millis(250);
        let server = ServerError::LaneAlreadyOpen;
        let cases = [
            (
                Ok(PresetLoaded {
                    result: Err(PresetError::Refused),
                }),
                Err(PresetError::Refused),
            ),
            (Ok(PresetLoaded { result: Ok(()) }), Ok(())),
            (Err(Lost::Busy), Err(PresetError::Busy)),
            (Err(Lost::Crashed), Err(PresetError::Lost)),
            (
                Err(Lost::NoAnswer { after }),
                Err(PresetError::Stalled { after }),
            ),
            (
                Err(Lost::Server(server.clone())),
                Err(PresetError::Server(server)),
            ),
            (Err(Lost::Wrong), Err(PresetError::UnexpectedReply)),
            (
                Err(Lost::Object(StateError::UnexpectedReply)),
                Err(PresetError::UnexpectedReply),
            ),
        ];
        for (answer, expected) in cases {
            assert_eq!(preset_loaded(answer), expected);
        }
    }
}
