//! [`AuProcessor`]: the realtime half of an initialized Audio Unit.
//!
//! It owns what only the render path touches: the renderer, the notify and the
//! MIDI-out registration (each freed after the unit is uninitialized), the
//! SysEx reassembly buffer, the transport the AU
//! pulls from, and a copy of the parameter ranges. The main thread's half,
//! [`AuController`](crate::AuController), holds the unit's loaded state; both
//! reach the one unit through AudioToolbox, which documents parameter access
//! as callable from any thread and serializes property access, and each holds
//! its own [`Unit`] handle so the instance outlives whichever drops last.

use std::sync::Arc;

use crossbeam_queue::ArrayQueue;
use tutti_au_ffi::{
    AuParameterListener, Element, EventAddress, EventList, Pushed, RenderNotify, Renderer, Scope,
    TransportState, Unit, Wire,
};
use tutti_buffers::{Float, InputOutput};
use tutti_graph_node::UmpAt;
use tutti_plugin_types::{
    MIDI_STACK_CAPACITY, ParamWriteError, Pieces, PlayheadWatch, PluginError, PluginIo,
    PluginResult, ProcessContext, ProcessOutput, Processor, Samples, TransportInfo, Window,
    WireMidi,
};
use tutti_rt::{ControlDrop, Counter, Reader, RtVec, counter};
use tutti_ump::{MessageType, SysexAssembler, SysexRef, Ump};
use tutti_units::{Losses, ParamId};

use crate::automation::SharedStage;
use crate::error::{AuError, Result};
use crate::midi_out::{self, AuMidiOutput, MidiOutSink};
use crate::ranges::RangeTable;
#[cfg(test)]
use tutti_plugin_types::fake::{at_frame, unit_value};

/// What an initialized unit holds beside its loaded state.
///
/// The one owner of what the unit may still call: its input callback (the
/// renderer), its notify and its MIDI-out state. Dropping it
/// uninitializes the unit first ([`Unit::uninitialize`], a no-op once
/// [`Loaded::deactivate`](tutti_plugin_types::Loaded::deactivate) has done
/// it), then drops those in order, so none is freed under a render. They leak,
/// with the unit still initialized, when the uninitialize is refused, when it
/// panics at the gate's wait ceiling ([`RenderGate::close`](tutti_rt::RenderGate::close):
/// a render stuck inside the unit), or when the thread is already unwinding:
/// a stuck render keeps reading valid memory.
///
/// The control-drop mark is checked first in the drop, before the wait.
pub(crate) struct Rendering {
    control: Option<ControlDrop<Rendering>>,
    pub(crate) unit: Unit,
    held: Option<Held>,
    /// The unit publishes MIDI output streams and refused the callback.
    pub(crate) midi_out_refusal: Option<String>,
}

/// What the unit may call while it is initialized, in drop order.
struct Held {
    /// The pre-render notify that schedules a block's automation at its frames
    /// ([`crate::automation`]); `None` when the unit refused it, and a block's
    /// points are then written at its head. Dropped before the renderer: it
    /// removes itself from the unit, which is uninitialized first.
    notify: Option<RenderNotify>,
    renderer: Renderer,
    /// The MIDI the unit generates while it renders, for a unit that publishes
    /// output streams: withdrawn after the unit is uninitialized, which frees
    /// its state.
    midi_out: Option<MidiOut>,
}

impl Rendering {
    pub(crate) fn new(
        unit: Unit,
        notify: Option<RenderNotify>,
        renderer: Renderer,
        midi_out: Option<MidiOut>,
        midi_out_refusal: Option<String>,
    ) -> Self {
        Self {
            control: Some(ControlDrop::new()),
            unit,
            held: Some(Held {
                notify,
                renderer,
                midi_out,
            }),
            midi_out_refusal,
        }
    }

    fn held(&self) -> &Held {
        self.held.as_ref().expect("held until drop")
    }

    fn held_mut(&mut self) -> &mut Held {
        self.held.as_mut().expect("held until drop")
    }

    pub(crate) fn renderer(&self) -> &Renderer {
        &self.held().renderer
    }

    pub(crate) fn renderer_mut(&mut self) -> &mut Renderer {
        &mut self.held_mut().renderer
    }

    pub(crate) fn notify(&self) -> Option<&RenderNotify> {
        self.held().notify.as_ref()
    }

    pub(crate) fn midi_out_mut(&mut self) -> Option<&mut MidiOut> {
        self.held_mut().midi_out.as_mut()
    }
}

impl Drop for Rendering {
    fn drop(&mut self) {
        // Field drops run after this body, so the mark is dropped by hand to
        // assert before the gate waits.
        let control = self.control.take();
        let held = self.held.take();
        if std::thread::panicking() {
            std::mem::forget(held);
            return;
        }
        // Teardown: the status has nowhere to go; a refusal leaves the unit
        // initialized, so what it may call leaks, as does a panic from the
        // mark or the gate's wait.
        let unit = &self.unit;
        let uninitialized = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(control);
            unit.uninitialize().is_ok()
        }));
        match (uninitialized, held) {
            (
                Ok(true),
                Some(Held {
                    notify,
                    renderer,
                    midi_out,
                }),
            ) => {
                drop(notify);
                drop(renderer);
                drop(midi_out);
            }
            (Err(panic), held) => {
                std::mem::forget(held);
                std::panic::resume_unwind(panic);
            }
            (Ok(_), held) => std::mem::forget(held),
        }
    }
}

/// What the unit's output callback pushes inside `AudioUnitRender` and the block
/// takes once the render returns: a bounded lock-free queue allocated at
/// activation, on the main thread, since the callback runs on the render thread
/// and holds no reference to the block's output. A block that emits more than
/// the queue holds drops the rest and counts it, and nothing grows.
pub(crate) struct MidiQueue {
    /// What the callback has pushed since the last block took it, in order.
    queue: Arc<ArrayQueue<WireMidi>>,
    /// Every event the callback dropped for want of room in `queue`, since
    /// activation. A read takes nothing from it.
    lost: Counter<Losses>,
    /// What `lost` held when the last block told its output.
    seen: Losses,
}

impl MidiQueue {
    /// A queue of the block's MIDI-out capacity, so a block loses events only
    /// when the unit emits more than [`MIDI_STACK_CAPACITY`] in it, and the
    /// callback's sink: pushes each event, or counts it when there is no room.
    /// The sink holds the counter's one writer.
    pub(crate) fn new() -> (Self, MidiOutSink) {
        let queue = Arc::new(ArrayQueue::new(MIDI_STACK_CAPACITY));
        let (mut writer, lost) = counter::<Losses>();
        let pushing = Arc::clone(&queue);
        let sink: MidiOutSink = Box::new(move |_stream, events| {
            for &event in events {
                if pushing.push(event).is_err() {
                    writer.add(Losses::lost(1));
                }
            }
        });
        (
            Self {
                queue,
                lost,
                seen: Losses::NONE,
            },
            sink,
        )
    }

    /// Moves what the callback queued into `out` in one pass, in order. What
    /// `out` has no room for, and what the queue had none for since the last
    /// block told, is counted once in `out`'s `midi_dropped`, which is how every
    /// Processor reports MIDI it lost.
    pub(crate) fn take_into(&mut self, out: &mut ProcessOutput) {
        out.emit_midi(std::iter::from_fn(|| self.queue.pop()));
        let told = self.lost.take_since(&mut self.seen).dropped();
        out.count_midi_dropped(usize::try_from(told).unwrap_or(usize::MAX));
    }

    /// Forgets what is queued. A loss is counted where it happens: the next
    /// block's [`take_into`](Self::take_into) tells it.
    pub(crate) fn clear(&mut self) {
        while self.queue.pop().is_some() {}
    }
}

/// The MIDI a unit emits during a render: its callback's registration and the
/// [`MidiQueue`] it fills.
pub(crate) struct MidiOut {
    /// Keeps the callback installed for the activation. Taken by `Drop`, which
    /// withdraws it.
    registration: Option<AuMidiOutput>,
    queue: MidiQueue,
    /// Packets for an output stream with no reader, as far as `ProcessOutput`
    /// has been told.
    unrouted_told: u64,
}

impl MidiOut {
    /// Installs the output callback on `unit` if it publishes MIDI output
    /// streams, and reads each stream through its own translator
    /// ([`tutti_au_ffi`]'s decoder). `Ok(None)` for a unit that publishes none
    /// (an AU that accepts the callback without publishing a stream is not a
    /// MIDI source). Main thread.
    ///
    /// # Errors
    /// The unit refused the callback: it then renders without MIDI output, and
    /// the activation records the refusal ([`AuProcessor::midi_out_refusal`]).
    pub(crate) fn install(unit: &Unit, panics: tutti_rt::PanicTally) -> Result<Option<Self>> {
        if midi_out::midi_output_info(unit).is_none_or(|info| info.stream_count() == 0) {
            return Ok(None);
        }
        let (queue, sink) = MidiQueue::new();
        let registration = midi_out::install(unit, sink, panics)?;
        Ok(Some(Self {
            registration: Some(registration),
            queue,
            unrouted_told: 0,
        }))
    }

