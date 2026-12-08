//! In-process messages between the audio thread and the bridge thread.
//! Distinct from wire-format `AudioRequest`/`ControlRequest` and their replies in `protocol/`.

use super::ask::{Ask, Reply};
use crate::transport::control::{Announced, Announces, Detached};
use crate::{Alone, Answered, ControlReply, ControlRequest, Refusals, ReturnsState, Unanswered};
use dpi::Size;
use std::time::Duration;
use tutti_plugin_types::{
    BlockStatus, PluginFailure, ResyncKind, ServerError, ServerLosses, StateError,
};
use tutti_plugin_types::{
    Changes, ChordValue, MidiEventVec, NoteExpressionChanges, NoteExpressionIntValue,
    NoteExpressionTextValue, ParamEdit, ParameterChanges, PluginTail, Samples, ScaleValue,
    TransportChanges, TransportInfo,
};
use tutti_plugin_types::{MidiAssignment, MidiMapApplied, RateRefusalCause, Told};
use tutti_units::SampleRate;

/// Audio-thread bulk payload for one `Process` command. Heap-boxed and
/// recycled between calls to avoid RT allocation.
#[derive(Debug)]
pub(super) struct ProcessPayload {
    /// Which block this is. Monotonic per plugin instance, starting at 1, and
    /// the same number that indexes this block's slab ring slot — the host and
    /// the server address the shared region by it.
    pub seq: u64,
    pub num_samples: usize,
    pub midi_events: MidiEventVec,
    pub param_changes: ParameterChanges,
    pub note_expression: NoteExpressionChanges,
    /// VST3 sequencer-context inputs. Empty until a host produces them.
    pub chords: Changes<ChordValue>,
    pub scales: Changes<ScaleValue>,
    pub expr_texts: Changes<NoteExpressionTextValue>,
    pub expr_ints: Changes<NoteExpressionIntValue>,
    pub transport: TransportInfo,
    /// The transport changes inside the block (never at frame 0).
    pub transport_changes: TransportChanges,
}

impl ProcessPayload {
    pub(super) fn empty(sample_rate: SampleRate) -> Self {
        Self {
            seq: 0,
            num_samples: 0,
            midi_events: MidiEventVec::new(),
            param_changes: ParameterChanges::new(),
            note_expression: NoteExpressionChanges::new(),
            chords: Changes::new(),
            scales: Changes::new(),
            expr_texts: Changes::new(),
            expr_ints: Changes::new(),
            transport: TransportInfo::new(sample_rate),
            transport_changes: TransportChanges::new(),
        }
    }
}

/// Audio thread → the audio lane's thread: what rides the block connection, in
/// the order the audio thread queued it.
pub(super) enum AudioCommand {
    Process(Box<ProcessPayload>),
    Reset,
    Stop,
    /// The parameter writes no block has carried, sent on this lane so they are
    /// in order with the blocks: it carries none itself. The lane's thread
    /// takes the writes from the slots when it dequeues this, so the taking and
    /// the sending are one step in the lane's order, and a block queued before
    /// it has already taken what was written before that block. Answered into
    /// `done` (`true` when the server applied them, or there were none).
    Params {
        done: Reply<bool>,
    },
    /// A caller's wait for everything queued before it to have been applied and
    /// heard: held behind the settings in this queue like them, answered into
    /// `done` once the control lane has been through two fences.
    Settle {
        done: Reply<()>,
    },
}

/// A setting the audio lane holds its blocks for. Requested by a caller into a slot, then written by the audio lane's
/// thread into a latest-value slot per kind ([`Channels::put_setting`](super::channels::Channels::put_setting)), never
/// queued, so a full control queue cannot lose one; taken first by the control
/// lane's thread, which answers `applied` once the server has applied it.
#[derive(Clone, Copy, Debug)]
pub(super) enum Setting {
    /// The rate the plugin runs at.
    SampleRate(SampleRate),
    /// Format-neutral render mode, encoded onto each format's own ABI at the
    /// FFI edge (VST3 `ProcessSetup::processMode`, CLAP `clap.render`, AU
    /// `kAudioUnitProperty_OfflineRender`, VST2
    /// `audioMasterGetCurrentProcessLevel`). The server answers it with
    /// nothing, so the lane's own fence after it is the answer.
    RenderMode(tutti_plugin_types::RenderMode),
    /// A round trip that proves the server has handled every request sent
    /// before it on this lane.
    Fence,
}

/// Callers and the audio thread → the control lane's thread: one request of the
/// message table, and what an answered one waits on.
///
/// A tell is the request alone, built without an allocation, so the audio thread
/// can queue one. An answered request is boxed so the slot stays the request's
/// size: the lane sends it, waits for the one reply and hands it to the call.
/// There is no shared response queue: a reply cannot be misrouted between
/// requests.
pub(super) enum ControlCommand {
    /// A request nothing answers.
    Tell(ControlRequest),
    /// An answered request.
    Ask(Box<Asked>),
}

/// An answered request: how it travels, and what the lane does for it besides
/// sending it.
pub(super) struct Asked {
    pub(super) carriage: Carriage,
    pub(super) call: Call,
    /// An answered request the lane runs straight after this one, before it
    /// takes another command: the two are one fact on the queue, with nothing
    /// another producer pushed handled between them.
    pub(super) then: Option<Box<Asked>>,
}

impl Asked {
    /// A request that is one frame each way, answered into `call`.
    pub(super) fn alone(msg: impl Alone, call: Call) -> Self {
        Self {
            carriage: Carriage::Alone(msg.into()),
            call,
            then: None,
        }
    }

