//! Per-block process inputs/outputs beyond the audio buffer.
//!
//! [`ProcessContext`] gathers the best-effort per-block *inputs* (MIDI,
//! parameter automation, note expression, transport, sequencer context) a
//! plugin may consume; [`ProcessOutput`] gathers the per-block *outputs* it may
//! emit. Both are format-agnostic so the shared
//! [`Processor`](crate::Processor) trait and the four format host
//! crates speak the same vocabulary.

use arrayvec::ArrayVec;
use tutti_graph_node::{Helpers, Offset, RtRecord, UmpAt};

use crate::{
    Changes, ChordValue, Faults, MidiEventVec, NoteExpressionChanges, NoteExpressionIntValue,
    NoteExpressionTextValue, ParameterChanges, PluginFault, ScaleValue, TransportChange,
    TransportInfo, WireMidi,
};
use tutti_units::{Normalized, ParamId};

/// Sequencer-context inputs for one block: chords, scales, per-note text and
/// integer per-note expression.
///
/// The host sends this bundle as [`ProcessContext::expressive`] only when
/// [`HostGates::sequencer_context`](crate::HostGates::sequencer_context) is on.
/// Only the VST3 loader reads it.
#[derive(Default, Debug)]
pub struct ExpressiveContext<'a> {
    /// Chord events in effect this block. `None` when the host sends no chord
    /// track — not "no chord".
    pub chords: Option<&'a Changes<ChordValue>>,
    /// Scale/key events in effect this block. `None` when the host sends no
    /// key lane.
    pub scales: Option<&'a Changes<ScaleValue>>,
    /// Per-note text annotations for this block.
    pub expr_texts: Option<&'a Changes<NoteExpressionTextValue>>,
    /// Per-note stepped expression for this block, for the dimensions a `0..=1`
    /// scale cannot carry.
    pub expr_ints: Option<&'a Changes<NoteExpressionIntValue>>,
}

/// Per-block inputs to [`Processor::process`](crate::Processor::process)
/// beyond the audio buffer.
///
/// Each gated field is `Some` only when the matching [`HostGates`](crate::HostGates)
/// field is on — the host gates the send on the flag, never on the plugin's
/// format.
#[derive(Default)]
pub struct ProcessContext<'a> {
    /// MIDI for this block, in ascending time order. An empty slice rather than
    /// an `Option` — every format takes MIDI, so there is no "did not send"
    /// state to distinguish from "sent nothing".
    pub midi_events: &'a [UmpAt],
    /// Always sent when there are changes: automation has no gate.
    pub param_changes: Option<&'a ParameterChanges>,
    /// Sent only when [`HostGates::note_expression`](crate::HostGates::note_expression) is on.
    pub note_expression: Option<&'a NoteExpressionChanges>,
    /// Sent only when [`HostGates::transport`](crate::HostGates::transport) is on.
    pub transport: Option<&'a TransportInfo>,
    /// The transport changes inside the block (for a chunked Processor, the
    /// chunk's so far: see [`Processor::chunk`](crate::Processor::chunk)), in time order, each at its
    /// frame ([`TransportChange`]); `transport` is the one at the first frame.
    /// Empty when there are none, or for a plugin told no transport. Only a
    /// format with an inter-block transport event (CLAP) or one that
    /// cuts the block at each change ([`Pieces`](crate::Pieces), VST2 and VST3) reads
    /// it; AU reads `transport` alone.
    pub transport_changes: &'a [TransportChange],
    /// Sent only when [`HostGates::sequencer_context`](crate::HostGates::sequencer_context) is on.
    pub expressive: Option<ExpressiveContext<'a>>,
    /// The render's helper threads, lent for this block's `process` call.
    /// `None` when none are lent (inside a block the executor spreads over its
    /// pool): a request for them is refused. Only the CLAP host reads it, to
    /// serve `clap.thread-pool`.
    pub helpers: Option<&'a dyn Helpers>,
}