    /// [`MidiQueue::take_into`], and the packets the unit delivered for a stream
    /// with no reader since the last block, which each count as lost MIDI (a
    /// packet holds at least one message: this is the least that was lost).
    fn take_into(&mut self, out: &mut ProcessOutput) {
        self.queue.take_into(out);
        let unrouted = self
            .registration
            .as_ref()
            .map_or(0, AuMidiOutput::unrouted_packets);
        let fresh = unrouted.saturating_sub(self.unrouted_told);
        out.count_midi_dropped(usize::try_from(fresh).unwrap_or(usize::MAX));
        self.unrouted_told = unrouted;
    }

    /// Forgets the streams' open SysEx and parameter runs, and what is queued.
    fn reset(&mut self) {
        if let Some(registration) = &self.registration {
            registration.reset();
        }
        self.queue.clear();
    }
}

impl Drop for MidiOut {
    /// Withdraws the registration ([`AuMidiOutput::withdraw`]).
    ///
    /// The withdrawal frees the callback's state when the unit is
    /// uninitialized, as it is after `deactivate`, and leaks it otherwise, as
    /// after a failed uninitialize.
    fn drop(&mut self) {
        if let Some(registration) = self.registration.take() {
            // Teardown: a refused withdrawal is dropped here, which leaks its
            // state on purpose (the unit may still call it).
            let _ = registration.withdraw();
        }
    }
}

/// The realtime half of an activation: it renders blocks and nothing else.
///
/// `Send` to move to the realtime thread (its renderer, unit handle and ranges
/// reader are each `Send` at their own definition), not `Sync`.
pub struct AuProcessor {
    // Boxed so a `Stuck` carrying the Processor stays small, and declared first
    // so the unit is uninitialized before anything else here is dropped.
    pub(crate) rendering: Box<Rendering>,
    unit: Unit,
    /// Reassembles the SysEx7 packets of a block into whole messages, in a
    /// buffer reserved at activation and never grown, so the audio thread does
    /// not allocate for a long message.
    sysex: SysexAssembler<Box<[u8]>>,
    ranges: Reader<RangeTable>,
    /// The transport the AU pulls from, `None` for a unit that refused the host
    /// callbacks: nothing reads what would be written.
    transport: Option<Arc<TransportState>>,
    /// Derives the "transport changed" flag the AU's transport callback reports
    /// from consecutive blocks' snapshots.
    playhead: PlayheadWatch,
    receives_midi: bool,
    /// The refused MIDI-output install has been counted in `midi_dropped`.
    refusal_counted: bool,
    /// The renderer's count of input pulls it refused, read once a block.
    refused_pulls: Counter<Losses>,
    /// What `refused_pulls` held when a block last took it.
    refused_pulls_seen: Losses,
    /// How `send_midi` delivers: UMP through `MusicDeviceMIDIEventList` for a
    /// unit that takes MIDI 2.0, legacy bytes for every other.
    midi: MidiDelivery,
    block_size: u32,
    /// The block's staged automation, which the render notify schedules.
    stage: SharedStage,
}

/// What `send_midi` delivers through: the protocol the unit takes, the list
/// built once per activation and the refusals counted.
struct MidiDelivery {
    wire: Option<Wire>,
    list: EventList,
    /// The SysEx messages the block's packets completed on the legacy path, each
    /// with the frame of its last packet, in order: `sent` of them have gone to
    /// the unit. Empty on a unit that is sent UMP. It holds `MIDI_STACK_CAPACITY`
    /// messages; one completed past that is counted in `sysex_refused`.
    sysex_done: Box<RtVec<(usize, SysexRef), MIDI_STACK_CAPACITY>>,
    /// How many of `sysex_done` have been handed to the unit: the cursor
    /// `send_sysex_through` reads from.
    sysex_sent: usize,
    /// SysEx messages completed with `sysex_done` already full: dropped whole,
    /// never sent.
    sysex_refused: u64,
    /// Messages the unit would have been sent that no render of their block
    /// reached (at or past its last frame, or after a failed render): never
    /// sent, counted once.
    unsent: u64,
    groups_dropped: u64,
    unsendable_dropped: u64,
    /// Calls the unit answered with a status (`MusicDeviceMIDIEvent`,
    /// `MusicDeviceMIDIEventList`, `MusicDeviceSysEx`): one per call, since
    /// activation.
    calls_refused: u64,
    /// What `groups_dropped`, `unsendable_dropped`, `calls_refused`, `unsent` and the
    /// SysEx drops had added up to as of the last block: a block reports what
    /// it added.
    told: u64,
}

/// Whether a packet has a Group and a musical meaning: System, channel voice,
/// SysEx7 and Data 128. Utility, Flex and Stream are not sent.
fn is_music(ev: &Ump) -> bool {
    matches!(
        ev.message_type(),
        MessageType::System
            | MessageType::Midi1ChannelVoice
            | MessageType::Sysex7
            | MessageType::Midi2ChannelVoice
            | MessageType::Data128
    )
}

/// Stages `events` (each a frame offset and its packet) into `list` and hands it
/// to `send` whenever it is full or cannot take the next packet (another
/// protocol, an earlier time), and once at the end. The list is empty on entry
/// and on return.
fn stage_ump(
    list: &mut EventList,
    events: impl Iterator<Item = (u32, Ump)>,
    mut send: impl FnMut(&EventList),
) {
    list.clear();
    for (offset, ev) in events {
        if !is_music(&ev) {
            continue;
        }
        let wire = Wire::of_message_type(ev.message_type());
        if list.push(wire, offset, ev.words()) == Pushed::Refused {
            send(list);
            list.clear();
            // An empty list takes any one packet.
            let _ = list.push(wire, offset, ev.words());
        }
    }
    if !list.is_empty() {
        send(list);
    }
    list.clear();
}

/// Words of the event list reserved at activation: a few hundred packets, and a
/// block with more is sent as several lists.
const EVENT_LIST_WORDS: usize = 1024;

impl MidiDelivery {
    fn new(wire: Option<Wire>) -> Self {
        Self {
            wire,
            // Reserved only for a unit that is sent one.
            list: EventList::with_capacity(if wire == Some(Wire::Midi2) {
                EVENT_LIST_WORDS
            } else {
                0
            }),
            sysex_done: RtVec::boxed(),
            sysex_sent: 0,
            sysex_refused: 0,
            unsent: 0,
            groups_dropped: 0,
            unsendable_dropped: 0,
            calls_refused: 0,
            told: 0,
        }
    }
}

/// Writes `value` (plain units) to `id` now, telling every listener but the
/// host's own.
pub(crate) fn write_now(
    listener: &Option<Arc<AuParameterListener>>,
    unit: &Unit,
    id: u32,
    value: f32,
) -> tutti_au_ffi::Result<()> {
    match listener {
        Some(listener) => listener.set_parameter(id, EventAddress::GLOBAL, value, 0),
        None => crate::listener::set_parameter_notifying(unit, id, EventAddress::GLOBAL, value, 0),
    }
}

/// Tells every listener but the host's own that `id` changed, writing nothing.
pub(crate) fn notify_now(
    listener: &Option<Arc<AuParameterListener>>,
    unit: &Unit,
    id: u32,
) -> tutti_au_ffi::Result<()> {
    match listener {
        Some(listener) => listener.notify_parameter(id, EventAddress::GLOBAL),
        None => crate::listener::notify_parameter(unit, id, EventAddress::GLOBAL),
    }
}

impl std::fmt::Debug for AuProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuProcessor")
            .field("block_size", &self.block_size)
            .finish_non_exhaustive()
    }
}

/// What activation hands [`AuProcessor::new`].
pub(crate) struct ProcessorParts {
    pub(crate) rendering: Box<Rendering>,
    pub(crate) unit: Unit,
    pub(crate) sysex: SysexAssembler<Box<[u8]>>,
    pub(crate) ranges: Reader<RangeTable>,
    pub(crate) transport: Option<Arc<TransportState>>,
    pub(crate) receives_midi: bool,
    pub(crate) midi_protocol: Option<Wire>,
    pub(crate) block_size: u32,
    pub(crate) stage: SharedStage,
}