    /// A request whose reply a state's object follows, answered into `call`.
    pub(super) fn returning_state(msg: impl ReturnsState, call: Call) -> Self {
        Self {
            carriage: Carriage::ReturningState(msg.into()),
            call,
            then: None,
        }
    }

    /// This request, then `next`, run in a row by the lane.
    pub(super) fn then(self, next: Self) -> Self {
        Self {
            then: Some(Box::new(next)),
            ..self
        }
    }

    /// Answers the request and the ones chained after it [`Lost::Busy`].
    fn refuse(self) {
        (self.call.done)(Err(Lost::Busy));
        if let Some(next) = self.then {
            next.refuse();
        }
    }
}

/// A request with what travels with it or comes with its reply, bound when the
/// command is built: only [`ControlCommand`]'s constructors make one, each from
/// the marker its row's kind carries, so a request has no way to go with an
/// object its row does not take.
pub(super) enum Carriage {
    /// One frame out and one back ([`Alone`]).
    Alone(ControlRequest),
    /// The request, then the object it announces.
    Announcing(ControlRequest, Detached),
    /// One frame out; a state's object follows the reply ([`ReturnsState`]).
    ReturningState(ControlRequest),
}

/// What the lane does for an answered request besides sending it.
pub(super) struct Call {
    /// The audio lane's answer to the flush of the host's writes, when the asker
    /// did not wait for it: the control lane waits for it (up to the parameter
    /// wait) before it sends, so the answer holds the writes made before.
    pub(super) flush: Option<Ask<bool>>,
    /// The request's wait.
    pub(super) allowance: Allowance,
    /// Given what the lane heard, on the lane's thread. Dropped unanswered when
    /// the lane ends, which cancels what waits on it.
    pub(super) done: Box<dyn FnOnce(Outcome) + Send>,
}

/// Which of the [`Timeouts`](tutti_plugin_types::Timeouts) rows a request's wait runs
/// under: the window the server has to answer, and how long a caller waits.
#[derive(Clone, Copy, Debug)]
pub(super) enum Allowance {
    /// A question the plugin answers from memory ([`Timeouts::param`]).
    ///
    /// [`Timeouts::param`]: tutti_plugin_types::Timeouts::param
    Query,
    /// A state's transfer ([`Timeouts::state`]), renewed by the server's
    /// `Working` up to its ceiling.
    ///
    /// [`Timeouts::state`]: tutti_plugin_types::Timeouts::state
    State,
    /// The editor's window ([`Timeouts::editor`]).
    ///
    /// [`Timeouts::editor`]: tutti_plugin_types::Timeouts::editor
    Editor,
    /// A rate change: the plugin's re-activation ([`Timeouts::rate`]).
    ///
    /// [`Timeouts::rate`]: tutti_plugin_types::Timeouts::rate
    Rate,
}

impl Allowance {
    /// The window the server has to answer, and the ceiling it may be renewed
    /// to.
    pub(super) fn window(self, timeouts: &tutti_plugin_types::Timeouts) -> (Duration, Duration) {
        match self {
            Self::Query => (timeouts.param, timeouts.param),
            Self::State => (timeouts.state, timeouts.state_ceiling()),
            Self::Editor => (timeouts.editor, timeouts.editor),
            Self::Rate => (timeouts.rate, timeouts.rate),
        }
    }

    /// How long a caller waits for the lane's answer: the window and a margin,
    /// so the lane's own report of a stall is the one that arrives.
    pub(super) fn wait(self, timeouts: &tutti_plugin_types::Timeouts) -> Duration {
        match self {
            Self::Query => timeouts.param_wait(),
            Self::State => timeouts.state_wait(),
            Self::Editor => timeouts.editor_wait(),
            Self::Rate => timeouts.rate.saturating_add(timeouts.param_wait()),
        }
    }
}

/// What the lane heard of an answered request: the reply, and the object that
/// followed it when its row [`ReturnsState`].
pub(super) struct Received {
    pub(super) reply: ControlReply,
    pub(super) object: Vec<u8>,
}

/// Why an answered request has no reply to give.
#[derive(Debug)]
pub(crate) enum Lost {
    /// The queue was full, or an earlier request still owed its answer.
    Busy,
    /// The bridge is crashed, or ended with the request unanswered.
    Crashed,
    /// The server did not answer within its window.
    NoAnswer {
        /// The window it had.
        after: Duration,
    },
    /// The server refused with an error in place of the answer.
    Server(ServerError),
    /// The server answered with another kind of reply than the request's.
    Wrong,
    /// The state was refused: the object that followed the reply, or the
    /// plugin's own failure to save it.
    Object(StateError),
}

impl Lost {
    /// A reply that is not the request's: the server's refusal, or the wrong
    /// kind.
    pub(super) fn of(reply: ControlReply) -> Self {
        match reply {
            ControlReply::Error { error } => Self::Server(error),
            ControlReply::StateRefused { error } => Self::Object(error),
            _ => Self::Wrong,
        }
    }
}

/// What the lane made of a request: its answer, or why there is none.
pub(super) type Outcome = Result<Received, Lost>;

impl ControlCommand {
    /// A request nothing answers.
    pub(super) fn tell(msg: impl Unanswered) -> Self {
        Self::Tell(msg.into())
    }