/// Every field, the helpers as their participant count (a `dyn Helpers` has no
/// `Debug`).
impl std::fmt::Debug for ProcessContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessContext")
            .field("midi_events", &self.midi_events)
            .field("param_changes", &self.param_changes)
            .field("note_expression", &self.note_expression)
            .field("transport", &self.transport)
            .field("transport_changes", &self.transport_changes)
            .field("expressive", &self.expressive)
            .field("helpers", &self.helpers.map(Helpers::participants))
            .finish()
    }
}

impl<'a> ProcessContext<'a> {
    /// Builds a context with no MIDI and every best-effort input absent.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the context gives a Processor nothing beyond audio: no MIDI, no
    /// input of any kind, no helper threads.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let Self {
            midi_events,
            param_changes,
            note_expression,
            transport,
            transport_changes,
            expressive,
            helpers,
        } = self;
        midi_events.is_empty()
            && param_changes.is_none()
            && note_expression.is_none()
            && transport.is_none()
            && transport_changes.is_empty()
            && expressive.is_none()
            && helpers.is_none()
    }

    /// Attaches this block's MIDI (builder).
    #[must_use]
    pub fn midi(mut self, events: &'a [UmpAt]) -> Self {
        self.midi_events = events;
        self
    }

    /// Attaches parameter automation (builder).
    #[must_use]
    pub fn params(mut self, changes: &'a ParameterChanges) -> Self {
        self.param_changes = Some(changes);
        self
    }

    /// Attaches note expression (builder). Call only when
    /// [`HostGates::note_expression`](crate::HostGates::note_expression) is on.
    #[must_use]
    pub fn note_expression(mut self, changes: &'a NoteExpressionChanges) -> Self {
        self.note_expression = Some(changes);
        self
    }

    /// Attaches transport state (builder). Call only when
    /// [`HostGates::transport`](crate::HostGates::transport) is on.
    #[must_use]
    pub fn transport(mut self, info: &'a TransportInfo) -> Self {
        self.transport = Some(info);
        self
    }

    /// Attaches the transport changes inside the block (builder). Call only
    /// when [`HostGates::transport`](crate::HostGates::transport) is on.
    #[must_use]
    pub fn transport_changes(mut self, changes: &'a [TransportChange]) -> Self {
        self.transport_changes = changes;
        self
    }

    /// Attaches sequencer context (builder). Call only when
    /// [`HostGates::sequencer_context`](crate::HostGates::sequencer_context) is on.
    #[must_use]
    pub fn expressive(mut self, ctx: ExpressiveContext<'a>) -> Self {
        self.expressive = Some(ctx);
        self
    }

    /// Lends the render's helper threads for this block (builder).
    #[must_use]
    pub fn helpers(mut self, helpers: &'a dyn Helpers) -> Self {
        self.helpers = Some(helpers);
        self
    }
}

/// What a plugin says about itself at the end of a block, in a form every
/// format that has one shares. Only CLAP has a live
/// per-block status (`clap_process_status`); VST2, VST3 and AU report
/// [`Continue`](Self::Continue) always, so the node reports nothing for them
/// and the declared tail ceiling stands.
///
/// CLAP's *continue* and *continue if not quiet* are both
/// [`Continue`](Self::Continue): neither narrows anything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BlockStatus {
    /// Nothing to report: the declared tail ceiling stands.
    #[default]
    Continue,
    /// The plugin made no new signal and is still ringing out: the node
    /// reports the ceiling (what it reports when it says nothing, so this
    /// narrows nothing).
    Tail,
    /// The plugin is asleep: its output is silent and it will stay so until
    /// it is given input. The node reports no tail and is idle.
    Sleep,
}