impl AuProcessor {
    pub(crate) fn new(parts: ProcessorParts) -> Self {
        let ProcessorParts {
            rendering,
            unit,
            sysex,
            ranges,
            transport,
            receives_midi,
            midi_protocol,
            block_size,
            stage,
        } = parts;
        Self {
            refused_pulls: rendering.renderer().refused_pulls(),
            refused_pulls_seen: Losses::NONE,
            rendering,
            unit,
            sysex,
            ranges,
            transport,
            playhead: PlayheadWatch::new(),
            receives_midi,
            refusal_counted: false,
            midi: MidiDelivery::new(midi_protocol),
            block_size,
            stage,
        }
    }

    /// Why the unit refused the MIDI-output callback at activation, with the
    /// AU's status: it publishes output streams, and its MIDI is lost. The
    /// refusal is counted once, in the first block's `midi_dropped`.
    #[must_use]
    pub fn midi_out_refusal(&self) -> Option<&str> {
        self.rendering.midi_out_refusal.as_deref()
    }

    /// Whether this Processor and `unit` are of one activation.
    pub(crate) fn is_of(&self, unit: &Unit) -> bool {
        self.unit.same_unit(unit)
    }

    /// Test-only: how many times the input render callback has been installed
    /// on this activation.
    #[cfg(feature = "testing")]
    pub fn input_callback_installs(&self) -> u32 {
        self.rendering.renderer().input_callback_installs()
    }

    /// Clears the AU's internal audio state (reverb tails, delay lines, filter
    /// memory) without disturbing its parameters.
    ///
    /// A host must call this on every discontinuity in the timeline, and the
    /// symptom of not calling it is stale audio arriving where none belongs:
    /// jumping from bar 60 to bar 1 smears the reverb tail of bar 60 across the
    /// downbeat. Parameters are deliberately untouched.
    ///
    /// # The render clock restarts too
    ///
    /// `AudioUnitReset` flushes the AU's signal history; the render cursor this
    /// host stamps each block's `mSampleTime` from is *this crate's* state, and
    /// AudioToolbox has no idea it exists. Leaving it running after a flush hands
    /// the AU a timestamp saying the block after a locate follows contiguously
    /// from the block before it, the opposite of what the flush announced. Only
    /// on success: a refused flush leaves the AU holding the history it had, so
    /// restarting the clock beside it would describe neither state. The push
    /// path's cursor is a separate object the host owns
    /// ([`PushScratch::reset_position`](crate::offline::PushScratch::reset_position)).
    ///
    /// A SysEx open across the reset is dropped, as in every format.
    ///
    /// # Errors
    /// [`AuError::OsStatus`] with the AU's own status. Propagated rather than
    /// absorbed: a host that jumps the playhead and silently fails to flush
    /// produces audible garbage on the next block.
    pub fn flush(&mut self) -> Result<()> {
        // Global scope / element 0 is the documented address for a whole-unit
        // reset; per-bus reset is not a thing AUv2 offers.
        self.unit.reset(Scope::GLOBAL, Element::ZERO)?;
        self.rendering.renderer_mut().reset_position();
        self.sysex.reset();
        // A new timeline breaks the previous block's prediction of the playhead.
        self.playhead.reset();
        Ok(())
    }

    /// Delivers a block of UMP MIDI events to an instrument / music-effect AU,
    /// by the protocol the unit takes ([`midi_protocol`](Self::midi_protocol)).
    ///
    /// # A unit that takes MIDI 2.0: the packets as they are
    ///
    /// Every packet of a channel voice, System, SysEx7 or Data 128 message goes
    /// to `MusicDeviceMIDIEventList` unchanged, its Group in its first word,
    /// stamped with its frame offset (the list's base offset is 0, so a
    /// packet's timestamp is its offset: `MusicDevice.h`). A SysEx needs no
    /// reassembly and no longer lands ahead of the notes that precede it. A list
    /// holds one protocol, so a run of MIDI 1.0 channel voice packets and a run
    /// of MIDI 2.0 ones go as separate calls in order, and a list is sent when
    /// it is full or its time would run back. The list is built in a buffer
    /// reserved at activation. Utility (JR included), Flex Data and UMP Stream
    /// messages are the endpoint's, not music, and are not sent. What the unit
    /// does with a Group is the unit's: AUv2 has no cable or port to route one
    /// by, so tutti sends the Group it was given and does not drop another.
    ///
    /// # Every other unit: legacy MIDI 1.0 bytes
    ///
    /// A unit that reports MIDI 1.0, or does not say (macOS before 12), is sent
    /// `MusicDeviceMIDIEvent` calls, as before: the framework would narrow a
    /// UMP list to the same bytes, and the narrowing here is tutti's own
    /// (`midi1`: a Note On never at velocity 0, a banked Program Change as CC 0,
    /// CC 32, then the program), SysEx7 is reassembled once for
    /// `MusicDeviceSysEx`, and the path works on every macOS. A MIDI 1.0 call
    /// has no Group, so only Group 0's channels are played: a channel voice
    /// message of another Group is dropped and counted
    /// ([`groups_dropped`](Self::groups_dropped)), never heard on Group 0's
    /// channels (M2-104 section 2.1.2), as VST2 does. A message with no MIDI 1.0
    /// form (per-note controllers, per-note management) is dropped and counted
    /// ([`unsendable_dropped`](Self::unsendable_dropped)). SysEx goes through
    /// `MusicDeviceSysEx` once reassembled in the pre-sized buffer; a message
    /// past its capacity is dropped whole and counted
    /// ([`sysex_dropped`](Self::sysex_dropped)). A run left open at the end of a
    /// block continues in the next. `MusicDeviceSysEx` has no frame argument
    /// (`notes.au#3`), so a message is sent between two renders: [`render`](Self::render)
    /// cuts the block at the frame the message completes at and sends it before
    /// the stretch that starts there is rendered, ahead of that stretch's events.
    /// This entry, which renders nothing, sends a block's messages ahead of its
    /// channel voice events.
    pub fn send_midi(&mut self, events: &[UmpAt]) {
        self.assemble_sysex(events);
        self.send_sysex_through(usize::MAX);
        let mut rest = events;
        self.send_due(&mut rest, Window::default());
    }

    /// The protocol the unit asked for, read at activation: `Some(Midi2)` takes
    /// UMP, anything else the legacy calls.
    pub fn midi_protocol(&self) -> Option<Wire> {
        self.midi.wire
    }

    /// Starts a block's legacy SysEx: reassembles the block's SysEx7 packets and
    /// notes the frame each message completes at. A unit that takes UMP is sent
    /// the packets as they are, and has none.
    fn assemble_sysex(&mut self, events: &[UmpAt]) {
        use tutti_ump::{Message, SysexStep};

        self.midi.sysex_done.clear();
        self.midi.sysex_sent = 0;
        if self.midi.wire == Some(Wire::Midi2) {
            return;
        }
        self.sysex.begin_block();
        for &(at, ev) in events {
            if matches!(ev.decode(), Ok(Message::Midi1(..) | Message::Midi2(..))) {
                continue;
            }
            // System, stream and utility messages have no AUv2 delivery; the
            // assembler passes them by.
            if let SysexStep::Complete(message) = self.sysex.push(ev) {
                // A message past the list's room is dropped whole and counted.
                if !self.midi.sysex_done.push((at.index(), message)) {
                    self.midi.sysex_refused += 1;
                }
            }
        }
    }

    /// Counts, once, the messages of `events` whose frame is in `span`, and the
    /// SysEx messages not yet sent that complete there, which the unit would
    /// have been sent and no render will reach: every music packet for a unit
    /// that takes UMP, the channel voice messages on the legacy path.
    fn count_unsent(&mut self, events: &[UmpAt], span: std::ops::Range<usize>) {
        use tutti_ump::Message;

        let sent_kind = |ev: &Ump| {
            if self.midi.wire == Some(Wire::Midi2) {
                is_music(ev)
            } else {
                matches!(ev.decode(), Ok(Message::Midi1(..) | Message::Midi2(..)))
            }
        };
        let sysex = self.midi.sysex_done.as_slice()[self.midi.sysex_sent..]
            .iter()
            .filter(|&&(frame, _)| span.contains(&frame))
            .count();
        let channel = events
            .iter()
            .filter(|(at, ev)| span.contains(&at.index()) && sent_kind(ev))
            .count();
        self.midi.unsent += (sysex + channel) as u64;
    }

    /// The end of the stretch that starts at frame `from` and may run to `end`:
    /// the frame of the next SysEx message to complete past `from` on the legacy
    /// path, which has no frame to send it at, else `end`. Greater than `from`.
    fn next_cut(&self, from: usize, end: usize) -> usize {
        self.midi.sysex_done.as_slice()[self.midi.sysex_sent..]
            .iter()
            .map(|&(frame, _)| frame)
            .find(|&frame| frame > from)
            .map_or(end, |frame| frame.min(end))
    }