    /// A request that is one frame each way, answered into `call`.
    pub(super) fn ask(msg: impl Alone, call: Call) -> Self {
        Self::Ask(Box::new(Asked::alone(msg, call)))
    }

    /// A request that announces an object, sent with it, answered into `call`.
    pub(super) fn ask_announcing<M: Announces + Answered>(
        announced: Announced<M>,
        call: Call,
    ) -> Self
    where
        M::Object: Into<Detached>,
    {
        let (msg, object) = announced.detach();
        Self::asked(Carriage::Announcing(msg.into(), object), call)
    }

    /// A request whose reply a state's object follows, answered into `call`.
    pub(super) fn ask_state(msg: impl ReturnsState, call: Call) -> Self {
        Self::Ask(Box::new(Asked::returning_state(msg, call)))
    }

    fn asked(carriage: Carriage, call: Call) -> Self {
        Self::Ask(Box::new(Asked {
            carriage,
            call,
            then: None,
        }))
    }

    /// Whether the command has no reply: its caller learns nothing of its fate
    /// but from the counts.
    pub(super) fn is_fire_and_forget(&self) -> bool {
        matches!(self, Self::Tell(_))
    }

    /// Answers a request the queue refused with [`Lost::Busy`], so an awaiting
    /// caller is told it was not sent and not that the plugin died.
    pub(super) fn refuse(self) {
        if let Self::Ask(asked) = self {
            asked.refuse();
        }
    }
}

/// Bridge-thread → audio-thread (RT response path).
///
/// `Process` is on the RT path so it stays on a dedicated lock-free
/// queue, not on a per-request `Reply` (audio thread can't block).
///
/// **This queue carries no evidence about audio.** The slab answers that itself,
/// with a per-slot sequence number the server publishes after the last sample.
/// So these are notifications, not permissions — the host reads audio on the
/// strength of the slab, and emits silence for an unpublished block even if a
/// reply for it arrives.
///
/// What remains is the plugin's MIDI-out. The wire adapter decodes it on the
/// bridge thread (off-RT, see `dispatch`), so the list moves through the queue
/// already built; the RT thread only drains it into caller storage.
// `AudioProcessed` holds an inline-256 `MidiEventVec` (~5 KB) vs the zero-size
// `Error`. Intentional: the list is inline so popping + dropping it on the
// RT audio thread never touches the heap (see `submit`). Boxing would defeat
// that by moving the free onto the RT thread.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub(super) enum AudioResponse {
    AudioProcessed {
        /// The block this answers, as echoed by the server: its MIDI-out
        /// belongs with that block's audio (`take_replies`). The slab is what
        /// establishes the audio's validity.
        seq: u64,
        midi_out: MidiEventVec,
        /// What the plugin said of itself at the end of the block.
        status: BlockStatus,
        /// What the plugin's host refused while it ran the block.
        refusals: Refusals,
        /// The plugin's own log lines from the block.
        lines: tutti_plugin_types::LineVec,
    },
    /// A block failed. `seq` is `Some` when the failure is attributable to one
    /// request (the server replied `Error` to it) and `None` for a
    /// connection-level failure that ends every in-flight block. Either way the
    /// host needs no action: the server never published, so the sequence check
    /// fails and silence follows.
    Error { seq: Option<u64> },
}

/// Plugin-originated, unsolicited events observed on the control stream.
/// Delivered to a listener installed on `super::AudioBridge` via
/// `set_listener`; the bridge thread invokes it after draining replies.
#[derive(Debug, Clone)]
pub enum IpcEvent {
    /// The plugin's processing latency changed, in frames.
    LatencyChanged {
        /// The latency it reports now.
        samples: Samples,
    },
    /// The plugin reported a new tail length at runtime (CLAP only — see
    /// [`News::TailChanged`](crate::News::TailChanged)).
    TailChanged {
        /// The tail it reports now.
        tail: PluginTail,
    },
    /// The plugin edited a parameter itself (its editor, its own automation or
    /// a modulation it reports): one [`ParamEdit`], in the order the plugin
    /// made them.
    ParameterChanged {
        /// The edit: the parameter, its value now and the gesture it falls in.
        edit: ParamEdit,
    },
    /// The buses the plugin has now, which the host was not last told: sent
    /// before the [`Resync`](Self::Resync) of [`Io`](ResyncKind::Io) it goes
    /// with.
    IoLayout(tutti_plugin_types::Layout),
    /// The plugin asked the host to resync some aspect of its state at runtime
    /// (preset load, param-title change, IO change, full reload). Carries no
    /// payload — the host re-reads from the plugin in response.
    Resync(ResyncKind),
    /// The plugin re-declared its controller table: the table it declares now
    /// and who applies it, as the server read them at the notice.
    MidiMapChanged {
        /// The declared entries.
        assignments: Vec<MidiAssignment>,
        /// Who applies them.
        applied: MidiMapApplied,
    },
    /// The plugin asked to be processed again (CLAP's `request_process`, after
    /// it slept). Carries no payload: the host wakes the node it parked.
    ProcessRequested,
    /// The server told transport requests, which now wait in the bridge's queue
    /// ([`TransportCells`](tutti_plugin_types::TransportCells)). Carries no
    /// payload: the bridge rings the taker's bell.
    TransportQueued,
    /// The plugin was rebuilt and did not take the state it was saved with: it is
    /// at its defaults. Follows the [`Resync`](Self::Resync) of
    /// [`Reloaded`](ResyncKind::Reloaded).
    StateNotRestored {
        /// Why the state was not restored.
        reason: String,
    },
    /// A restart the host asked for did not happen: the plugin would not stop
    /// and runs as it was.
    WouldNotStop {
        /// Why the plugin would not stop.
        reason: String,
    },
    /// What the server's own work lost, cumulative.
    ///
    /// Boxed: the counts are wider than any other event.
    ServerLosses(Box<ServerLosses>),
    /// What the plugin answered to the rate or the render mode the host told
    /// it: taken, or refused and what it was left as.
    Told(tutti_plugin_types::Told),
    /// The bridge died: the subprocess never connected, failed the handshake,
    /// or its stream dropped mid-session.
    ///
    /// Unlike every other variant, this one is not the *plugin* speaking — it
    /// is the bridge reporting that the plugin can no longer speak at all. It
    /// fires once, from the site that noticed, and is terminal: the engine
    /// offers no relaunch, so recovery means loading a fresh plugin.
    ///
    /// `cause` holds the `IpcError` that ended the stream behind an `Arc`
    /// (that type is not `Clone`, and the reason has to outlive the call that
    /// produced it), reached as the failure's `source`. A host that asks later
    /// gets the real reason instead of a placeholder.
    ///
    /// **May arrive with no listener.** Two of the three crash sites run before
    /// `set_listener`, so a subscriber is not guaranteed to see this. The
    /// authoritative answer is the latched cause behind
    /// `PluginHandle::status`; this event is how a host learns *promptly*, not
    /// how it learns *reliably*.
    Crashed {
        /// What the site that noticed saw.
        cause: PluginFailure,
    },
}