/// Per-block outputs from
/// [`Processor::process`](crate::Processor::process) beyond the
/// audio buffer.
///
/// **Owned by the caller and reused across blocks.** `process` takes one as an
/// out-parameter and fills it; the caller keeps it, so its heap capacity
/// survives from block to block and the realtime path stops allocating once
/// warm. Reset it with [`clear`](Self::clear), never by assigning a fresh
/// value — that discards exactly the capacity the reuse exists for.
#[derive(Default, Debug)]
pub struct ProcessOutput {
    /// MIDI the plugin emitted this block — a note effect's output, or an
    /// instrument echoing what it consumed.
    ///
    /// Capped at [`MIDI_STACK_CAPACITY`](crate::MIDI_STACK_CAPACITY): fill it
    /// through [`emit_midi`](Self::emit_midi), which drops and counts what
    /// does not fit. `MidiEventVec::extend` panics past the cap.
    pub midi_events: MidiEventVec,
    /// Parameter changes the plugin made itself, so the host can follow a knob
    /// the user turned in the plugin's own editor.
    ///
    /// Empty, with room for nothing, until
    /// [`reserve_params`](Self::reserve_params) sizes it; fill it through
    /// [`emit_param_point`](Self::emit_param_point), which never grows it.
    pub param_changes: ParameterChanges,
    /// Note expression the plugin emitted this block.
    pub note_expression: NoteExpressionChanges,
    /// The plugin's own log lines (built with [`RtRecord::line`]) the Processor
    /// carried this block, for the node to log at its piece. A Processor
    /// pushes with `try_push` and keeps the line for the next block when the
    /// four are taken, so nothing is lost between blocks. Reset by
    /// [`clear`](Self::clear), which keeps the storage.
    pub lines: LineVec,
    // MIDI events `emit_midi` dropped this block for want of room.
    midi_dropped: usize,
    // Parameter writes the plugin refused this block.
    params_refused: usize,
    // MIDI events a chunked Processor accepted and could not send.
    midi_lost: usize,
    // Audio entries the plugin refused this block.
    entries_refused: usize,
    // Input messages a Processor's host refused this block.
    input_refused: usize,
    // Input pulls the plugin made that its host refused this block.
    input_pulls_refused: usize,
    // Whether a chunk this call completed went without its parameter changes.
    params_unsent: bool,
    // What the plugin said of itself at the end of the block.
    status: BlockStatus,
    // The faults the block's format code pushed.
    faults: Faults,
    // Whether the Processor has no answer yet to say what happened.
    unanswered: bool,
    // Chords and scales a chunked Processor could not hold.
    harmony_lost: usize,
}

/// The plugin's log lines one block carries: the room a node call has for
/// records (`tutti_graph`'s four slots), so a block cannot carry a line the
/// call would count lost.
pub const MAX_LINES: usize = 4;

/// The plugin's log lines one block carries ([`ProcessOutput::lines`]).
pub type LineVec = ArrayVec<RtRecord, MAX_LINES>;

impl ProcessOutput {
    /// Empties every list, keeping the storage behind it.
    ///
    /// Call at the top of each block. The block's parameter queues go back
    /// to `param_changes`' spares with their point storage
    /// ([`ParameterChanges::clear`]), so a reader of `param_changes` never
    /// sees last block's queues and the next block reuses their storage.
    pub fn clear(&mut self) {
        self.midi_events.clear();
        self.midi_dropped = 0;
        self.params_refused = 0;
        self.midi_lost = 0;
        self.entries_refused = 0;
        self.input_refused = 0;
        self.input_pulls_refused = 0;
        self.params_unsent = false;
        self.status = BlockStatus::Continue;
        self.faults.clear();
        self.unanswered = false;
        self.harmony_lost = 0;
        self.lines.clear();
        self.param_changes.clear();
        self.note_expression.changes.clear();
    }

    /// Says `n` occurrences of `fault` happened in this block, for the node to
    /// log once when it begins ([`Faults::push`]). For a fault with no count of
    /// its own: a refusal that has one is counted by its `count_*` method.
    /// Reset by [`clear`](Self::clear).
    pub fn fault(&mut self, fault: PluginFault, n: usize) {
        self.faults.push(fault, n);
    }

    /// The faults pushed since the last [`clear`](Self::clear).
    pub fn faults(&self) -> &Faults {
        &self.faults
    }

    /// Adds the faults another block, on the far side of a wire, collected.
    pub fn merge_faults(&mut self, other: &Faults) {
        self.faults.merge(other);
    }