    /// Delivers what is due in the stretch `from..to` of the block to the unit:
    /// the SysEx messages that completed at or before `from` and are not yet
    /// sent, then the events of `events` before frame `to`, each at its frame
    /// counted from the window's start. `events` is left holding the rest.
    fn send_due(&mut self, events: &mut &[UmpAt], window: Window) {
        let from = window.start.get();
        let to = from.saturating_add(window.len.get());
        self.send_sysex_through(from);
        let due = events.iter().take_while(|(at, _)| at.index() < to).count();
        let (now, later) = events.split_at(due);
        *events = later;
        match self.midi.wire {
            Some(Wire::Midi2) => self.send_ump(now, window),
            _ => self.send_legacy(now, window),
        }
    }

    fn send_ump(&mut self, events: &[UmpAt], window: Window) {
        let unit = &self.unit;
        let refused = &mut self.midi.calls_refused;
        let packets = events
            .iter()
            .filter_map(|&(at, ev)| Some((window.offset(at)?.get(), ev)));
        stage_ump(&mut self.midi.list, packets, |list| {
            // The unit's status has nowhere to go on the audio thread: the call
            // is counted, and its block reports it as a refused input.
            if unit.midi_event_list(list).is_err() {
                *refused += 1;
            }
        });
    }

    /// Sends the channel voice messages of `events` as MIDI 1.0 calls, each at
    /// its frame counted from the window's start.
    fn send_legacy(&mut self, events: &[UmpAt], window: Window) {
        use tutti_midi_protocol::midi1;
        use tutti_ump::Message;

        let unit = &self.unit;
        for &(at, ev) in events {
            let Some(frame) = window.offset(at) else {
                continue;
            };
            if let Ok(message @ (Message::Midi1(address, _) | Message::Midi2(address, _))) =
                ev.decode()
            {
                if address.group.get() != 0 {
                    self.midi.groups_dropped += 1;
                    continue;
                }
                let mut sent = false;
                for bytes in midi1(message) {
                    sent = true;
                    let [status, d1, d2] = bytes.padded();
                    if unit.midi_event(status, d1, d2, frame.get()).is_err() {
                        self.midi.calls_refused += 1;
                    }
                }
                if !sent {
                    self.midi.unsendable_dropped += 1;
                }
            }
        }
    }

    /// Sends each completed SysEx message at or before frame `frame` that is
    /// not yet sent, in order.
    fn send_sysex_through(&mut self, frame: usize) {
        while let Some(&(at, message)) = self.midi.sysex_done.as_slice().get(self.midi.sysex_sent) {
            if at > frame {
                break;
            }
            self.midi.sysex_sent += 1;
            self.send_sysex(message);
        }
    }

    fn send_sysex(&mut self, message: SysexRef) {
        // `MusicDeviceSysEx` takes the complete message, `0xF0` and `0xF7`
        // included (`MusicDevice.h`).
        if self
            .unit
            .sysex(self.sysex.message(message).bytes())
            .is_err()
        {
            self.midi.calls_refused += 1;
        }
    }

    /// Channel voice messages dropped since activation because they were of a
    /// Group other than 0 on the legacy path (see [`send_midi`](Self::send_midi)).
    /// Zero on a unit that takes MIDI 2.0, which is sent the Group.
    pub fn groups_dropped(&self) -> u64 {
        self.midi.groups_dropped
    }

    /// Channel voice messages dropped since activation because MIDI 1.0 has no
    /// form for them (per-note controllers, per-note management) on the legacy
    /// path. Zero on a unit that takes MIDI 2.0.
    pub fn unsendable_dropped(&self) -> u64 {
        self.midi.unsendable_dropped
    }

    /// How many SysEx messages were dropped whole for want of room (in the
    /// assembler or in a block's list of completed messages), or because the
    /// packets that completed them never arrived.
    pub fn sysex_dropped(&self) -> u64 {
        self.sysex.dropped() + self.midi.sysex_refused
    }

    /// Renders `io.frames()` through the AU: the input planes staged into the
    /// render scratch, the output planes filled from it.
    ///
    /// The AU renders in f32 either way: a 64-bit block takes a narrowing and
    /// widening round trip through the one scratch, which is already owned, so
    /// the round trip costs no allocation.
    ///
    /// # Errors
    /// [`AuError::BlockTooLarge`] if the block exceeds the configured block
    /// size, or [`AuError::RenderFailed`] if `AudioUnitRender` fails.
    pub fn render_planes<S: Float>(&mut self, io: &mut InputOutput<'_, S>) -> Result<()> {
        let window = Window {
            start: Samples::ZERO,
            len: io.frames(),
        };
        self.render_window(io, window)
    }

    /// Renders `window`'s frames of the block: its input planes staged into the
    /// render scratch, its output planes filled from it. A block too long for a
    /// `u32` saturates, which no block size admits: it is refused like any other
    /// oversize block, before anything is staged.
    fn render_window<S: Float>(
        &mut self,
        io: &mut InputOutput<'_, S>,
        window: Window,
    ) -> Result<()> {
        let frames = u32::try_from(window.len.get()).unwrap_or(u32::MAX);
        self.check_block(frames)?;
        // A direction with no channels has no frames to cut.
        let frames_of = |channels: usize| {
            if channels == 0 {
                Samples::ZERO..Samples::ZERO
            } else {
                window.start..window.start + window.len
            }
        };
        let (input, mut output) = io.split();
        self.rendering
            .renderer_mut()
            .stage_input(input.slice(frames_of(input.channels())));
        self.render_frames(frames)?;
        let mut part = output.slice_mut(frames_of(output.channels()));
        self.rendering.renderer_mut().emit_output(&mut part);
        Ok(())
    }

    /// Refuses a block longer than the block size the buffers were sized for.
    fn check_block(&self, num_frames: u32) -> Result<()> {
        if num_frames > self.block_size {
            return Err(AuError::BlockTooLarge {
                frames: num_frames,
                max: self.block_size,
            });
        }
        Ok(())
    }

    /// The width-agnostic half of a render: bounds-check and `AudioUnitRender`.
    /// The unit's `OutputIsSilence` flag is not read: the buffer is emitted
    /// whatever it says. Allocation-free on the success path.
    fn render_frames(&mut self, num_frames: u32) -> Result<()> {
        self.check_block(num_frames)?;
        // The render callback is installed ONCE at activation off the renderer's
        // stable heap scratch, deliberately NOT here: re-installing per block is
        // an `AudioUnitSetProperty` on the render thread every call. On failure
        // a failed render carries only its status: the unit's
        // last render error is a property read, left to the control side
        // (`Unit::last_render_error`).
        self.rendering.renderer_mut().render(num_frames)?;
        Ok(())
    }

    /// Publishes the transport of one render (`frames` long) for the AU to pull
    /// during it: the snapshot, whether it is a start/stop/locate since the last
    /// render, and the frames to the next whole beat. Allocation-free and lock-free. The
    /// distance to the next beat is stored before the snapshot, whose publication
    /// is what makes the callbacks start answering.
    fn publish_transport(&mut self, transport: &TransportInfo, frames: usize) {
        let Some(state) = &self.transport else {
            return;
        };
        let frames = u32::try_from(frames).unwrap_or(u32::MAX);
        let changed = self.playhead.observe(transport, frames);
        state.set_samples_to_next_beat(transport.samples_to_next_beat().unwrap_or(0));
        state.set_transport(transport, changed);
    }

    /// A block with no transport: the AU's callbacks answer "cannot provide"
    /// until the next block that has one, which is then a start.
    fn withdraw_transport(&mut self) {
        self.playhead.reset();
        if let Some(state) = &self.transport {
            state.withdraw();
        }
    }

    /// Renders `window`'s frames of the block, which `transport` (when there is
    /// one) holds from the window's first frame: one render, or several where a
    /// SysEx message completes inside it. Each render is told the transport
    /// advanced to its first frame, sent the events of its frames (`events` is
    /// left holding the rest) and armed with its window for the automation.
    fn render_piece<S: Float>(
        &mut self,
        io: &mut InputOutput<'_, S>,
        window: Window,
        transport: Option<&TransportInfo>,
        events: &mut &[UmpAt],
    ) -> Result<()> {
        let start = window.start.get();
        let end = start + window.len.get();
        let mut next = start;
        // A window with no frames is still rendered once.
        loop {
            let cut = self.next_cut(next, end);
            if let Some(transport) = transport {
                let at = stretch_transport(transport, start, next);
                self.publish_transport(&at, cut - next);
            }
            let part = Window {
                start: Samples::new(next),
                len: Samples::new(cut - next),
            };
            self.send_due(events, part);
            self.stage.borrow_mut().arm(part);
            self.render_window(io, part)?;
            next = cut;
            if next >= end {
                return Ok(());
            }
        }
    }