/// How many parameter events [`Unsolicited`] holds between two drains.
pub(super) const UNSOLICITED_PARAMS: usize = 128;

/// A slot that holds the newest of what is put in, until it is taken.
///
/// A put into a held slot replaces it and says so, so the caller counts what
/// was lost. Putting and taking never allocate beyond the value itself.
struct Latest<T>(Option<T>);

impl<T> Latest<T> {
    const fn new() -> Self {
        Self(None)
    }

    /// Holds `value`; whether it replaced one not yet taken.
    fn put(&mut self, value: T) -> bool {
        self.0.replace(value).is_some()
    }

    /// The held value, leaving the slot empty.
    fn take(&mut self) -> Option<T> {
        self.0.take()
    }
}

/// The unsolicited events read off the control stream while a command waited
/// for its reply, held until its lane's loop hands them to the listener.
///
/// A plain buffer, not a queue between threads: `recv_reply` fills it and
/// the loop drains it after each command, both on the lane's thread, so it is
/// owned by the loop and lent to the handler. The listener runs after the drain
/// rather than from `recv_reply` itself so a slow listener never delays the
/// reply a blocked caller is waiting on.
///
/// **State events cannot be lost.** A latency, a tail and each resync kind is
/// a latest-wins slot: a plugin reporting its latency twice during one
/// command is heard once, with the second figure, and no flood of anything
/// else can evict it (PDC would never hear of it). Only parameter events
/// queue, bounded and allocated once: past [`UNSOLICITED_PARAMS`] the oldest
/// is dropped, counted ([`take_dropped`](Self::take_dropped)), and a
/// `Resync(ParamValues)` is raised in its place, so a host that lost a
/// parameter value is told to re-read them all.
///
/// **Delivery order** ([`drain`](Self::drain)), per command:
///
/// 0. `MidiMapChanged`, ahead of every resync: the pump's re-read of the
///    wiring after a `Reloaded` or `Io` resync finds the pushed table
///    already stored and its request raised.
/// 1. `Resync(Reloaded)`, then `Resync(Io)`, then `StateNotRestored`:
///    structural changes next. A
///    plugin that rebuilds itself or its buses and then reports parameters
///    reports them against the new table, so the host must rebuild before
///    it applies them.
/// 2. The parameter events, in arrival order.
/// 3. The latency, then the tail: values the host takes as they stand.
/// 4. `Resync(ParamTitles)`, then `Resync(ParamValues)`: a re-read
///    reads the plugin as it is now, so it must win over any queued value,
///    and a drop's `ParamValues` must follow the values that survived it.
/// 5. `ProcessRequested`, last: the node it wakes finds the host's view of
///    the plugin already current.
///
/// What is lost is the order of a parameter event *before* a structural
/// change in the same command: it is delivered after it, against the
/// rebuilt table. A `Reloaded` asks the host to re-read everything, which
/// covers it.
///
/// Filled one kind at a time ([`param`](Self::param),
/// [`latency`](Self::latency), [`tail`](Self::tail), [`resync`](Self::resync)),
/// so [`Crashed`](IpcEvent::Crashed), which the bridge sends from the site
/// that noticed, cannot come through here.
pub(super) struct Unsolicited {
    params: std::collections::VecDeque<ParamEdit>,
    latency: Option<Samples>,
    tail: Option<PluginTail>,
    rate: Option<Told>,
    /// What the plugin answered to each render mode it was told, oldest first:
    /// the lifecycle counts the answers against its tells.
    modes: std::collections::VecDeque<Told>,
    /// What a late answer is applied to, when it is read.
    lifecycle: Option<super::lifecycle::Lifecycle>,
    reloaded: bool,
    /// Why the last rebuild's state was not restored.
    state_not_restored: Latest<String>,
    /// Why the plugin last would not stop.
    would_not_stop: Latest<String>,
    /// The server's latest cumulative losses, until drained.
    server_losses: Option<ServerLosses>,
    io: bool,
    /// The buses the last `PluginIoChanged` carried, until drained.
    io_layout: Option<tutti_plugin_types::Layout>,
    param_titles: bool,
    param_values: bool,
    /// The controller table the last `PluginMidiMapChanged` carried, until
    /// drained: a level, so a later one replaces an earlier one. Drained
    /// before the structural resyncs.
    midi_map: Option<(Vec<MidiAssignment>, MidiMapApplied)>,
    process_requested: bool,
    /// Where the plugin's transport requests go, in the order it made them.
    transport: tutti_plugin_types::TransportCells,
    /// A transport request was queued since the last drain.
    transport_queued: bool,
    /// Events dropped (a parameter edit past the queue, a layout no plugin
    /// has) since the last [`take_dropped`](Self::take_dropped).
    dropped: u64,
}