    /// Says this call cannot tell what happened to the block's faults and
    /// refusals yet: a Processor whose host answers a chunk or two late has
    /// nothing to report for a call that collected no answer, which is not a
    /// call without faults. Reset by [`clear`](Self::clear).
    pub fn mark_unanswered(&mut self) {
        self.unanswered = true;
    }

    /// Whether the call is [`mark_unanswered`](Self::mark_unanswered): its counts
    /// and faults are empty for want of an answer, not because nothing happened.
    pub fn unanswered(&self) -> bool {
        self.unanswered
    }

    /// Adds `n` to the chords and scales a chunked Processor could not hold in
    /// the chunk. The node adds them to its dropped harmony events. Reset by
    /// [`clear`](Self::clear).
    pub fn count_harmony_lost(&mut self, n: usize) {
        self.harmony_lost += n;
    }

    /// The chords and scales counted by [`count_harmony_lost`](Self::count_harmony_lost)
    /// since the last [`clear`](Self::clear).
    pub fn harmony_lost(&self) -> usize {
        self.harmony_lost
    }

    /// Sizes [`param_changes`](Self::param_changes) for `queues` parameter
    /// queues (the plugin's parameter count) of up to `points` points each
    /// ([`ParameterChanges::reserved`]), dropping what it held. Allocates;
    /// call it off the audio thread, when the plugin is loaded.
    pub fn reserve_params(&mut self, queues: usize, points: usize) {
        self.param_changes = ParameterChanges::reserved(queues, points);
    }

    /// Appends `events` to [`midi_events`](Self::midi_events) until it is
    /// full, and drops the rest. Returns how many were dropped, which also
    /// adds to [`midi_dropped`](Self::midi_dropped). Allocation-free: the
    /// list is inline and capped.
    pub fn emit_midi(&mut self, events: impl IntoIterator<Item = WireMidi>) -> usize {
        let mut dropped = 0;
        for e in events {
            if self.midi_events.try_push(e).is_err() {
                dropped += 1;
            }
        }
        self.midi_dropped += dropped;
        dropped
    }

    /// Adds `n` to the events [`midi_dropped`](Self::midi_dropped) counts: the plugin's
    /// MIDI out that a Processor lost before it reached [`midi_events`](Self::midi_events)
    /// (an output queue between the plugin and the block that had no room), so the loss
    /// is reported with the rest. Input a host refused is
    /// [`count_input_refused`](Self::count_input_refused).
    pub fn count_midi_dropped(&mut self, n: usize) {
        self.midi_dropped += n;
    }

    /// The MIDI events [`emit_midi`](Self::emit_midi) dropped since the last
    /// [`clear`](Self::clear), for want of room: the plugin emitted more than
    /// [`MIDI_STACK_CAPACITY`](crate::MIDI_STACK_CAPACITY) in one block.
    pub fn midi_dropped(&self) -> usize {
        self.midi_dropped
    }

    /// Adds `n` to the parameter writes the plugin refused in this block: a
    /// format that applies the block's [`ProcessContext::param_changes`]
    /// itself and can be refused (VST2's `setParameter` on an index the
    /// plugin lacks) says how many. Reset by [`clear`](Self::clear).
    pub fn count_params_refused(&mut self, n: usize) {
        self.params_refused += n;
    }

    /// The parameter writes the plugin refused since the last
    /// [`clear`](Self::clear), as [`count_params_refused`](Self::count_params_refused)
    /// counted them.
    pub fn params_refused(&self) -> usize {
        self.params_refused
    }

    /// Adds `n` to the node's MIDI events (UMP packets) that a chunked Processor
    /// ([`Processor::chunk`](crate::Processor::chunk)) took in earlier calls and lost when it
    /// shipped their chunk: the chunk could not be staged, or the peer refused it. For the graph node, which
    /// folds them into its dropped-MIDI counts and skips the rest of every
    /// SysEx open in them. Reset by [`clear`](Self::clear).
    pub fn count_midi_lost(&mut self, n: usize) {
        self.midi_lost += n;
    }