    /// One block, with the buffers, the context and the output taken apart.
    /// [`Processor::process`] is this with a [`PluginIo`]; a caller whose channel
    /// tables have distinct lifetimes, as an `InputOutput` allows, calls this one.
    ///
    /// # Errors
    /// [`PluginError::Block`] when the AU failed the block.
    pub fn render<S: Float>(
        &mut self,
        buffer: &mut InputOutput<'_, S>,
        ctx: &ProcessContext<'_>,
        out: &mut ProcessOutput,
    ) -> PluginResult<()> {
        // The whole block is checked once, before anything is published, sent or
        // armed: a block cut into stretches that each fit is still refused.
        if let Err(e) = self.check_block(u32::try_from(buffer.frames().get()).unwrap_or(u32::MAX)) {
            // Nothing is staged or sent: every queue and message the block
            // carried is counted refused.
            out.count_params_refused(ctx.param_changes.map_or(0, |changes| changes.queues.len()));
            if self.receives_midi {
                out.count_input_refused(ctx.midi_events.len());
            }
            return Err(PluginError::Block(block_reason(&e)));
        }
        // Automation arrives normalized `0..=1`, but the AU takes NATIVE PLAIN
        // UNITS. Writing the normalized value straight through set Apple
        // AUDelay's Lowpass Cutoff (declared `[10, 22050]` Hz) to 1 Hz at full
        // scale. Denormalize against the range the AU itself declared; a
        // parameter missing from the table is skipped rather than written
        // blind: a guessed range would be the same class of bug.
        //
        // Each point is staged as an immediate event at its offset, and the
        // render notify schedules them from inside `AudioUnitRender`, the one
        // place `AudioUnitScheduleParameters` is valid. A parameter the AU
        // flagged `NonRealTime` is not written here at all: its latest value
        // goes to the control side, which applies it between blocks.
        self.stage.borrow_mut().begin_block();
        if let Some(changes) = ctx.param_changes {
            let table = self.ranges.lend();
            let scheduled = self.rendering.notify().is_some();
            for queue in &changes.queues {
                let id = queue.param_id.get();
                // One policy on every route: a parameter the AU does not declare,
                // or declares read-only (`kAudioUnitParameterFlag_IsWritable`
                // clear), is never written. Its queue is counted refused in
                // `out`, not applied.
                if ParamWriteError::check(ParamId::new(id), table.access(id)).is_err() {
                    out.count_params_refused(1);
                    continue;
                }
                let (Some(bounds), Some(slot), Some(last)) =
                    (table.bounds(id), table.slot(id), queue.points.last())
                else {
                    continue;
                };
                let plain = bounds.word(last.value);
                table.marks().record(slot, last.value);
                if table.is_non_realtime(id) {
                    // The latest value, marked for the tick: a parameter moved
                    // in many blocks is written once, and nothing is dropped.
                    table.marks().defer(slot, plain);
                } else if !(scheduled && self.stage.borrow_mut().stage(queue, bounds)) {
                    // No notify, or no room left in the stage: the block's last
                    // point at its head, as a host that cannot place points.
                    // `AudioUnitSetParameter` applies it without notifying
                    // anyone; the control tick tells the listeners.
                    // A status the unit answers is a refused write, counted.
                    if crate::parameters::set(&self.unit, id, plain).is_err() {
                        out.count_params_refused(1);
                    }
                    table.marks().tell(slot);
                }
            }
        }

        // The block is rendered once per stretch over which the AU is told one
        // transport, and each stretch again where a SysEx message completes (the
        // legacy path has no frame to send it at). Each render is sent its own
        // MIDI, rebased to its first frame, and scheduled its own automation.
        // A block with no transport withdraws the last one.
        let midi = if self.receives_midi {
            ctx.midi_events
        } else {
            &[]
        };
        self.assemble_sysex(midi);
        let frames = buffer.frames().get();
        self.count_unsent(midi, frames..usize::MAX);
        let mut events = midi;
        let rendered = match ctx.transport {
            Some(head) if frames > 0 => {
                let mut rendered = Ok(());
                for piece in Pieces::new(buffer.frames(), head, ctx.transport_changes) {
                    rendered = self.render_piece(
                        &mut *buffer,
                        piece.window,
                        Some(piece.transport),
                        &mut events,
                    );
                    if rendered.is_err() {
                        break;
                    }
                }
                rendered
            }
            // No transport withdraws the last one; an empty block is rendered once.
            transport => {
                if transport.is_none() {
                    self.withdraw_transport();
                }
                let window = Window {
                    start: Samples::ZERO,
                    len: buffer.frames(),
                };
                self.render_piece(&mut *buffer, window, transport, &mut events)
            }
        };
        if rendered.is_err() {
            // The stretches after the failed one are never rendered: what they
            // would have been sent is counted, and no window stays armed.
            self.count_unsent(events, 0..frames);
            self.stage.borrow_mut().disarm();
        }
        // What the host dropped or the unit refused of the input since the last
        // block (a Group the legacy path cannot send, a message MIDI 1.0 has no
        // form for, a SysEx dropped whole, a call answered with a status).
        let lost = self.midi.groups_dropped
            + self.midi.unsendable_dropped
            + self.midi.calls_refused
            + self.midi.unsent
            + self.sysex_dropped();
        out.count_input_refused(
            usize::try_from(lost.saturating_sub(self.midi.told)).unwrap_or(usize::MAX),
        );
        self.midi.told = lost;

        // The scheduled events do not reach the unit's listeners (the plugin's
        // editor among them): only `AUParameterSet` and
        // `AUParameterListenerNotify` do (`AudioUnitUtilities.h`), and both
        // may take locks and dispatch to other queues, so neither is real-time
        // safe and neither runs here. Each staged parameter is marked in the
        // table's `Marks`, and `AuController::apply_deferred` (the tick)
        // notifies the listeners then. It notifies and writes nothing, since a
        // later block may have moved the parameter on and a write of this
        // block's end would undo it; the listeners read the unit's value.
        // Only staged parameters are here: a `NonRealTime` one was marked for a
        // write above (made on the tick), and one set at the head (no notify,
        // or no room) was marked there, so no parameter is told twice for a
        // block. The table is lent again rather than held across the render.
        let stage = self.stage.borrow();
        if !stage.ends().is_empty() {
            let table = self.ranges.lend();
            for &(id, _) in stage.ends() {
                if let Some(slot) = table.slot(id) {
                    table.marks().tell(slot);
                }
            }
        }
        drop(stage);
        // The MIDI the unit generated while it rendered, taken even from a block
        // that failed: what it emitted before the failure happened. AUv2 reports
        // no parameter or note-expression output through this path.
        if let Some(midi_out) = self.rendering.midi_out_mut() {
            midi_out.take_into(out);
        }
        // The input pulls the unit made that the renderer refused.
        let pulls = self.refused_pulls.take_since(&mut self.refused_pulls_seen);
        out.count_input_pulls_refused(usize::try_from(pulls.dropped()).unwrap_or(usize::MAX));
        if self.rendering.midi_out_refusal.is_some() && !self.refusal_counted {
            // A load-time fact with no event to carry it: counted once.
            out.count_midi_dropped(1);
            self.refusal_counted = true;
        }
        rendered.map_err(|e| PluginError::Block(block_reason(&e)))
    }
}

/// The transport a stretch starting at block frame `stretch` is told, within a
/// piece that starts at `piece` and holds `transport` there: the piece's own for
/// its first stretch, advanced to the stretch's first frame for a later one.
fn stretch_transport(transport: &TransportInfo, piece: usize, stretch: usize) -> TransportInfo {
    transport.advanced(Samples::new(stretch - piece))
}

/// Why a block failed, as a constant: the audio thread builds this for every
/// errored block, so it must not allocate (`AuError`'s own text is formatted).
fn block_reason(error: &AuError) -> &'static str {
    match error {
        AuError::BlockTooLarge { .. } => "the block is longer than the activated block size",
        AuError::RenderFailed { code, .. }
            if *code == coreaudio_sys::kAudioUnitErr_Uninitialized =>
        {
            "the unit is no longer initialized"
        }
        AuError::RenderFailed { .. } => "AudioUnitRender failed",
        _ => "the unit failed the block",
    }
}

impl Processor for AuProcessor {
    /// Takes the node's own intake: events are sent on in lists of its own, as many as a block needs.
    fn event_input(&self) -> std::num::NonZeroU32 {
        tutti_plugin_types::MIDI_STACK_BOUND
    }

    fn process<S: Float>(&mut self, io: &mut PluginIo<'_, S>) -> PluginResult<()> {
        let PluginIo { buffer, ctx, out } = io;
        self.render(buffer, ctx, out)
    }