impl Unsolicited {
    pub(super) fn new() -> Self {
        Self {
            params: std::collections::VecDeque::with_capacity(UNSOLICITED_PARAMS),
            latency: None,
            tail: None,
            rate: None,
            modes: std::collections::VecDeque::new(),
            lifecycle: None,
            reloaded: false,
            state_not_restored: Latest::new(),
            would_not_stop: Latest::new(),
            server_losses: None,
            io: false,
            io_layout: None,
            param_titles: false,
            param_values: false,
            midi_map: None,
            process_requested: false,
            transport: tutti_plugin_types::TransportCells::new(),
            transport_queued: false,
            dropped: 0,
        }
    }

    /// Queue a parameter event, dropping (and counting) the oldest when full.
    pub(super) fn param(&mut self, edit: ParamEdit) {
        if self.params.len() == UNSOLICITED_PARAMS {
            self.params.pop_front();
            self.dropped += 1;
            self.resync(ResyncKind::ParamValues);
        }
        self.params.push_back(edit);
    }

    /// The plugin's new latency, replacing one already held.
    pub(super) fn latency(&mut self, samples: Samples) {
        self.latency = Some(samples);
    }

    /// The plugin's new tail, replacing one already held.
    pub(super) fn tail(&mut self, tail: PluginTail) {
        self.tail = Some(tail);
    }

    /// An inbox whose late rate answers are applied to `lifecycle`.
    pub(super) fn with_lifecycle(
        lifecycle: super::lifecycle::Lifecycle,
        transport: tutti_plugin_types::TransportCells,
    ) -> Self {
        Self {
            transport,
            lifecycle: Some(lifecycle),
            ..Self::new()
        }
    }

    /// Apply the answer to a rate change the bridge stopped waiting for,
    /// **now**: it is read in stream order, ahead of whatever is read after it,
    /// so a later answer (the request being waited on) lands after it and wins.
    pub(super) fn late_rate_answer(&mut self, rate: SampleRate, refusal: Option<RateRefusalCause>) {
        if let Some(lifecycle) = self.lifecycle.clone() {
            super::dispatch::apply_rate_reply(&lifecycle, self, rate, refusal);
        }
    }