    /// The MIDI events counted by [`count_midi_lost`](Self::count_midi_lost)
    /// since the last [`clear`](Self::clear).
    pub fn midi_lost(&self) -> usize {
        self.midi_lost
    }

    /// Adds `n` to the input messages a Processor's own host refused in this block, in the
    /// host's unit (a message: a MIDI 1.0 message or a whole SysEx message, not a UMP
    /// packet): a SysEx dropped whole, a message of a Group the format cannot hear, an
    /// event past the host's room, an event handed to a plugin that refused the entry.
    /// These are not the node's events and not a chunk that never reached the plugin
    /// ([`count_midi_lost`](Self::count_midi_lost)): the node counts them apart and does not
    /// cut the SysEx it has open. Reset by [`clear`](Self::clear).
    pub fn count_input_refused(&mut self, n: usize) {
        self.input_refused += n;
    }

    /// The messages counted by [`count_input_refused`](Self::count_input_refused) since the
    /// last [`clear`](Self::clear).
    pub fn input_refused(&self) -> usize {
        self.input_refused
    }

    /// Adds `n` to the audio entries the plugin refused in this block: a format whose
    /// plugin can refuse a render call (VST2's closed gate, a missing entry, pins grown past
    /// the buffer) says how many pieces of the block rendered silence. The block still
    /// returns `Ok`: its other pieces rendered. Reset by [`clear`](Self::clear).
    pub fn count_entries_refused(&mut self, n: usize) {
        self.entries_refused += n;
    }

    /// The audio entries counted by [`count_entries_refused`](Self::count_entries_refused)
    /// since the last [`clear`](Self::clear).
    pub fn entries_refused(&self) -> usize {
        self.entries_refused
    }

    /// Adds `n` to the input pulls the plugin made in this block that its host refused for
    /// want of an answer (the plugin heard an error for each). Not an entry the plugin
    /// refused ([`count_entries_refused`](Self::count_entries_refused)): the render ran.
    /// Reset by [`clear`](Self::clear).
    pub fn count_input_pulls_refused(&mut self, n: usize) {
        self.input_pulls_refused += n;
    }

    /// The pulls counted by [`count_input_pulls_refused`](Self::count_input_pulls_refused)
    /// since the last [`clear`](Self::clear).
    pub fn input_pulls_refused(&self) -> usize {
        self.input_pulls_refused
    }

    /// Says the chunk this call completed shipped without its parameter
    /// changes (a chunked Processor could not stage it, or the peer refused
    /// it): the graph node owes each parameter's latest value to the next
    /// chunk. Reset by [`clear`](Self::clear).
    pub fn set_params_unsent(&mut self) {
        self.params_unsent = true;
    }

    /// Whether [`set_params_unsent`](Self::set_params_unsent) was called since
    /// the last [`clear`](Self::clear).
    pub fn params_unsent(&self) -> bool {
        self.params_unsent
    }

    /// Records what the plugin said of itself at the end of the block (CLAP's
    /// process status). The last call wins; reset to
    /// [`BlockStatus::Continue`] by [`clear`](Self::clear).
    pub fn set_status(&mut self, status: BlockStatus) {
        self.status = status;
    }

    /// The status set since the last [`clear`](Self::clear), or
    /// [`BlockStatus::Continue`].
    pub fn status(&self) -> BlockStatus {
        self.status
    }