    /// A direct `AudioUnitSetParameter` of each parameter's last value, between
    /// blocks, under the one write policy every route takes: a parameter the
    /// unit does not declare or declares read-only is skipped, and the flush
    /// answers an error.
    fn flush_parameters(
        &mut self,
        changes: &tutti_plugin_types::ParameterChanges,
    ) -> PluginResult<tutti_plugin_types::Flushed> {
        let table = self.ranges.lend();
        let mut refused = false;
        for queue in &changes.queues {
            let id = queue.param_id.get();
            if ParamWriteError::check(ParamId::new(id), table.access(id)).is_err() {
                refused = true;
                continue;
            }
            let (Some(bounds), Some(slot), Some(last)) =
                (table.bounds(id), table.slot(id), queue.points.last())
            else {
                continue;
            };
            let plain = bounds.word(last.value);
            table.marks().record(slot, last.value);
            if table.is_non_realtime(id) {
                table.marks().defer(slot, plain);
            } else {
                // A status the unit answers is a refused write, as a
                // parameter it does not declare is: the flush answers an error.
                refused |= crate::parameters::set(&self.unit, id, plain).is_err();
                table.marks().tell(slot);
            }
        }
        if refused {
            Err(PluginError::Block("the unit refused a parameter write"))
        } else {
            Ok(tutti_plugin_types::Flushed::Applied)
        }
    }

    /// Nothing to end: AudioUnitRender has no processing state to stop, and the
    /// next block renders as it would have.
    fn stop(&mut self) {}