    /// The server's editor asked its window for `size`.
    pub(super) fn editor_wants_size(&mut self, size: Size) {
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.set_editor_wants(size);
        }
    }

    /// The server closed its editor on its own account.
    pub(super) fn editor_closed(&mut self) {
        if let Some(lifecycle) = &self.lifecycle {
            lifecycle.set_editor_closed();
        }
    }

    /// The plugin asked to be processed again; a second request adds nothing.
    pub(super) fn process_requested(&mut self) {
        self.process_requested = true;
    }

    /// Queues a transport request after the ones waiting; a full queue
    /// refuses the newest and counts it.
    pub(super) fn transport(&mut self, request: tutti_plugin_types::TransportRequest) {
        // A refusal is counted by the cells.
        let _ = self.transport.push(request);
        self.transport_queued = true;
    }

    /// What the plugin answered to a setting it was told. A rate's answer
    /// not yet drained is replaced and counted with the dropped events: the
    /// state applies the answer that is still the one it waits for. A render
    /// mode's answers all queue, in order: the state counts them against its
    /// tells.
    pub(super) fn told(&mut self, told: Told) {
        match told {
            Told::RateTook(_) | Told::RateRefused(_) => {
                self.dropped += u64::from(self.rate.replace(told).is_some());
            }
            Told::ModeTook(_) | Told::ModeRefused(_) => self.modes.push_back(told),
        }
    }

    /// The buses a `PluginIoChanged` carried; a later one replaces an earlier
    /// one not yet drained. A layout no plugin has
    /// ([`is_plausible`](tutti_plugin_types::Layout::is_plausible)) is dropped
    /// and counted with the dropped events.
    pub(super) fn io_layout(&mut self, layout: tutti_plugin_types::Layout) {
        if layout.is_plausible() {
            self.io_layout = Some(layout);
        } else {
            self.dropped += 1;
        }
    }

    /// A rebuilt plugin's refusal of its saved state. One already held is
    /// replaced and counted with the dropped events.
    pub(super) fn state_not_restored(&mut self, reason: String) {
        self.dropped += u64::from(self.state_not_restored.put(reason));
    }

    /// A restart the plugin would not make. One already held is replaced and
    /// counted with the dropped events.
    pub(super) fn would_not_stop(&mut self, reason: String) {
        self.dropped += u64::from(self.would_not_stop.put(reason));
    }

    /// The server's cumulative losses, replacing any held: a figure that is
    /// cumulative loses nothing by being replaced.
    pub(super) fn server_losses(&mut self, losses: ServerLosses) {
        self.server_losses = Some(losses);
    }

    /// The plugin re-declared its controller table: the latest table replaces
    /// one not yet drained.
    pub(super) fn midi_map_changed(
        &mut self,
        assignments: Vec<MidiAssignment>,
        applied: MidiMapApplied,
    ) {
        self.midi_map = Some((assignments, applied));
    }

    /// A resync request; a second of the same kind adds nothing.
    pub(super) fn resync(&mut self, kind: ResyncKind) {
        *match kind {
            ResyncKind::Reloaded => &mut self.reloaded,
            ResyncKind::Io => &mut self.io,
            ResyncKind::ParamTitles => &mut self.param_titles,
            ResyncKind::ParamValues => &mut self.param_values,
        } = true;
    }

    /// The held events, leaving the buffer empty, in the order the type
    /// documents: the controller table, structural resyncs, parameters,
    /// latency, tail, refresh resyncs.
    pub(super) fn drain(&mut self) -> impl Iterator<Item = IpcEvent> + '_ {
        let raised = |flag: &mut bool, kind| std::mem::take(flag).then_some(IpcEvent::Resync(kind));
        let layout = self.io_layout.take().map(IpcEvent::IoLayout);
        let structural = [
            raised(&mut self.reloaded, ResyncKind::Reloaded),
            raised(&mut self.io, ResyncKind::Io),
        ];
        let refresh = [
            raised(&mut self.param_titles, ResyncKind::ParamTitles),
            raised(&mut self.param_values, ResyncKind::ParamValues),
        ];
        let params = self
            .params
            .drain(..)
            .map(|edit| IpcEvent::ParameterChanged { edit });
        let latency = self
            .latency
            .take()
            .map(|samples| IpcEvent::LatencyChanged { samples });
        let tail = self.tail.take().map(|tail| IpcEvent::TailChanged { tail });
        let rate = self.rate.take().map(IpcEvent::Told);
        let modes = std::mem::take(&mut self.modes)
            .into_iter()
            .map(IpcEvent::Told);
        let process =
            std::mem::take(&mut self.process_requested).then_some(IpcEvent::ProcessRequested);
        let queued =
            std::mem::take(&mut self.transport_queued).then_some(IpcEvent::TransportQueued);
        let midi_map =
            self.midi_map
                .take()
                .map(|(assignments, applied)| IpcEvent::MidiMapChanged {
                    assignments,
                    applied,
                });
        let unrestored = self
            .state_not_restored
            .take()
            .map(|reason| IpcEvent::StateNotRestored { reason });
        let stuck = self
            .would_not_stop
            .take()
            .map(|reason| IpcEvent::WouldNotStop { reason });
        let losses = self
            .server_losses
            .take()
            .map(|losses| IpcEvent::ServerLosses(Box::new(losses)));
        layout
            .into_iter()
            .chain(midi_map)
            .chain(structural.into_iter().flatten())
            .chain(unrestored)
            .chain(stuck)
            .chain(losses)
            .chain(params)
            .chain(latency)
            .chain(tail)
            .chain(rate)
            .chain(modes)
            .chain(refresh.into_iter().flatten())
            .chain(queued)
            .chain(process)
    }

    /// How many parameter events were dropped since the last call.
    pub(super) fn take_dropped(&mut self) -> u64 {
        std::mem::take(&mut self.dropped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_units::{Normalized, ParamId};

    /// **A refusal of the saved state replaced before it was drained is
    /// counted**, and the latest reason is the one delivered.
    #[test]
    fn a_replaced_state_refusal_is_counted_and_the_latest_is_delivered() {
        let mut inbox = Unsolicited::new();
        inbox.state_not_restored("first".into());
        assert_eq!(inbox.take_dropped(), 0);
        inbox.state_not_restored("second".into());
        assert_eq!(inbox.take_dropped(), 1);
        let heard: Vec<_> = inbox.drain().collect();
        assert!(
            matches!(heard.as_slice(), [IpcEvent::StateNotRestored { reason }] if reason == "second"),
            "{heard:?}"
        );
    }

    /// **A controller table is a level**: a second push before the drain
    /// replaces the first, and the drain delivers the later table only.
    ///
    /// Spec: tutti.midimap.notice#1
    #[test]
    fn a_later_controller_table_replaces_one_not_yet_drained() {
        let entry = MidiAssignment {
            channel: None,
            source: tutti_plugin_types::MidiSource::PitchBend,
            param: ParamId::new(1),
        };
        let mut inbox = Unsolicited::new();
        inbox.midi_map_changed(vec![entry], MidiMapApplied::Host);
        inbox.midi_map_changed(Vec::new(), MidiMapApplied::Plugin);
        let heard: Vec<_> = inbox.drain().collect();
        assert!(
            matches!(
                heard.as_slice(),
                [IpcEvent::MidiMapChanged { assignments, applied: MidiMapApplied::Plugin }]
                    if assignments.is_empty()
            ),
            "{heard:?}"
        );
    }

    /// **A pushed controller table is delivered before the structural
    /// resyncs**: a resync makes the pump re-read the wiring, which must find
    /// the table already stored.
    ///
    /// Spec: tutti.midimap.notice#1
    #[test]
    fn the_controller_table_drains_before_the_structural_resyncs() {
        let mut inbox = Unsolicited::new();
        inbox.resync(ResyncKind::Io);
        inbox.resync(ResyncKind::Reloaded);
        inbox.midi_map_changed(Vec::new(), MidiMapApplied::Plugin);
        let heard: Vec<_> = inbox.drain().collect();
        assert!(
            matches!(
                heard.as_slice(),
                [
                    IpcEvent::MidiMapChanged { .. },
                    IpcEvent::Resync(ResyncKind::Reloaded),
                    IpcEvent::Resync(ResyncKind::Io)
                ]
            ),
            "{heard:?}"
        );
    }

    /// **A rate's answer replaced before it was drained is counted, and every
    /// render mode's answer is delivered in order**: the lifecycle counts the
    /// mode answers against its tells.
    #[test]
    fn a_replaced_rate_answer_is_counted_and_every_mode_answer_is_delivered() {
        use tutti_plugin_types::RenderMode;
        let mut inbox = Unsolicited::new();
        inbox.told(Told::ModeTook(RenderMode::Offline));
        inbox.told(Told::RateTook(tutti_units::SampleRate::SR_96K));
        inbox.told(Told::ModeRefused(RenderMode::Realtime));
        assert_eq!(inbox.take_dropped(), 0, "nothing replaced");
        inbox.told(Told::RateTook(tutti_units::SampleRate::SR_48K));
        assert_eq!(inbox.take_dropped(), 1);
        let heard: Vec<_> = inbox.drain().collect();
        assert!(
            matches!(
                heard.as_slice(),
                [
                    IpcEvent::Told(Told::RateTook(_)),
                    IpcEvent::Told(Told::ModeTook(RenderMode::Offline)),
                    IpcEvent::Told(Told::ModeRefused(RenderMode::Realtime))
                ]
            ),
            "{heard:?}"
        );
    }

    /// **A queued command is the size of one request**, the slot the audio
    /// thread's push path was built for: an answered request's carriage and call
    /// travel boxed, and a tell is the request alone.
    #[test]
    fn a_queued_command_is_the_size_of_a_request() {
        assert_eq!(
            std::mem::size_of::<ControlCommand>(),
            std::mem::size_of::<ControlRequest>()
        );
        assert!(std::mem::size_of::<ControlCommand>() <= 96);
    }

    /// **A request the queue refused is answered `Busy`, not left to read as a
    /// dead plugin**: the answer is filled, where a dropped reply would cancel it.
    #[test]
    fn a_refused_request_answers_busy() {
        let (answer, reply) = super::super::ask::awaited();
        ControlCommand::ask(
            crate::GetParameterList,
            Call {
                flush: None,
                allowance: Allowance::Query,
                done: Box::new(move |outcome| reply.send(matches!(outcome, Err(Lost::Busy)))),
            },
        )
        .refuse();
        assert_eq!(futures_lite::future::block_on(answer), Some(true));
    }

    /// Each drained event as a short label, for whole-sequence asserts.
    fn labels(inbox: &mut Unsolicited) -> Vec<String> {
        inbox
            .drain()
            .map(|ev| match ev {
                IpcEvent::ParameterChanged { edit } => format!("p{}", edit.id()),
                IpcEvent::LatencyChanged { samples } => format!("latency {}", samples.get()),
                IpcEvent::TailChanged { .. } => "tail".to_owned(),
                IpcEvent::ProcessRequested => "process".to_owned(),
                IpcEvent::TransportQueued => "transport queued".to_owned(),
                IpcEvent::Resync(kind) => format!("{kind:?}"),
                IpcEvent::IoLayout(_) => "io layout".to_owned(),
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    /// **The buses a `PluginIoChanged` carried are heard before its resync,
    /// once, the latest of two.** A resync with no layout is heard with none.
    #[test]
    fn the_announced_layout_precedes_its_resync() {
        let layout = |channels| tutti_plugin_types::Layout {
            inputs: vec![tutti_plugin_types::PluginBus::main(
                tutti_buffers::ChannelLayout::from_count(channels),
            )],
            outputs: Vec::new(),
        };
        let mut inbox = Unsolicited::new();
        inbox.io_layout(layout(2));
        inbox.io_layout(layout(4));
        inbox.resync(ResyncKind::Io);
        let heard: Vec<IpcEvent> = inbox.drain().collect();
        assert!(
            matches!(
                heard.as_slice(),
                [IpcEvent::IoLayout(l), IpcEvent::Resync(ResyncKind::Io)]
                    if *l == layout(4)
            ),
            "{heard:?}"
        );
        inbox.resync(ResyncKind::Io);
        assert_eq!(labels(&mut inbox), ["Io"]);
    }

    /// **A layout no plugin has is dropped and counted, and does not replace
    /// the one held.**
    #[test]
    fn an_implausible_layout_is_dropped_and_counted() {
        use tutti_plugin_types::{Layout, MAX_LAYOUT_BUSES, PluginBus};
        let stereo = || PluginBus::main(tutti_buffers::ChannelLayout::STEREO);
        let good = Layout {
            inputs: vec![stereo()],
            outputs: vec![stereo()],
        };
        let mut inbox = Unsolicited::new();
        inbox.io_layout(good.clone());
        inbox.io_layout(Layout {
            inputs: vec![
                PluginBus::main(tutti_buffers::ChannelLayout::from_count(0));
                MAX_LAYOUT_BUSES + 1
            ],
            outputs: Vec::new(),
        });
        inbox.io_layout(Layout {
            inputs: vec![stereo(); 9],
            outputs: Vec::new(),
        });
        assert_eq!(inbox.take_dropped(), 2);
        let heard: Vec<IpcEvent> = inbox.drain().collect();
        assert!(
            matches!(heard.as_slice(), [IpcEvent::IoLayout(l)] if *l == good),
            "{heard:?}"
        );
    }

    /// **A request to be processed again is heard once, after everything the
    /// host re-reads for**, so the node it wakes finds the host's view of the
    /// plugin current.
    #[test]
    fn a_process_request_is_heard_once_and_last() {
        let mut inbox = Unsolicited::new();
        inbox.process_requested();
        inbox.resync(ResyncKind::ParamValues);
        inbox.latency(Samples::new(64));
        inbox.process_requested();
        assert_eq!(labels(&mut inbox), ["latency 64", "ParamValues", "process"]);
        assert!(labels(&mut inbox).is_empty());
    }

    /// **The inbox hands parameter events over in arrival order and
    /// empties.**
    #[test]
    fn the_inbox_keeps_arrival_order_and_empties() {
        let mut inbox = Unsolicited::new();
        for i in 0..3 {
            inbox.param(ParamEdit::change(
                ParamId::new(i as u32),
                Normalized::default(),
            ));
        }
        inbox.latency(Samples::new(64));
        assert_eq!(labels(&mut inbox), ["p0", "p1", "p2", "latency 64"]);
        assert!(labels(&mut inbox).is_empty());
        assert_eq!(inbox.take_dropped(), 0);
    }

    /// **A flood of parameter events cannot evict a state event.** Latency,
    /// tail and resync arrive first, then more parameter events than the
    /// inbox holds (a preset load inside one `LoadState`): every state event
    /// is still delivered, latest-wins, the oldest parameter events are the
    /// ones dropped, the drops are counted, a `ParamValues` resync stands in
    /// for them, and the inbox never reallocates.
    #[test]
    fn a_parameter_flood_drops_only_parameters() {
        let mut inbox = Unsolicited::new();
        let cap = inbox.params.capacity();
        inbox.latency(Samples::new(32));
        inbox.tail(PluginTail::default());
        inbox.resync(ResyncKind::Reloaded);
        inbox.latency(Samples::new(64));
        let n = UNSOLICITED_PARAMS as i32;
        for i in 0..n + 2 {
            inbox.param(ParamEdit::change(
                ParamId::new(i as u32),
                Normalized::default(),
            ));
        }
        assert_eq!(inbox.params.capacity(), cap, "the inbox reallocated");
        assert_eq!(inbox.take_dropped(), 2);
        assert_eq!(inbox.take_dropped(), 0, "taking the count resets it");

        let got = labels(&mut inbox);
        let (reloaded, rest) = got.split_at(1);
        let (params, state) = rest.split_at(UNSOLICITED_PARAMS);
        assert_eq!(reloaded, ["Reloaded"]);
        assert_eq!(params.first().map(String::as_str), Some("p2"));
        assert_eq!(params.last(), Some(&format!("p{}", n + 1)));
        assert_eq!(state, ["latency 64", "tail", "ParamValues"]);
    }

    /// **Structural resyncs come before the parameter events, refresh
    /// resyncs after them.** A plugin that reloads (or rebuilds its buses)
    /// and then reports parameters reports them against its new table, so
    /// the host must hear `Reloaded` and `Io` first; a `ParamValues` re-read
    /// must win over every queued value, so it comes last. Every kind is
    /// raised, in the reverse of the delivery order, around the parameters.
    #[test]
    fn structural_resyncs_lead_and_refreshes_trail() {
        let mut inbox = Unsolicited::new();
        inbox.resync(ResyncKind::ParamValues);
        inbox.resync(ResyncKind::ParamTitles);
        inbox.tail(PluginTail::default());
        inbox.latency(Samples::new(16));
        inbox.resync(ResyncKind::Io);
        inbox.resync(ResyncKind::Reloaded);
        inbox.param(ParamEdit::change(ParamId::new(0), Normalized::default()));
        inbox.param(ParamEdit::change(ParamId::new(1), Normalized::default()));
        inbox.resync(ResyncKind::Reloaded);
        assert_eq!(
            labels(&mut inbox),
            [
                "Reloaded",
                "Io",
                "p0",
                "p1",
                "latency 16",
                "tail",
                "ParamTitles",
                "ParamValues"
            ]
        );
        assert!(labels(&mut inbox).is_empty(), "every slot was taken");
    }

    /// **A transport request the server told waits in the cells in the order
    /// made, none merged, and the one past the capacity is the one refused and
    /// counted; the drain tells once that requests wait.**
    /// Spec: tutti.ext-clap-transport-control.deliver#2
    #[test]
    fn transport_news_waits_in_order_and_the_newest_past_the_capacity_is_counted() {
        use tutti_plugin_types::{TransportCells, TransportRequest};
        use tutti_units::Beat;
        let mut inbox = Unsolicited::new();
        let cells = inbox.transport.clone();
        let made = |i: usize| TransportRequest::Jump(Beat::new(i as f64));
        for i in 0..TransportCells::CAPACITY {
            inbox.transport(made(i));
        }
        inbox.transport(TransportRequest::Start);
        assert_eq!(cells.refused(), tutti_units::Losses::refused(1));
        let taken: Vec<_> = std::iter::from_fn(|| cells.pop()).collect();
        assert_eq!(
            taken,
            (0..TransportCells::CAPACITY).map(made).collect::<Vec<_>>()
        );
        assert_eq!(labels(&mut inbox), ["transport queued"]);
        assert!(labels(&mut inbox).is_empty());
    }
}