    /// Appends one automation point within the room
    /// [`reserve_params`](Self::reserve_params) gave
    /// [`param_changes`](Self::param_changes)
    /// ([`ParameterChanges::add_change`]: same matching on the full
    /// [`ParamId`]). Never allocates: past the
    /// room the parameter keeps its latest value, or a parameter past every
    /// queue is dropped, and `false` is returned, counted in the set's
    /// [`ParameterChanges::points_overflowed`].
    pub fn emit_param_point(
        &mut self,
        param_id: ParamId,
        sample_offset: Offset,
        value: Normalized,
    ) -> bool {
        self.param_changes
            .add_change(param_id, sample_offset, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MIDI_STACK_CAPACITY;
    use tutti_ump::Ump;

    /// **`emit_midi` fills to the cap, drops and counts the rest, and never
    /// panics**; `clear` resets the count with the list. What lets a loader
    /// copy a plugin's MIDI-out whatever its size without growing (or, with
    /// `extend`, panicking on) the inline list.
    #[test]
    fn emit_midi_caps_and_counts() {
        let mut out = ProcessOutput::default();
        let events = (0..MIDI_STACK_CAPACITY as u32 + 44).map(|i| WireMidi {
            offset: i,
            ump: Ump([0x2090_3C40, 0, 0, 0]),
        });
        assert_eq!(out.emit_midi(events), 44);
        assert_eq!(out.midi_events.len(), MIDI_STACK_CAPACITY);
        assert_eq!(
            out.midi_events[MIDI_STACK_CAPACITY - 1].offset,
            255,
            "the first kept"
        );
        assert_eq!(
            out.emit_midi([WireMidi {
                offset: 0,
                ump: Ump([0x2090_3C40, 0, 0, 0])
            }]),
            1
        );
        assert_eq!(out.midi_dropped(), 45);
        out.clear();
        assert_eq!(out.midi_dropped(), 0);
        assert!(out.midi_events.is_empty());
    }

    /// **The loss reports of a chunked Processor accumulate within a block and
    /// `clear` resets them**: the node reads them after each call, and a flag
    /// left from the last block would fold a loss twice.
    #[test]
    fn loss_reports_accumulate_and_clear() {
        let mut out = ProcessOutput::default();
        assert!(!out.params_unsent());
        out.count_midi_lost(2);
        out.count_midi_lost(3);
        out.count_entries_refused(1);
        out.count_entries_refused(2);
        out.count_input_refused(4);
        out.set_params_unsent();
        assert_eq!(out.midi_lost(), 5);
        assert_eq!(out.entries_refused(), 3);
        assert_eq!(out.input_refused(), 4);
        assert!(out.params_unsent());
        out.clear();
        assert_eq!(out.midi_lost(), 0);
        assert_eq!(out.entries_refused(), 0);
        assert_eq!(out.input_refused(), 0);
        assert!(!out.params_unsent());
    }

    /// **A block carries four lines and hands the fifth back; `clear` empties
    /// the list**: the Processor keeps the line that does not fit for the next
    /// block, so nothing is lost between them.
    #[test]
    fn a_block_carries_four_lines_and_clear_empties_them() {
        use tutti_graph_node::{RtLevel, RtTarget};
        let line = |n: usize| RtRecord::line(RtLevel::Info, RtTarget::Plugin, &n.to_string());
        let mut out = ProcessOutput::default();
        for n in 0..MAX_LINES {
            assert!(out.lines.try_push(line(n)).is_ok());
        }
        assert!(
            out.lines.try_push(line(9)).is_err(),
            "the fifth does not fit"
        );
        let texts: Vec<_> = out.lines.iter().filter_map(RtRecord::text).collect();
        assert_eq!(texts, ["0", "1", "2", "3"], "in the order pushed");
        out.clear();
        assert!(out.lines.is_empty());
        assert!(out.lines.try_push(line(5)).is_ok(), "the room is back");
    }

    /// **`clear` resets `mark_unanswered`**:
    /// a served call that collected no reply is not a call without faults, and
    /// the node must not read it as one.
    #[test]
    fn unanswered_is_cleared() {
        let mut out = ProcessOutput::default();
        assert!(!out.unanswered());
        out.mark_unanswered();
        assert!(out.unanswered());
        out.clear();
        assert!(!out.unanswered());
    }

    /// **A block's status is the last one set and `clear` resets it**: the
    /// node reads it after each call, and a status left from the last block
    /// would idle a node over a block that sounds.
    #[test]
    fn the_status_is_set_per_block_and_clear_resets_it() {
        let mut out = ProcessOutput::default();
        assert_eq!(out.status(), BlockStatus::Continue);
        out.set_status(BlockStatus::Sleep);
        assert_eq!(out.status(), BlockStatus::Sleep);
        out.clear();
        assert_eq!(out.status(), BlockStatus::Continue);
    }
}