    fn reset(&mut self) {
        // A refusal leaves the AU holding the history it had and the cursor
        // where it was (see `flush`); `Processor::reset` has nowhere to put it.
        let _ = self.flush();
        if let Some(midi_out) = self.rendering.midi_out_mut() {
            midi_out.reset();
        }
        // The unit starts over from its own state: no value it reports is a host write.
        self.ranges.lend().marks().clear_written();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{ComponentKey, find_component};
    use crate::instance::AuLoaded;
    use tutti_buffers::{InputOutput, Planes, PlanesMut};
    use tutti_plugin_types::{Loaded, MaxBlock, ParameterChanges, Prepare, SampleRate};
    use tutti_units::ParamId;

    fn delay() -> (AuProcessor, crate::controller::AuController) {
        let desc = ComponentKey::new(
            coreaudio_sys::kAudioUnitType_Effect,
            u32::from_be_bytes(*b"dely"),
            u32::from_be_bytes(*b"appl"),
        )
        .expect("an exact key");
        let comp = find_component(desc).expect("AUDelay ships with macOS");
        let au = AuLoaded::new(
            comp,
            SampleRate::SR_48K,
            512,
            &tutti_fixtures::detached_work(),
        )
        .unwrap();
        let prepare = Prepare::new(
            SampleRate::SR_48K,
            MaxBlock::of(tutti_units::Samples::new(512)),
        );
        au.activate(tutti_fixtures::main_thread(), prepare)
            .map(|activation| (activation.processor, activation.controller))
            .unwrap_or_else(|e| panic!("AUDelay activates: {}", e.reason))
    }

    /// **Automation for a parameter the AU does not declare is counted, not
    /// applied**: two points for an id AUDelay lacks leave the unit's stage
    /// empty and read as one refused write in the block's output, one per queue;
    /// a declared parameter's point beside them is staged as usual.
    #[test]
    fn automation_for_an_undeclared_parameter_is_counted_not_written() {
        let (mut processor, _controller) = delay();
        let mut changes = ParameterChanges::reserved(2, 4);
        assert!(changes.add_change(ParamId::new(9_999), at_frame(3), unit_value(0.25)));
        assert!(changes.add_change(ParamId::new(9_999), at_frame(25), unit_value(0.75)));
        assert!(changes.add_change(ParamId::new(0), at_frame(3), unit_value(0.5)));
        let ctx = ProcessContext::new().params(&changes);

        let input = vec![vec![0.0f32; 64]; 2];
        let mut output = vec![vec![0.0f32; 64]; 2];
        let inputs: Vec<&[f32]> = input.iter().map(|v| v.as_slice()).collect();
        let mut outputs: Vec<&mut [f32]> = output.iter_mut().map(|v| v.as_mut_slice()).collect();
        let mut out = ProcessOutput::default();
        let mut buffer = InputOutput::new(
            tutti_plugin_types::Samples::new(inputs[0].len()),
            Planes::new(&inputs).expect("two planes"),
            PlanesMut::new(&mut outputs).expect("two planes"),
        )
        .expect("equal lengths");
        processor.render(&mut buffer, &ctx, &mut out).unwrap();

        assert_eq!(
            out.params_refused(),
            1,
            "the one queue of the undeclared id"
        );
        assert_eq!(
            processor.stage.borrow().ends().len(),
            1,
            "only the declared parameter was staged"
        );
    }

    /// A block's automation points are staged and then handed to the unit from
    /// its pre-render notify: after the render nothing is left staged, though
    /// both points were (the stage's ends say so). A host that wrote the last
    /// point at the head would stage nothing, and one whose notify did not run
    /// would leave both events behind (`AUComponent.h`: the events are
    /// "scheduled as a part of the pre-render notification callback").
    #[test]
    fn the_block_points_are_scheduled_by_the_pre_render_notify() {
        let (mut processor, _controller) = delay();
        let mut changes = ParameterChanges::reserved(1, 4);
        assert!(changes.add_change(ParamId::new(0), at_frame(3), unit_value(0.25)));
        assert!(changes.add_change(ParamId::new(0), at_frame(25), unit_value(0.75)));
        let ctx = ProcessContext::new().params(&changes);

        let input = vec![vec![0.0f32; 64]; 2];
        let mut output = vec![vec![0.0f32; 64]; 2];
        let inputs: Vec<&[f32]> = input.iter().map(|v| v.as_slice()).collect();
        let mut outputs: Vec<&mut [f32]> = output.iter_mut().map(|v| v.as_mut_slice()).collect();
        let mut out = ProcessOutput::default();
        let mut buffer = InputOutput::new(
            tutti_plugin_types::Samples::new(inputs[0].len()),
            Planes::new(&inputs).expect("two planes"),
            PlanesMut::new(&mut outputs).expect("two planes"),
        )
        .expect("equal lengths");
        processor.render(&mut buffer, &ctx, &mut out).unwrap();

        let stage = processor.stage.borrow();
        assert_eq!(
            stage.ends(),
            [(0, 75.0)],
            "the parameter was staged, ending on the last point's plain value"
        );
        assert_eq!(stage.pending(), 0, "the notify handed the events over");
        let notify = processor.rendering.notify().expect("AUDelay takes it");
        assert_eq!(notify.deliveries(), 2, "one pre and one post per render");
    }

    /// Renders `frames` frames of silence through `processor` as a stereo block
    /// and returns what the block reported.
    fn render_silence(
        processor: &mut AuProcessor,
        ctx: &ProcessContext<'_>,
        frames: usize,
    ) -> ProcessOutput {
        let (rendered, out) = try_render_silence(processor, ctx, frames);
        rendered.unwrap();
        out
    }

    /// A SysEx7 message of two data bytes in one packet, completing at `frame`.
    fn sysex_at(frame: usize) -> UmpAt {
        (at_frame(frame), tutti_ump::Ump([0x3002_0102, 0, 0, 0]))
    }

    /// A MIDI 1.0 note on (Group 0, channel 0, key 60) at `frame`.
    fn note_at(frame: usize) -> UmpAt {
        (at_frame(frame), tutti_ump::Ump([0x2090_3C40, 0, 0, 0]))
    }

    /// AUDelay is an effect: `MusicDeviceSysEx` and `MusicDeviceMIDIEvent` answer
    /// it with a status, which the host counts per call in `calls_refused`. That
    /// count is what a test reads of the unit's side: one refusal per call made.
    fn assert_unit_refuses_sysex(processor: &AuProcessor) {
        assert!(
            processor.unit.sysex(&[0xF0, 1, 2, 0xF7]).is_err(),
            "an effect answers a SysEx with a status"
        );
    }

    /// The window of `len` frames from block frame `start`.
    fn piece(start: usize, len: usize) -> Window {
        Window {
            start: Samples::new(start),
            len: Samples::new(len),
        }
    }

    /// **A legacy block is cut where a SysEx message completes, and the message
    /// goes out at the cut**: `MusicDeviceSysEx` has no frame argument
    /// (`notes.au#3`), so the stretch before frame 16 is rendered first, the
    /// message is sent as the stretch from 16 begins (the unit is called once),
    /// and nothing is cut after. A unit that takes UMP is sent the packet at its
    /// frame and is not cut.
    #[test]
    fn a_legacy_block_is_cut_where_a_sysex_completes() {
        let (mut processor, _controller) = delay();
        assert_unit_refuses_sysex(&processor);
        let events = [sysex_at(16)];
        processor.assemble_sysex(&events);
        assert_eq!(processor.next_cut(0, 64), 16);
        assert_eq!(processor.next_cut(0, 8), 8, "a piece ending first ends it");

        let mut rest: &[UmpAt] = &events;
        processor.send_due(&mut rest, piece(0, 16));
        assert_eq!(processor.midi.calls_refused, 0, "not sent before its frame");
        processor.send_due(&mut rest, piece(16, 48));
        assert_eq!(
            processor.midi.calls_refused, 1,
            "the unit was called as its stretch began"
        );
        assert_eq!(processor.next_cut(16, 64), 64);

        processor.midi.wire = Some(Wire::Midi2);
        processor.assemble_sysex(&events);
        assert_eq!(processor.next_cut(0, 64), 64, "UMP is not cut");
    }

    /// **`send_midi` hands the unit each completed SysEx message once**: the
    /// message completing at frame 0 and the one at frame 10 are both sent by a
    /// single call (the unit refuses each, once), and a block with none calls it
    /// no more.
    #[test]
    fn send_midi_sends_each_sysex_once() {
        let (mut processor, _controller) = delay();
        assert_unit_refuses_sysex(&processor);
        processor.send_midi(&[sysex_at(0), sysex_at(10)]);
        assert_eq!(processor.midi.calls_refused, 2);

        processor.send_midi(&[]);
        assert_eq!(
            processor.midi.calls_refused, 2,
            "a block with none sends none"
        );
        assert!(processor.midi.sysex_done.as_slice().is_empty());
    }

    /// **A SysEx message past the list's room is dropped whole and counted, the
    /// rest are sent in order**: `MIDI_STACK_CAPACITY` + 3 messages complete in
    /// one block, the first `MIDI_STACK_CAPACITY` are kept in frame order and the
    /// last 3 are dropped.
    #[test]
    fn a_sysex_past_the_list_is_dropped_whole_and_counted() {
        let (mut processor, _controller) = delay();
        assert_unit_refuses_sysex(&processor);
        let events: Vec<UmpAt> = (0..MIDI_STACK_CAPACITY + 3).map(sysex_at).collect();
        processor.send_midi(&events);

        assert_eq!(processor.sysex_dropped(), 3);
        let frames: Vec<usize> = processor
            .midi
            .sysex_done
            .as_slice()
            .iter()
            .map(|&(frame, _)| frame)
            .collect();
        assert_eq!(frames, (0..MIDI_STACK_CAPACITY).collect::<Vec<_>>());
        assert_eq!(
            processor.midi.calls_refused, MIDI_STACK_CAPACITY as u64,
            "every kept message was sent, none of the dropped"
        );
    }

    /// **A message at or past the block's end is counted once and never sent**
    /// (`notes.deliver#4`): a note on at frame 64 and one at 100 of a 64 frame
    /// block, and a SysEx completing at 64, are 3 refused inputs for the block and
    /// none for the next. No call reached the unit, which would have refused each
    /// and been counted again.
    #[test]
    fn events_at_or_past_the_block_end_are_counted_once_and_never_sent() {
        let (mut processor, _controller) = delay();
        assert_unit_refuses_sysex(&processor);
        processor.receives_midi = true;
        let events = [note_at(64), note_at(100), sysex_at(64)];
        let ctx = ProcessContext::new().midi(&events);

        let out = render_silence(&mut processor, &ctx, 64);
        assert_eq!(out.input_refused(), 3);
        assert_eq!(processor.midi.calls_refused, 0, "none was sent");

        let out = render_silence(&mut processor, &ProcessContext::new(), 64);
        assert_eq!(out.input_refused(), 0, "counted in its own block only");
    }

    /// **A cut block's first stretch is told the piece's own transport and each
    /// later one the transport advanced to its first frame**: a SysEx completing
    /// at frame 16 of a piece that starts at frame 32, at 120 BPM and 48 kHz
    /// (24 000 frames a beat), leaves the first stretch at beat 4 and the stretch
    /// from frame 48 at beat 4 plus 16 frames.
    #[test]
    fn a_later_stretch_is_told_the_piece_transport_advanced_to_its_frame() {
        use tutti_units::{Beat, Bpm};
        let piece = TransportInfo::new(SampleRate::SR_48K)
            .tempo(Bpm::of(120.0))
            .playing(true)
            .beat(Beat::new(4.0));

        assert_eq!(
            stretch_transport(&piece, 32, 32).position.beat,
            Beat::new(4.0)
        );
        let later = stretch_transport(&piece, 32, 48).position.beat;
        assert!((later.get() - (4.0 + 16.0 / 24_000.0)).abs() < 1e-12);
    }

    /// Renders `frames` frames of silence through `processor` as a stereo block
    /// and returns the block's result and what it reported.
    fn try_render_silence(
        processor: &mut AuProcessor,
        ctx: &ProcessContext<'_>,
        frames: usize,
    ) -> (PluginResult<()>, ProcessOutput) {
        let input = [vec![0.0f32; frames], vec![0.0f32; frames]];
        let mut output = [vec![0.0f32; frames], vec![0.0f32; frames]];
        let [left, right] = &mut output;
        let inputs = [input[0].as_slice(), input[1].as_slice()];
        let mut outputs = [left.as_mut_slice(), right.as_mut_slice()];
        let mut buffer = InputOutput::new(
            Samples::new(frames),
            Planes::new(&inputs).expect("two planes"),
            PlanesMut::new(&mut outputs).expect("two planes"),
        )
        .expect("equal lengths");
        let mut out = ProcessOutput::default();
        let rendered = processor.render(&mut buffer, ctx, &mut out);
        (rendered, out)
    }

    /// **A block longer than the block size is refused whole and counts what it
    /// carried**: 1 024 frames against a 512 frame activation, with two parameter
    /// queues and three MIDI events, is an error, two refused parameter writes
    /// and three refused inputs, and nothing is staged or sent.
    #[test]
    fn an_oversize_block_counts_the_queues_and_events_it_did_not_stage() {
        let (mut processor, _controller) = delay();
        processor.receives_midi = true;
        let mut changes = ParameterChanges::reserved(2, 4);
        assert!(changes.add_change(ParamId::new(0), at_frame(3), unit_value(0.5)));
        assert!(changes.add_change(ParamId::new(1), at_frame(5), unit_value(0.5)));
        let events = [note_at(0), note_at(10), sysex_at(20)];
        let ctx = ProcessContext::new().params(&changes).midi(&events);

        let (rendered, out) = try_render_silence(&mut processor, &ctx, 1_024);

        assert!(rendered.is_err());
        assert_eq!(out.params_refused(), 2);
        assert_eq!(out.input_refused(), 3);
        assert!(processor.stage.borrow().ends().is_empty());
        assert_eq!(processor.midi.calls_refused, 0, "nothing was sent");
    }

    /// **A render that fails counts what the later stretches were never sent and
    /// disarms the stage**: with the unit uninitialized the first stretch of a
    /// block cut at a SysEx completing at frame 16 fails, so that message and
    /// the note at frame 40 are refused inputs, none was sent, and the window the
    /// failed render was armed with does not stay armed.
    #[test]
    fn a_failed_render_counts_the_unsent_events_and_disarms_the_stage() {
        let (mut processor, _controller) = delay();
        processor.receives_midi = true;
        let mut changes = ParameterChanges::reserved(1, 2);
        assert!(changes.add_change(ParamId::new(0), at_frame(3), unit_value(0.5)));
        let events = [sysex_at(16), note_at(40)];
        let ctx = ProcessContext::new().params(&changes).midi(&events);
        processor
            .unit
            .uninitialize()
            .expect("AUDelay uninitializes");

        let (rendered, out) = try_render_silence(&mut processor, &ctx, 64);

        assert!(rendered.is_err());
        assert_eq!(out.input_refused(), 2);
        assert_eq!(processor.midi.calls_refused, 0, "none was sent");
        assert_eq!(
            processor.stage.borrow().pending(),
            0,
            "no window stays armed"
        );
    }

    /// **Past the block's end only what the unit would have been sent is
    /// counted**: for a unit that takes UMP a Utility and a UMP Stream packet
    /// at or past the end are not music and are not counted, the note beside
    /// them is.
    #[test]
    fn events_the_unit_would_not_be_sent_are_not_counted_past_the_end() {
        let (mut processor, _controller) = delay();
        processor.midi.wire = Some(Wire::Midi2);
        let jr_clock = (at_frame(64), tutti_ump::Ump([0x0010_0000, 0, 0, 0]));
        let stream = (at_frame(70), tutti_ump::Ump([0xF000_0000, 0, 0, 0]));

        processor.count_unsent(&[jr_clock, stream, note_at(80)], 64..usize::MAX);

        assert_eq!(processor.midi.unsent, 1);
    }
}

#[cfg(test)]
mod ump_staging {
    use super::*;
    use tutti_graph_node::Offset;
    use tutti_plugin_types::Samples;
    use tutti_ump::{Message, MidiChannel, MidiGroup, Ump};

    fn at(frame: usize, ump: Ump) -> UmpAt {
        (Offset::of(Samples::new(frame), Samples::new(4096)), ump)
    }

    fn note_on(group: u8, key: u8) -> Ump {
        // MIDI 2.0 Note On: type 4, status 0x9, velocity 0xFFFF.
        Ump([
            0x4000_0000 | u32::from(group) << 24 | 0x90 << 16 | u32::from(key) << 8,
            0xFFFF_0000,
            0,
            0,
        ])
    }

    fn m1_note_on(group: u8, key: u8) -> Ump {
        Ump([
            0x2000_0000 | u32::from(group) << 24 | 0x90 << 16 | u32::from(key) << 8 | 0x40,
            0,
            0,
            0,
        ])
    }

    /// Every list `stage_ump` sends, as (protocol word, packets as (time, words)).
    fn staged(list: &mut EventList, events: &[UmpAt]) -> Vec<(u32, Vec<(u32, Vec<u32>)>)> {
        let mut sent = Vec::new();
        stage_ump(list, events.iter().map(|&(o, u)| (o.get(), u)), |l| {
            let w = l.as_words();
            let mut packets = Vec::new();
            let mut i = 2;
            for _ in 0..w[1] {
                let n = w[i + 2] as usize;
                packets.push((w[i], w[i + 3..i + 3 + n].to_vec()));
                i += 3 + n;
            }
            sent.push((w[0], packets));
        });
        sent
    }

    /// **UMP goes as it is, Group and frame offset included**: a MIDI 2.0 Note On
    /// of Group 5 is one packet, its words untouched, stamped with its offset.
    #[test]
    fn a_ump_packet_goes_unchanged_with_its_group_and_offset() {
        let mut list = EventList::with_capacity(64);
        let ev = note_on(5, 60);
        let sent = staged(&mut list, &[at(37, ev)]);
        assert_eq!(sent, vec![(2, vec![(37, ev.words().to_vec())])]);
        assert_eq!(
            ev.decode().ok().and_then(|m| match m {
                Message::Midi2(a, _) => Some((a.group, a.channel)),
                _ => None,
            }),
            Some((MidiGroup::of(5), MidiChannel::FIRST)),
            "the fixture is a Group 5 message"
        );
    }

    /// **A list holds one protocol**: MIDI 1.0 and MIDI 2.0 channel voice go as
    /// separate lists in order, and a SysEx7 packet rides in the list it
    /// follows, at its own frame (no reassembly, no reordering).
    #[test]
    fn protocols_split_into_lists_and_sysex_rides_along() {
        let mut list = EventList::with_capacity(64);
        let sysex = Ump([0x3016_0102, 0x0300_0000, 0, 0]);
        let sent = staged(
            &mut list,
            &[
                at(0, m1_note_on(0, 60)),
                at(4, sysex),
                at(8, note_on(0, 62)),
            ],
        );
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].0, 1);
        assert_eq!(sent[0].1.iter().map(|p| p.0).collect::<Vec<_>>(), [0, 4]);
        assert_eq!(sent[1].0, 2);
        assert_eq!(sent[1].1.iter().map(|p| p.0).collect::<Vec<_>>(), [8]);
    }

    /// **A full list is sent and a new one started, nothing lost**: capacity 16
    /// words holds two Note Ons (5 words each) and the third starts a list.
    #[test]
    fn a_full_list_is_sent_and_the_block_continues() {
        let mut list = EventList::with_capacity(16);
        let events: Vec<UmpAt> = (0..5).map(|i| at(i, note_on(0, 60 + i as u8))).collect();
        let sent = staged(&mut list, &events);
        let frames: Vec<u32> = sent.iter().flat_map(|l| l.1.iter().map(|p| p.0)).collect();
        assert_eq!(frames, [0, 1, 2, 3, 4]);
        assert!(sent.len() > 1);
        assert!(list.is_empty());
    }

    /// **Utility, Flex and Stream messages are not music** and are not sent; a
    /// block with nothing to send sends nothing.
    #[test]
    fn non_music_messages_are_not_sent() {
        let mut list = EventList::with_capacity(64);
        let jr_clock = Ump([0x0010_0000, 0, 0, 0]);
        let stream = Ump([0xF000_0000, 0, 0, 0]);
        assert!(staged(&mut list, &[at(0, jr_clock), at(0, stream)]).is_empty());
    }
}

#[cfg(test)]
mod midi_queue {
    use super::*;
    use tutti_ump::Ump;

    fn event(offset: u32) -> WireMidi {
        WireMidi {
            offset,
            ump: Ump([0x4090_3C00, 0xFFFF_0000, 0, 0]),
        }
    }

    /// **What the callback queues is the block's MIDI-out, in order**: events
    /// pushed through the sink in two lists come out of `take_into` as they went
    /// in, and a second take is empty.
    #[test]
    fn the_sink_fills_the_queue_and_the_block_takes_it() {
        let (mut queue, mut sink) = MidiQueue::new();
        sink(0, &[event(1), event(2)]);
        sink(0, &[event(3)]);
        let mut out = ProcessOutput::default();
        queue.take_into(&mut out);
        let offsets: Vec<u32> = out.midi_events.iter().map(|e| e.offset).collect();
        assert_eq!(offsets, [1, 2, 3]);
        assert_eq!(out.midi_dropped(), 0);
        let mut again = ProcessOutput::default();
        queue.take_into(&mut again);
        assert!(again.midi_events.is_empty());
    }

    /// **A loss is counted once**: a unit that emits more than the block's
    /// MIDI-out holds loses the rest, `midi_dropped` says how many, and a later
    /// block does not count them again.
    #[test]
    fn overflow_is_counted_once() {
        let (mut queue, mut sink) = MidiQueue::new();
        let emitted = MIDI_STACK_CAPACITY + 44;
        let events: Vec<WireMidi> = (0..emitted as u32).map(event).collect();
        sink(0, &events);
        let mut out = ProcessOutput::default();
        queue.take_into(&mut out);
        assert_eq!(out.midi_events.len(), MIDI_STACK_CAPACITY);
        assert_eq!(out.midi_dropped(), 44);
        let mut next = ProcessOutput::default();
        queue.take_into(&mut next);
        assert_eq!(next.midi_dropped(), 0, "not told twice");
    }

    /// **A reset forgets what is queued and still tells what was lost**: the 5
    /// events the queue had no room for are counted by the clear and reported
    /// once, by the next block, not forgotten with the queue.
    #[test]
    fn clear_forgets_the_queue_and_tells_the_loss() {
        let (mut queue, mut sink) = MidiQueue::new();
        let events: Vec<WireMidi> = (0..MIDI_STACK_CAPACITY as u32 + 5).map(event).collect();
        sink(0, &events);
        queue.clear();
        let mut out = ProcessOutput::default();
        queue.take_into(&mut out);
        assert!(out.midi_events.is_empty());
        assert_eq!(out.midi_dropped(), 5);
        let mut next = ProcessOutput::default();
        queue.take_into(&mut next);
        assert_eq!(next.midi_dropped(), 0, "told once");
    }

    /// **The loss is cumulative and a read takes nothing**: across a clear and
    /// several blocks the blocks tell exactly what the callback dropped, and
    /// the counter reads the same twice.
    #[test]
    fn blocks_tell_exactly_what_the_callback_dropped() {
        let (mut queue, mut sink) = MidiQueue::new();
        let events: Vec<WireMidi> = (0..MIDI_STACK_CAPACITY as u32 + 3).map(event).collect();
        sink(0, &events);
        queue.clear();
        let mut told = 0;
        let mut block = ProcessOutput::default();
        queue.take_into(&mut block);
        told += block.midi_dropped();
        sink(0, &events);
        sink(0, &events[..MIDI_STACK_CAPACITY]);
        let mut block = ProcessOutput::default();
        queue.take_into(&mut block);
        told += block.midi_dropped();
        let mut block = ProcessOutput::default();
        queue.take_into(&mut block);
        told += block.midi_dropped();
        assert_eq!(told, 3 + 3 + MIDI_STACK_CAPACITY);
        assert_eq!(
            queue.lost.get().dropped(),
            3 + 3 + MIDI_STACK_CAPACITY as u64
        );
    }
}
