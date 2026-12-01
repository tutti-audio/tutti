//! MIDI in the session (feature `midi`): a live
//! input per target, one clip per target, the hardware input's route rules,
//! and the outputs, each a [`MidiOutNode`](tutti_midi_runtime::MidiOutNode)
//! whose event tap [`Phase::MidiOut`] drains to a device's output
//! (`MidiOutput`, feature `midi-hardware`) or a host's own sink ([`MidiSink`](crate::MidiSink)).
//!
//! Every piece is wiring. A clip is a `MidiClipNode`, a live input a
//! an event inlet, each the session's own node fed into its target's event
//! input through the session's feeds ([`Graph::set_feed`]); a route rule
//! gives a target ports of the hardware input node. A target is named by the
//! app's key: a clip or a live input follows its key when a patch declares it
//! as another node, goes with it when a patch drops it, and moves between two
//! keys with [`Midi::retarget`] and [`Midi::retarget_input`].
//!
//! [`Phase::MidiOut`]: crate::Phase::MidiOut

use std::collections::BTreeMap;
use tutti_buffers::Float;
use tutti_graph::UmpAt;
use tutti_platform::Instant;

use std::sync::{Arc, Weak};
use tutti_graph::{
    EventTapOptions, EventTapReader, HostValues, NodeConfig, NodeKey, Offset, TapEvent,
};
use tutti_midi_protocol::MpeMode;
use tutti_midi_runtime::{
    ClipEvents, ClockMap, DeviceGeneration, GenerationWriter, MidiClipConfig, MidiClipNode,
    MidiInputPorts, MidiKeys, MpeTransformConfig, Outgoing, OutputLatency, OutputPlan, OutputTerms,
    Placement, RouteRule, SendAt, TimedMidiEvent, compile_routes,
};
use tutti_rt::Mint;
use tutti_ump::{MidiChannel, MidiGroup, Ump};
use tutti_units::{Beat, BeatDuration, Frame, Samples};

use crate::RouteDeclarer;
use crate::graph::{Feeder, Graph};
use crate::instrument::open_keys;
use crate::midi_follow::{
    CLOCK_TAP_CAPACITY, ClockAction, ClockFollow, FOLLOW_TAP_CAPACITY, Follow, FollowCx, Following,
    MACHINE_TAP_CAPACITY, MachineFollow, Placed,
};
use crate::midi_record::Record;
use crate::patch::PatchFloat;
use crate::session::AppKey;
use crate::session::{Kept, Role};
use crate::{
    ClockKind, ClockOffset, FollowClock, FollowKind, FollowMachineControl, FollowTempo,
    UnfollowCause,
};
use crate::{EventOutputPort, Key, MidiError, MidiEvent};

/// What a [`Midi`] call returns: the area's one error.
type Result<T, K> = std::result::Result<T, MidiError<K>>;

/// Max events drained per chunk into the stack buffer: one frame of clock at
/// any sane tempo is a handful of events, so this is generous headroom.
const DRAIN_CHUNK: usize = 256;

/// Events one input port's inlet holds: the ring its thread pushes into,
/// and as many waiting for their frame. It is the one ring of the hardware
/// input path (`DRAIN_CHUNK` above is the clock's drain, and the 256 of
/// `SessionEvent::EventsDropped` a log of losses, neither a MIDI input ring).
///
/// **The figure is one second of a saturated MIDI 1.0 cable.** The hardware
/// interface sends a byte every 320 microseconds (MIDI 1.0 Detailed
/// Specification, Hardware: 31.25 kbaud, a start bit, 8 data bits and a stop
/// bit), so the shortest message there is, a two-byte one under running
/// status, comes at most every 640 microseconds: 1,563 a second. 2,048 holds
/// that for 1.3 s, where an event waits for its frame only the lead (one block,
/// [`input_lead`]) and a ring is emptied every block, so a full ring means a
/// stalled graph, which the inlet counts as lost
/// ([`MidiInput::losses`](crate::MidiInput::losses)) and does not block on. A device faster than a
/// DIN cable (USB) fills it sooner, at its own rate, for the same stall.
#[cfg(feature = "midi-hardware")]
pub(crate) const MIDI_INPUT_INLET_CAPACITY: tutti_graph::EventCapacity =
    tutti_graph::EventCapacity::of(2048);

/// How long after an event arrives the hardware inlets place it: one block of
/// the device's callback (its `quantum` when known, else the largest block), so
/// an event that arrived between two blocks is on a frame of the next and is
/// not late. The spacing between events is kept; the
/// whole is that much later than the OS delivered it.
#[cfg(feature = "midi-hardware")]
pub(crate) fn input_lead(block: Samples, rate: tutti_units::SampleRate) -> std::time::Duration {
    std::time::Duration::from_secs_f64(block.to_seconds(rate).get())
}

/// The engine's block clock as the device threads read it
/// ([`tutti_midi_runtime::ArrivalClock`]). The engine stamps with
/// [`tutti_platform::monotonic_ns`]; the backends stamp arrivals with `Instant`,
/// the same clock on a native target. One pairing of the two, read once per
/// process, relates them, so there is one timebase end to end and the
/// conversion is an offset, never a second clock.
#[cfg(feature = "midi-hardware")]
pub(crate) fn arrival_clock(
    clock: tutti_engine::BlockClockReader,
) -> tutti_midi_runtime::ArrivalClock {
    std::sync::Arc::new(move || {
        let reading = clock.read()?;
        Some((
            tutti_platform::instant_of_monotonic_ns(reading.os_ns)?,
            tutti_units::Moment::new(reading.frame, reading.rate),
        ))
    })
}

/// What the session reads of the engine to time the outputs: its block
/// clock and the audio output's latency (the stream's cell, which the device's
/// callback writes, `None` until it reports, and a restart resets in place).
#[derive(Clone, Debug)]
pub(crate) struct OutputClockSource {
    clock: tutti_engine::BlockClockReader,
    audio_latency: std::sync::Arc<tutti_engine::StreamLatency>,
}

impl OutputClockSource {
    pub(crate) fn new(
        clock: tutti_engine::BlockClockReader,
        audio_latency: std::sync::Arc<tutti_engine::StreamLatency>,
    ) -> Self {
        Self {
            clock,
            audio_latency,
        }
    }

    /// The audio output's latency as the device reports it now: read on every
    /// drain, for it can arrive or change after a restart. The OS reports a
    /// `Duration`; this is the one place it becomes `Seconds`.
    fn audio_output(&self) -> Option<tutti_units::Seconds> {
        self.audio_latency
            .get()
            .map(|latency| tutti_units::Seconds::new(latency.as_secs_f64()))
    }

    /// The timing of a drain at `now`: the latest block's map, `now` and the
    /// terms as the device reports them.
    fn timing(&self, latency: OutputLatency, now: Instant) -> OutputTiming {
        OutputTiming {
            map: self.map(),
            now,
            terms: OutputTerms {
                audio_output: self.audio_output(),
                latency,
            },
        }
    }

    /// The latest block reading as a map from frames to instants: `None`
    /// before the first block.
    fn map(&self) -> Option<ClockMap> {
        let reading = self.clock.read()?;
        Some(ClockMap::new(
            reading.rate,
            tutti_midi_runtime::ClockReading::new(
                tutti_platform::instant_of_monotonic_ns(reading.os_ns)?,
                reading.frame,
            ),
        ))
    }
}

/// What [`UmpOut::send_frames`] times a batch by: the frames' map to the OS
/// clock, the caller's reading of that clock and every other term of the send
/// time ([`OutputPlan`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct OutputTiming {
    /// Places a frame on the OS clock; `None` before the engine's first block,
    /// when every frame is sent at once.
    pub(crate) map: Option<ClockMap>,
    /// The OS clock now: what a send time is compared with.
    pub(crate) now: Instant,
    /// The audio output's latency and the output's own.
    pub(crate) terms: OutputTerms,
}

/// An output node's tap, in events: the ring its output is copied into between
/// two updates (a note-off is kept up to
/// [`note_off_room`](tutti_graph::note_off_room) of it).
pub(crate) const MIDI_OUT_TAP_CAPACITY: tutti_graph::EventCapacity =
    tutti_graph::EventCapacity::of(1024);

/// Whether a host's own sink ([`MidiSink`](crate::MidiSink)) is sent JR
/// Timestamps (M2-104-UM §7.2.2.2). It gates timestamps, not delivery: with it
/// off the events still go out, unstamped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Stamping {
    /// Events are sent as they are.
    #[default]
    Off,
    /// Each event is sent with the JR Timestamp that keeps its spacing, and the
    /// stream carries the JR Clock (§7.2.2.1) a receiver needs to use them.
    Jr,
}

/// Where a timed batch is queued: a host's own sink ([`HostSink`]) or a
/// device's output, and whether the batch is JR-stamped first.
pub(crate) trait Destination {
    /// Whether a batch is JR-stamped before it is queued.
    fn stamps(&self) -> bool;

    /// Queues `events`; returns how many events the caller must count as
    /// refused. A destination that counts its own refusals returns 0.
    fn queue_timed(&mut self, events: &[Outgoing]) -> usize;
}

/// A host's own sink ([`MidiSink`](crate::MidiSink)) and whether it is sent JR
/// Timestamps; fixed when the sink opens.
pub(crate) struct HostSink {
    sink: Arc<dyn tutti_midi_runtime::MidiOut>,
    stamping: Stamping,
}

impl HostSink {
    /// `sink`, JR-stamped as `stamping` says.
    pub(crate) fn new(sink: Arc<dyn tutti_midi_runtime::MidiOut>, stamping: Stamping) -> Self {
        Self { sink, stamping }
    }
}

impl Destination for HostSink {
    fn stamps(&self) -> bool {
        self.stamping == Stamping::Jr
    }

    /// Returns how many events the sink refused, not counting the JR stamps
    /// among them.
    fn queue_timed(&mut self, events: &[Outgoing]) -> usize {
        let taken = self.sink.queue_timed(events).packets();
        events[taken..]
            .iter()
            .filter(|event| !event.ump.is_jr())
            .count()
    }
}

/// A UMP MIDI output and its JR stamp stream: the batching of one output
/// node's events onto one [`Destination`] `D`, a host's sink or a device's
/// output.
///
/// The destination carries UMP words, so JR Timestamps and other MIDI-2-only
/// messages survive, which is the whole reason this type exists. Sends take
/// `&mut self`.
///
/// The [`JrStream`](tutti_midi_runtime::JrStream) is the whole endpoint's,
/// not one drain's: a per-drain origin would restart each at zero and
/// interleave stamps that walk backwards.
pub(crate) struct UmpOut<D: Destination> {
    /// Where batches are queued. Also read by the device port's
    /// `impl UmpOut<OpenOutput>` in `midi_port.rs`.
    pub(crate) destination: D,
    /// Also read by the device port's `impl UmpOut<OpenOutput>` in
    /// `midi_port.rs`, which parks it across a close.
    pub(crate) stream: tutti_midi_runtime::JrStream,
    /// Scratch for the stamped block, reused across sends: stamping runs
    /// once per block and the result is only borrowed, straight to
    /// `MidiOut::queue`. `JrStream::stamp` clears it on entry, so nothing
    /// carries between blocks.
    stamped: Vec<UmpAt>,
    /// Scratch for a batch of frames rebased onto offsets, reused likewise.
    rebased: Vec<UmpAt>,
    /// Scratch: when each offset of the batch is sent, by offset.
    sends: Vec<(Offset, SendAt)>,
    /// Scratch for the batch as the destination takes it, with its send times.
    outgoing: Vec<Outgoing>,
    /// Scratch a drain collects its whole run of events into
    /// ([`route_drain`]), so one drain is one batch.
    drained: Vec<(Frame, Ump)>,
}

impl<D: Destination> core::fmt::Debug for UmpOut<D> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UmpOut")
            .field("origin", &self.stream.origin())
            .field("stamping", &self.destination.stamps())
            .finish_non_exhaustive()
    }
}

/// The stamp stream of an output that has sent nothing: JR Timestamps from
/// origin zero and the JR Clock cadence, both at `sample_rate`.
pub(crate) fn fresh_stream(sample_rate: tutti_units::SampleRate) -> tutti_midi_runtime::JrStream {
    tutti_midi_runtime::JrStream::new(sample_rate).clock(sample_rate)
}

impl<D: Destination> UmpOut<D> {
    /// An output onto `destination`, stamping *and clocking* at `sample_rate`.
    ///
    /// No group: JR Timestamps are groupless utility messages (M2-104-UM
    /// §2.1.2), so a stamp applies to the whole stream.
    ///
    /// This is a UMP-transport sender, so it owns the JR Clock cadence
    /// (§7.2.2.1). Without it the stamps this type exists to emit are inert:
    /// §7.2.2.3 has a receiver that has seen no JR Clock render messages "as
    /// soon as possible", discarding the timing entirely.
    pub(crate) fn new(destination: D, sample_rate: tutti_units::SampleRate) -> Self {
        Self::resumed(destination, fresh_stream(sample_rate))
    }

    /// An output onto `destination` that carries on `stream`, the stamp stream
    /// of an output that was closed.
    pub(crate) fn resumed(destination: D, stream: tutti_midi_runtime::JrStream) -> Self {
        Self {
            destination,
            stream,
            stamped: Vec::new(),
            rebased: Vec::new(),
            sends: Vec::new(),
            outgoing: Vec::new(),
            drained: Vec::new(),
        }
    }

    /// Moves the stamp stream to `rate`, the graph's after a re-prepare: JR
    /// time carries on from where it stood ([`JrStream::at_rate`](tutti_midi_runtime::JrStream::at_rate)).
    pub(crate) fn set_rate(&mut self, rate: tutti_units::SampleRate) {
        self.stream = self.stream.at_rate(rate);
    }

    /// Sends a batch of events, each on its frame on the graph's clock. The
    /// batch is one block: its first frame (the earliest) is its start, and
    /// its span runs to the last frame inclusive, so what the stamper reads
    /// is the events' spacing and the JR Clock advances by the span. An empty
    /// batch sends nothing.
    ///
    /// With `timing`, each event is sent at the time its frame has on the OS
    /// clock ([`OutputPlan`]: the frame's instant, plus the audio output's
    /// latency, less the device's, plus the offset), and the destination schedules it;
    /// without, every event goes at once. An event whose time is more than
    /// [`MAX_OUTPUT_AHEAD`](tutti_midi_runtime::MAX_OUTPUT_AHEAD) ahead is not
    /// sent, and the call returns how many events were refused, those a host's
    /// sink refused with them; a batch whose span no block on this target can
    /// hold is refused whole. The JR stamps keep the events' spacing whether or
    /// not they are scheduled.
    pub(crate) fn send_frames(
        &mut self,
        events: &[(Frame, Ump)],
        timing: Option<&OutputTiming>,
    ) -> usize {
        let (Some(first), Some(last)) = (
            events.iter().map(|e| e.0).min(),
            events.iter().map(|e| e.0).max(),
        ) else {
            return 0;
        };
        // `None` only for a span no block on this target can hold.
        let Some(span) = last.since(first).map(|d| d + Samples::new(1)) else {
            return events.len();
        };
        let plan = timing.map(|t| OutputPlan::new(t.terms));
        let mut batch = core::mem::take(&mut self.rebased);
        let mut sends = core::mem::take(&mut self.sends);
        batch.clear();
        sends.clear();
        let mut refused = 0;
        for &(frame, ump) in events {
            let send = match (plan.as_ref(), timing) {
                (Some(plan), Some(t)) => match plan.place(frame, t.map.as_ref(), t.now) {
                    Placement::Send(send) => send,
                    Placement::TooFar => {
                        refused += 1;
                        continue;
                    }
                },
                _ => SendAt::Now,
            };
            // Always `Some`: every rebased frame is below the span.
            if let Some(at) = frame.since(first).and_then(|d| Offset::new(d, span)) {
                batch.push((at, ump));
                sends.push((at, send));
            }
        }
        sends.sort_unstable_by_key(|&(at, _)| at);
        self.sends = sends;
        let sink_refused = self.send_batch(&batch);
        self.sends.clear();
        self.rebased = batch;
        refused + sink_refused
    }

    /// Stamps `events` (when stamping) and sends them, each at the time
    /// `self.sends` has for its offset, else at once. The JR Clock cadence
    /// advances only by the events handed in, so a silent stream never clocks.
    fn send_batch(&mut self, events: &[UmpAt]) -> usize {
        if !self.destination.stamps() {
            return self.send_all(events);
        }
        // Taken out and put back so `stream` and the buffer can be borrowed
        // mutably at once; `stamp` clears it, so the swap carries no state.
        let mut buf = core::mem::take(&mut self.stamped);
        self.stream.stamp(events, &mut buf);
        let refused = self.send_all(&buf);
        self.stamped = buf;
        refused
    }

    fn send_all(&mut self, events: &[UmpAt]) -> usize {
        let mut out = core::mem::take(&mut self.outgoing);
        out.clear();
        // A JR stamp is at its event's offset, so it is sent with it. An offset
        // is its frame less the batch's first and a send time is a function of
        // the frame, so events on one offset share one send time and any
        // match of the search is the right one.
        out.extend(events.iter().map(|&(at, ump)| {
            Outgoing::new(
                at,
                self.sends
                    .binary_search_by_key(&at, |&(o, _)| o)
                    .map_or(SendAt::Now, |i| self.sends[i].1),
                ump,
            )
        }));
        // One `queue_timed` for the batch: a backend may pack several UMP
        // messages into one packet.
        let refused = self.destination.queue_timed(&out);
        self.outgoing = out;
        refused
    }

    /// The absolute frame the next stamp starts from.
    #[cfg(test)]
    pub(crate) fn origin(&self) -> Frame {
        self.stream.origin()
    }
}

/// The writing half of an output's cumulative losses: held by the session beside
/// the output, written on the session's thread.
pub(crate) struct LossWriters {
    losses: tutti_rt::CounterWriter<tutti_units::Losses>,
}

/// The reading half of an output's losses, shared with its handle.
#[derive(Clone, Debug)]
pub(crate) struct LossReaders {
    losses: tutti_rt::Counter<tutti_units::Losses>,
}

/// A fresh pair of loss cells, at zero.
pub(crate) fn loss_cells() -> (LossWriters, LossReaders) {
    let (writer, losses) = tutti_rt::counter();
    (LossWriters { losses: writer }, LossReaders { losses })
}

impl LossWriters {
    /// Counts `n` events its node's tap, or the output's record, had no room for.
    pub(crate) fn lost(&mut self, n: u64) {
        self.losses.add(tutti_units::Losses::lost(n));
    }

    /// Counts `n` events that did not go: refused by the output, scheduled too
    /// far ahead, or with no output to send to.
    pub(crate) fn refused(&mut self, n: u64) {
        self.losses.add(tutti_units::Losses::refused(n));
    }
}

impl LossReaders {
    /// The losses so far: events the tap lost, events that did not go.
    pub(crate) fn get(&self) -> tutti_units::Losses {
        self.losses.get()
    }
}

/// Routes one drain as one batch to `out`: `fill` hands every event of the
/// drain to the callback it is given, and they are then sent together
/// ([`UmpOut::send_frames`]), so the spacing of the whole drain, not of a
/// chunk of it, is what the stamps and the send times keep. With no output the
/// events are counted as refused in `losses`. Returns how many events did not go.
///
/// This is the one place an output's events are folded into its `record`: every
/// event of the drain is observed before the destination is asked, so what an
/// away device or a full destination refused is part of the state it is caught
/// up to. What the record had no room for is counted lost in `losses`.
fn route_drain<D: Destination>(
    out: Option<&mut UmpOut<D>>,
    record: &mut Record,
    losses: &mut LossWriters,
    timing: Option<&OutputTiming>,
    fill: impl FnOnce(&mut dyn FnMut(Frame, Ump)),
) -> u64 {
    let refused = match out {
        Some(out) => {
            let mut batch = core::mem::take(&mut out.drained);
            batch.clear();
            fill(&mut |frame, ump| {
                record.observe(ump);
                batch.push((frame, ump));
            });
            let refused = out.send_frames(&batch, timing) as u64;
            out.drained = batch;
            refused
        }
        None => {
            let mut n = 0;
            fill(&mut |_, ump| {
                record.observe(ump);
                n += 1;
            });
            n
        }
    };
    losses.refused(refused);
    losses.lost(record.take_lost());
    refused
}

/// What the handles of an output port, an input port or a sink share: its
/// record and its node. Clones of a handle share one claim.
#[derive(Debug)]
pub(crate) struct Claim<S> {
    pub(crate) shared: Arc<S>,
    #[cfg_attr(
        not(feature = "midi-hardware"),
        expect(dead_code, reason = "read by a port's node")
    )]
    pub(crate) node: NodeKey,
}

/// A port or sink that retires when its handles are all dropped.
pub(crate) trait Sweepable {
    /// Whether a handle lives.
    fn is_held(&self) -> bool;
    /// The output node.
    fn node(&self) -> NodeKey;
    /// Moves the node's generation on, the drop that the node acknowledges once
    /// the graph has rendered past it; the generation to wait on.
    fn depart(&mut self) -> DeviceGeneration;
}

/// What an input port, an output port or a sink left behind when its handles
/// were all dropped, and waits for the node's generation to go idle. The port
/// closes only after the graph rendered past the drop and the tap was drained:
/// `going` is dropped when [`settle`] takes the node out, and a device or sink
/// closes with it.
pub(crate) struct Retiring<G> {
    pub(crate) node: NodeKey,
    pub(crate) going: G,
    pub(crate) generation: DeviceGeneration,
}

/// The control side of an output node's generation: the node's half follows it
/// ([`MidiOutNode::following`](tutti_midi_runtime::MidiOutNode::following)), and
/// the drop of the last handle moves it on.
#[derive(Debug)]
pub(crate) struct Departure {
    writer: GenerationWriter,
    generation: DeviceGeneration,
}

impl Departure {
    /// A generation with its node present, and the node's half.
    pub(crate) fn new() -> (Self, DeviceGeneration) {
        let (writer, generation) = DeviceGeneration::new();
        let node = generation.clone();
        let mut departure = Self { writer, generation };
        departure.arrive();
        (departure, node)
    }

    /// A device takes the node again: what the one before held is released.
    pub(crate) fn arrive(&mut self) {
        self.writer.arrive();
    }

    /// The node's generation moved on, to wait on.
    pub(crate) fn depart(&mut self) -> DeviceGeneration {
        self.writer.depart();
        self.generation.clone()
    }
}

/// Moves the `ports` whose handles were all dropped to `retiring`, each after
/// `leave` has run on it (what ends at the drop itself), as `G`. Whether any
/// moved.
pub(crate) fn sweep_dropped<P: Sweepable, G: From<P>>(
    ports: &mut Vec<P>,
    retiring: &mut Vec<Retiring<G>>,
    mut leave: impl FnMut(&mut P),
) -> bool {
    let mut moved = false;
    let mut at = 0;
    while at < ports.len() {
        if ports[at].is_held() {
            at += 1;
            continue;
        }
        let mut port = ports.remove(at);
        leave(&mut port);
        retiring.push(Retiring {
            node: port.node(),
            generation: port.depart(),
            going: G::from(port),
        });
        moved = true;
    }
    moved
}

/// Takes out the nodes of the `retiring` the graph has rendered past the drop
/// of (or a host removed itself), after `drain` has read what their taps hold a
/// last time; the rest are drained and stay. A retiring one `force` names is
/// taken out at once. A port closes with its node, after its last drain: the
/// one place the order is written. Whether the graph was edited.
pub(crate) fn settle<G, F: Float>(
    retiring: &mut Vec<Retiring<G>>,
    graph: &mut Graph<F>,
    mut drain: impl FnMut(&mut G),
    mut force: impl FnMut(&G) -> bool,
) -> bool {
    let mut edited = false;
    retiring.retain_mut(|going| {
        let done = going.generation.is_idle() || !graph.contains(going.node) || force(&going.going);
        drain(&mut going.going);
        if done {
            // A host that removed the node itself leaves nothing to take.
            let _ = graph.remove(going.node);
            edited = true;
        }
        !done
    });
    edited
}

/// The session's side of a [`Claim`]: a weak reference, so a port or sink is
/// held exactly as long as some handle of it lives.
#[derive(Debug)]
pub(crate) struct Held<S>(Weak<Claim<S>>);

impl<S> Held<S> {
    /// The new claim on `shared` and `node`, and the session's side of it.
    pub(crate) fn new(shared: Arc<S>, node: NodeKey) -> (Arc<Claim<S>>, Self) {
        let claim = Arc::new(Claim { shared, node });
        let held = Self(Arc::downgrade(&claim));
        (claim, held)
    }

    /// Whether a handle lives.
    pub(crate) fn is_held(&self) -> bool {
        self.0.strong_count() > 0
    }
}

tutti_rt::id! {
    /// An id [`Midi::route`] returns, for [`Midi::unroute`].
    pub struct MidiRouteId;
}

/// One inbound routing rule: which Group and channel of the hardware input
/// reach which targets, keyed by `T` (the session's own rules name nodes, a
/// host's its own keys: [`Midi::set_routes`]).
///
/// A channel is the channel of one Group (M2-104 Appendix B.1): the rules
/// below match the first Group unless told otherwise
/// ([`in_group`](MidiRouteRule::in_group),
/// [`in_any_group`](MidiRouteRule::in_any_group)).
///
/// Several rules may name the same channel; every matching rule's targets
/// receive the event.
///
/// **Persisting a rule** (feature `serde`): a [`NodeKey`] names a node of one
/// session and means nothing in the next, so a rule that is saved is keyed by
/// the app's own stable id, `MidiRouteRule<AppId>` (`AppId: Serialize`), and
/// the app maps it to a key when it loads: [`set_routes`](Midi::set_routes)
/// takes the rules keyed by `T` and a `resolve` from `T` to a node, which is
/// where the app's table lives. `MidiRouteRule<NodeKey>` itself has no serde.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MidiRouteRule<T = NodeKey> {
    /// Group filter: `None` matches every Group the input hears, `Some(g)`
    /// only Group `g`.
    group: Option<MidiGroup>,
    /// Channel filter: `None` matches any channel, `Some(n)` only channel
    /// `n`.
    channel: Option<MidiChannel>,
    /// The targets this rule feeds.
    targets: Vec<T>,
    /// A disabled rule stays declared but routes nothing: a mute that does
    /// not lose the rule.
    enabled: bool,
}

impl<T> Default for MidiRouteRule<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> MidiRouteRule<T> {
    /// A rule matching every channel of the first Group, with no targets. Add
    /// targets with [`to`](Self::to), narrow it with [`channel`](Self::channel).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            group: Some(MidiGroup::FIRST),
            channel: None,
            targets: Vec::new(),
            enabled: true,
        }
    }

    /// Matches only `channel`.
    #[must_use]
    pub const fn channel(mut self, channel: MidiChannel) -> Self {
        self.channel = Some(channel);
        self
    }

    /// Matches `group` instead of the first.
    #[must_use]
    pub fn in_group(mut self, group: MidiGroup) -> Self {
        self.group = Some(group);
        self
    }

    /// Matches the channel in every Group the input hears.
    #[must_use]
    pub fn in_any_group(mut self) -> Self {
        self.group = None;
        self
    }

    /// Adds a destination: a `T`, or anything that converts into one (a
    /// session's own rule takes a graph [`Key`] as it takes a
    /// [`NodeKey`]).
    #[must_use]
    pub fn to(mut self, target: impl Into<T>) -> Self {
        self.targets.push(target.into());
        self
    }

    /// Declares the rule without arming it.
    #[must_use]
    pub fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }
}

/// One clip: the player, and the MPE transform between it and its target. The
/// target is fed by the transform, which the clip feeds.
#[derive(Debug)]
struct Clip {
    clip: NodeKey,
    /// The transform node, which is part of the clip's wiring: it goes with
    /// the clip.
    transform: NodeKey,
}

/// One live input: its inlet node, and its keys until [`Midi::input`] hands
/// them out (a take can open the inlet before anyone plays it).
#[derive(Debug)]
struct Live {
    node: NodeKey,
    keys: Option<MidiKeys>,
}

/// What the session feeds into the nodes the app declared, by the key each is
/// declared under: a clip, a live input and the session's own route rules.
/// [`refeed`](Self::refeed) resolves each clip's and live input's key to its
/// node through the patch's declarations, so it follows a key that was declared
/// again as another node, and goes with a key the patch dropped. The route
/// rules resolve their keys each time they compile, which a patch does after
/// `refeed`; a rule whose key no node answers takes nothing until it does.
pub(crate) struct Feeds<K> {
    clips: BTreeMap<K, Clip>,
    live: BTreeMap<K, Live>,
    /// The session's own route rules.
    rules: BTreeMap<MidiRouteId, MidiRouteRule<K>>,
    fallback: Option<K>,
}

impl<K> Default for Feeds<K> {
    fn default() -> Self {
        Self {
            clips: BTreeMap::new(),
            live: BTreeMap::new(),
            rules: BTreeMap::new(),
            fallback: None,
        }
    }
}

impl<K: std::fmt::Debug> std::fmt::Debug for Feeds<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Feeds")
            .field("clips", &self.clips)
            .field("live", &self.live)
            .field("rules", &self.rules)
            .field("fallback", &self.fallback)
            .finish_non_exhaustive()
    }
}

impl<K: Ord + Clone> Feeds<K> {
    /// `node` left the graph: the clip or live input of the session's own it
    /// was a node of is forgotten (the graph took it out of every feed). A clip
    /// and its transform go together: the other node of the pair, which the
    /// caller takes out of the graph too.
    #[must_use = "the clip's other node is still in the graph"]
    pub(crate) fn forget_node(&mut self, node: NodeKey) -> Option<NodeKey> {
        self.live.retain(|_, live| live.node != node);
        let key = self
            .clips
            .iter()
            .find_map(|(key, c)| (c.clip == node || c.transform == node).then(|| key.clone()))?;
        let clip = self.clips.remove(&key)?;
        Some(if clip.clip == node {
            clip.transform
        } else {
            clip.clip
        })
    }

    /// Feeds every clip and live input into the node its key names now, and
    /// drops those whose key the last patch no longer declares (or whose node
    /// takes no MIDI): their nodes leave the graph, and a [`MidiKeys`] of a
    /// dropped live input counts what it pushes as lost.
    pub(crate) fn refeed<F: Float>(
        &mut self,
        node_of: impl Fn(&K) -> Option<NodeKey>,
        graph: &mut Graph<F>,
    ) {
        self.clips.retain(|key, clip| {
            let fed = node_of(key).is_some_and(|target| {
                graph
                    .set_feed(
                        target,
                        Feeder::Sequencer,
                        vec![EventOutputPort::new(clip.transform, 0)],
                    )
                    .is_ok()
            });
            if !fed {
                let _ = graph.remove(clip.clip);
                let _ = graph.remove(clip.transform);
            }
            fed
        });
        self.live.retain(|key, live| {
            let fed = node_of(key).is_some_and(|target| {
                graph
                    .set_feed(
                        target,
                        Feeder::LiveInput,
                        vec![EventOutputPort::new(live.node, 0)],
                    )
                    .is_ok()
            });
            if !fed {
                let _ = graph.remove(live.node);
            }
            fed
        });
    }

    /// Compiles the session's own route rules onto `inputs`, each target
    /// resolved by `node_of`.
    pub(crate) fn compile_session_feeds<F: Float>(
        &self,
        node_of: impl Fn(&K) -> Option<NodeKey>,
        graph: &mut Graph<F>,
        layout: MidiInputPorts,
        inputs: &[NodeKey],
    ) {
        // A key that names no node takes nothing and still covers its rule's
        // ports.
        let rules: Vec<MidiRouteRule<&K>> = self
            .rules
            .values()
            .map(|rule| MidiRouteRule {
                group: rule.group,
                channel: rule.channel,
                targets: rule.targets.iter().collect(),
                enabled: rule.enabled,
            })
            .collect();
        compile_feeds(
            graph,
            layout,
            inputs,
            &rules,
            self.fallback.as_ref(),
            node_of,
        );
    }
}

/// The outputs' latency and offset, a cell the value table names.
struct LatencyCell(Arc<crate::value::Cell<OutputLatency>>);

impl Default for LatencyCell {
    fn default() -> Self {
        Self(crate::value::Cell::new(
            OutputLatency::default(),
            |_| Ok(()),
        ))
    }
}

/// The session's MIDI state.
/// The session's MPE mode cell and the host values that lend it, made together
/// so the two always name one cell.
struct MpeCells {
    cell: tutti_rt::Publisher<MpeMode>,
    host: HostValues,
}

impl MpeCells {
    fn new(mode: MpeMode) -> Self {
        let cell = tutti_rt::Publisher::new(mode);
        let host = HostValues::new().provide(&cell);
        Self { cell, host }
    }
}

impl Default for MpeCells {
    fn default() -> Self {
        Self::new(MpeMode::default())
    }
}

pub(crate) struct MidiState {
    /// Names the session's own route rules, its sinks and its networks.
    pub(crate) minted: Mint,
    /// Whether a host's last `set_routes` declared any rule or fallback:
    /// the routes are then the host's, and the session's own are refused.
    host_routes: bool,
    /// The sinks opened by `open_midi_sink`.
    pub(crate) sinks: crate::midi_sink::Sinks,
    /// The ports begun by `open_midi_input` and `open_midi_output` and installed by `apply`.
    pub(crate) ports: crate::midi_port::Ports,
    /// The network endpoints opened by `open_network`.
    pub(crate) networks: crate::midi_network::Networks,
    /// The sync node and its controls: the builder always inserts them.
    sync: (NodeKey, std::sync::Arc<tutti_midi_runtime::SyncOutControls>),
    /// Which of an input port's event outputs carries which Group and channel
    /// ([`SessionBuilder::midi_groups`](crate::SessionBuilder::midi_groups)).
    pub(crate) input_ports: MidiInputPorts,
    /// The session's one MPE mode ([`MpeModeTarget`](crate::MpeModeTarget)),
    /// the cell every input and clip transform reads.
    mpe: MpeCells,
    /// The tempo the session follows, if it does ([`Midi::follow_tempo`]).
    follow: Option<Follow>,
    /// The MIDI clock the session follows, if it does ([`Midi::follow_clock`]).
    clock: Option<ClockFollow>,
    /// The Machine Control the session follows, if it does
    /// ([`Midi::follow_machine_control`]).
    machine: Option<MachineFollow>,
    /// Events [`Midi::unfollow_tempo`] and [`Midi::unfollow_clock`] queued for the next `Poll` phase, which
    /// reports them.
    follow_events: Vec<MidiEvent>,
    /// What the engine gives the outputs' timing: its block clock and the
    /// audio output's latency. `None` offline, where every event
    /// is sent at once.
    output_clock: Option<OutputClockSource>,
    /// The `now` of the last [`midi_out_phase`](Self::midi_out_phase): the time
    /// an open's final drain of a dropped output is timed by.
    last_now: Option<Instant>,
    /// The outputs' own latency and offset ([`Midi::output_latency`]).
    output_latency: LatencyCell,
    /// The session's subscription to the device list: `Phase::Poll` reads it
    /// and nothing else does.
    #[cfg(feature = "midi-hardware")]
    device_events: Option<tutti_midi_hardware::DeviceEvents>,
    /// Whether the device watch's failure has been reported.
    #[cfg(feature = "midi-hardware")]
    watch_failure_reported: bool,
}

impl std::fmt::Debug for MidiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MidiState")
            .field("minted", &self.minted)
            .field("host_routes", &self.host_routes)
            .finish_non_exhaustive()
    }
}

impl MidiState {
    /// A state with the engine's sync node `sync`, controlled by `controls`, and the
    /// layout of the input ports the builder declared.
    pub(crate) fn new(
        sync: NodeKey,
        controls: std::sync::Arc<tutti_midi_runtime::SyncOutControls>,
        input_ports: MidiInputPorts,
    ) -> Self {
        Self {
            minted: Mint::default(),
            host_routes: false,
            sinks: Default::default(),
            ports: Default::default(),
            networks: Default::default(),
            sync: (sync, controls),
            input_ports,
            mpe: MpeCells::default(),
            follow: None,
            clock: None,
            machine: None,
            follow_events: Vec::new(),
            output_clock: None,
            last_now: None,
            output_latency: LatencyCell::default(),
            #[cfg(feature = "midi-hardware")]
            device_events: None,
            #[cfg(feature = "midi-hardware")]
            watch_failure_reported: false,
        }
    }

    /// The state whose `Phase::Poll` reads `device_events`.
    #[cfg(feature = "midi-hardware")]
    pub(crate) fn with_device_events(
        mut self,
        device_events: Option<tutti_midi_hardware::DeviceEvents>,
    ) -> Self {
        self.device_events = device_events;
        self
    }

    /// The outputs are timed by `clock` from now on (a session with an
    /// audio device, or the system clock's zero-latency output).
    pub(crate) fn set_output_clock(&mut self, clock: OutputClockSource) {
        self.output_clock = Some(clock);
    }

    /// The state with the session's MPE mode as the builder declared it.
    pub(crate) fn with_mpe(mut self, mpe: MpeMode) -> Self {
        self.mpe = MpeCells::new(mpe);
        self
    }

    /// The sync node's controls.
    pub(crate) fn sync_controls(&self) -> std::sync::Arc<tutti_midi_runtime::SyncOutControls> {
        self.sync.1.clone()
    }

    /// The channelless port of `group` of the input node `node`, `None` for a
    /// Group the input ports do not hear.
    pub(crate) fn channelless_port(
        &self,
        node: NodeKey,
        group: MidiGroup,
    ) -> Option<EventOutputPort> {
        self.input_ports.channelless(node, group)
    }

    /// The cell holding the session's MPE mode.
    pub(crate) fn mpe(&self) -> &tutti_rt::Publisher<MpeMode> {
        &self.mpe.cell
    }

    /// The values the session holds once for many MIDI nodes: the MPE mode.
    pub(crate) fn host_values(&self) -> &HostValues {
        &self.mpe.host
    }

    /// `Phase::Poll`, for the ports: retires those whose handles were all dropped, takes in
    /// the devices that came and went (each a [`MidiEvent`], and a port that
    /// held one reads it as its [`Presence`](crate::Presence)), sends what the
    /// handles asked of the MIDI-CI peers, steps the UMP Stream negotiations and
    /// the MIDI-CI of the open inputs. Whether the graph was edited.
    #[cfg(feature = "midi-hardware")]
    pub(crate) fn midi_input_phase<F: Float>(
        &mut self,
        link: Option<&crate::midi_link::MidiLink>,
        graph: &mut Graph<F>,
        now: Instant,
        out: &mut Vec<crate::SessionEvent<tutti_graph::NodeKey>>,
    ) -> bool {
        let Some(link) = link else { return false };
        let mut io = link.lock();
        // The task steps the layer too: this step is the one a constructed
        // `now` reaches, and it drains the requests queued since the task's.
        link.step(&mut io, now);
        let polled = link.take_queued();
        // Drained first: reopening a device takes the state mutably.
        let pending: Vec<_> = self
            .device_events
            .iter()
            .flat_map(tutti_midi_hardware::DeviceEvents::pending)
            .collect();
        let edits = self.ports.poll(&mut io, graph, pending, polled, out);
        if !self.watch_failure_reported
            && let Some(why) = self
                .device_events
                .as_ref()
                .and_then(tutti_midi_hardware::DeviceEvents::failure)
        {
            self.watch_failure_reported = true;
            out.push(MidiEvent::WatchFailed(why).into());
        }
        edits.graph || edits.routes
    }

    /// The input nodes of the input ports: none on a session without the OS
    /// MIDI layer.
    pub(crate) fn input_nodes(&self) -> Vec<NodeKey> {
        let mut nodes = self.ports.input_nodes();
        nodes.extend(self.networks.input_nodes());
        nodes
    }

    /// The node `end` names, `None` for one that is closed, retired or not
    /// established, and for an end that is not the MIDI's.
    pub(crate) fn end_node(&self, end: &crate::SessionEnd) -> Option<NodeKey> {
        match end {
            crate::SessionEnd::MidiSync => Some(self.sync.0),
            #[cfg(feature = "midi-hardware")]
            crate::SessionEnd::MidiPort(id) => self.ports.node_of(*id),
            crate::SessionEnd::MidiSink(id) => self.sinks.node_of(*id),
            #[cfg(feature = "midi-network")]
            crate::SessionEnd::Peer(peer) => self.networks.peer_node(peer.network, &peer.identity),
            _ => None,
        }
    }

    /// The node `end` names as [`end_node`](Self::end_node) does, and a peer's
    /// node also while the peer is away: what a kept wire's edge ends at.
    pub(crate) fn held_end_node(&self, end: &crate::SessionEnd) -> Option<NodeKey> {
        match end {
            #[cfg(feature = "midi-network")]
            crate::SessionEnd::Peer(peer) => {
                self.networks.held_peer_node(peer.network, &peer.identity)
            }
            _ => self.end_node(end),
        }
    }

    /// A patch was applied: every clip and live input in `feeds` follows the node
    /// its key names now, and the route rules compile onto it.
    pub(crate) fn follow_declared<K: Ord + Clone, F: Float>(
        &self,
        feeds: &mut Feeds<K>,
        node_of: impl Fn(&K) -> Option<NodeKey>,
        graph: &mut Graph<F>,
    ) {
        feeds.refeed(&node_of, graph);
        self.compile_feeds_for(feeds, node_of, graph);
    }

    /// Compiles the session's own routes onto every input node, unless a host
    /// declares them.
    pub(crate) fn compile_feeds_for<K: Ord + Clone, F: Float>(
        &self,
        feeds: &Feeds<K>,
        node_of: impl Fn(&K) -> Option<NodeKey>,
        graph: &mut Graph<F>,
    ) {
        if !self.host_routes {
            feeds.compile_session_feeds(node_of, graph, self.input_ports, &self.input_nodes());
        }
    }

    /// `Phase::Poll`, for the network endpoints: reads what their links queued and
    /// reports it into `out`. Whether the graph was edited, which is also whether
    /// the set of input nodes changed: the caller compiles the routes again, once
    /// with the devices' changes.
    pub(crate) fn midi_network_phase<F: Float>(
        &mut self,
        graph: &mut Graph<F>,
        out: &mut Vec<crate::SessionEvent<tutti_graph::NodeKey>>,
    ) -> bool {
        let edited = self
            .networks
            .poll(graph, &self.mpe.host, self.input_ports, out);
        // A peer that joined hears what the output has said, and it alone: the
        // peers already listening heard it as it was sent.
        for joined in self.networks.take_joined() {
            self.sinks.catch_up(&joined);
        }
        for (sink, n) in self.networks.take_refused() {
            self.sinks.refuse(sink, n);
        }
        edited
    }

    /// The timing of a drain at `now`, from the engine's block clock: `None`
    /// offline.
    pub(crate) fn output_timing(&self, now: Instant) -> Option<OutputTiming> {
        self.output_clock
            .as_ref()
            .map(|source| source.timing(self.output_latency.0.current(), now))
    }

    /// The cell of the outputs' latency, for the value table.
    pub(crate) fn output_latency_cell(&self) -> Arc<crate::value::Cell<OutputLatency>> {
        Arc::clone(&self.output_latency.0)
    }

    /// The terms every output's events are timed by; `None` offline.
    fn output_terms(&self) -> Option<OutputTerms> {
        let source = self.output_clock.as_ref()?;
        Some(OutputTerms {
            audio_output: source.audio_output(),
            latency: self.output_latency.0.current(),
        })
    }

    /// How long after its frame the outputs send an event ([`OutputTerms::net_delay`]);
    /// zero offline, where every event is sent at once.
    pub(crate) fn output_delay(&self) -> tutti_units::Seconds {
        self.output_terms()
            .map_or(tutti_units::Seconds::ZERO, |terms| terms.net_delay())
    }

    /// Ends the follower in `slot` if its source was the session's own output
    /// or its input node is gone, else reopens its taps at the graph's rate.
    /// Whether the graph was edited.
    fn settle<T: Following, F: Float>(
        slot: &mut Option<T>,
        cx: &FollowCx<'_>,
        graph: &mut Graph<F>,
        out: &mut Vec<crate::SessionEvent<tutti_graph::NodeKey>>,
    ) -> bool {
        let Some(follower) = slot.as_mut() else {
            return false;
        };
        let kind = follower.kind();
        let hearing = follower.hearing();
        let cause = if hearing.looped() {
            Some(UnfollowCause::Loop)
        } else if hearing.source_gone() {
            Some(UnfollowCause::InputGone)
        } else {
            None
        };
        let Some(cause) = cause else {
            return hearing.reopen(graph);
        };
        *slot = None;
        cx.end(kind, cause, out);
        false
    }

    /// `Phase::Poll`, for the MIDI clock the session follows: reads its tap,
    /// publishes the tempo it fit and reports its lock into `out`. What it asks
    /// of the transport, in order, for the caller to send; and whether the graph
    /// was edited, which the caller commits.
    pub(crate) fn clock_phase<F: Float>(
        &mut self,
        cx: &FollowCx<'_>,
        graph: &mut Graph<F>,
        out: &mut Vec<crate::SessionEvent<tutti_graph::NodeKey>>,
    ) -> (Vec<Placed>, bool) {
        let Some(clock) = self.clock.as_mut() else {
            return (Vec::new(), false);
        };
        let actions = clock.heard(cx, out);
        (actions, Self::settle(&mut self.clock, cx, graph, out))
    }

    /// `Phase::Poll`, for the Machine Control the session follows: reads its
    /// tap, reports what it did not act on into `out`. What it asks of the
    /// transport, in order, for the caller to send; and whether the graph was
    /// edited, which the caller commits.
    pub(crate) fn machine_phase<F: Float>(
        &mut self,
        cx: &FollowCx<'_>,
        graph: &mut Graph<F>,
        out: &mut Vec<crate::SessionEvent<tutti_graph::NodeKey>>,
    ) -> (Vec<Placed>, bool) {
        let Some(machine) = self.machine.as_mut() else {
            return (Vec::new(), false);
        };
        let actions = machine
            .heard(cx, out)
            .into_iter()
            .map(ClockAction::at_next_block)
            .collect();
        (actions, Self::settle(&mut self.machine, cx, graph, out))
    }

    /// `Phase::Poll`, for the tempo the session follows: reports what
    /// `unfollow_tempo` queued, reads the follower's tap and applies what it
    /// heard (the project's tempo map and meter, overlaid at the next block
    /// start; see `midi_follow`). Whether the graph was edited, which the
    /// caller commits.
    pub(crate) fn follow_phase<F: Float>(
        &mut self,
        cx: &FollowCx<'_>,
        graph: &mut Graph<F>,
        out: &mut Vec<crate::SessionEvent<tutti_graph::NodeKey>>,
    ) -> bool {
        out.extend(self.follow_events.drain(..).map(Into::into));
        let Some(follow) = self.follow.as_mut() else {
            return false;
        };
        // What the tap holds is read at the scale it was opened at, then the
        // tap is reopened if the graph has been re-prepared at another rate.
        let heard = follow.heard(cx);
        cx.apply(&heard, out);
        Self::settle(&mut self.follow, cx, graph, out)
    }

    /// The outputs' taps are on one scale of frames, the rate they were opened
    /// at: when the graph has been re-prepared at another, drains the old
    /// readers and reopens those taps (and no other: a caller's own are the
    /// caller's). Whether any reopened; the graph is then edited and the next
    /// commit compiles the new taps.
    pub(crate) fn follow_rate<F: Float>(&mut self, graph: &mut Graph<F>, now: Instant) -> bool {
        let timing = self.output_timing(now);
        let sinks = self.sinks.reopen(graph, timing.as_ref());
        let ports = self.ports.reopen(graph, timing.as_ref());
        sinks || ports
    }

    /// How a sweep outside an update times what it sends: by the `now` of the
    /// last update, so it is placed as that update's drain would have been;
    /// `None` before any update, and what is sent then goes at once.
    pub(crate) fn sweep_timing(&self) -> Option<OutputTiming> {
        self.last_now.and_then(|now| self.output_timing(now))
    }

    /// `Phase::MidiOut`: drains every output's tap to its device or sink.
    /// Whether the graph was edited.
    pub(crate) fn midi_out_phase<F: Float>(&mut self, graph: &mut Graph<F>, now: Instant) -> bool {
        self.last_now = Some(now);
        let timing = self.output_timing(now);
        let mut edited = self.sinks.drain(graph, timing.as_ref());
        edited |= self.ports.drain_outputs(graph, timing.as_ref());
        edited
    }
}

/// Reads `tap` dry and routes what it held to `out` (with none, the events are
/// counted as refused), each event on its frame. The events the tap had no room
/// for ([`EventTapReader::take_lost`]) are counted lost, and those that did not
/// go refused, in `losses`. Every event is folded into `record` first
/// ([`route_drain`]).
pub(crate) fn drain_events<D: Destination>(
    tap: &mut EventTapReader,
    out: Option<&mut UmpOut<D>>,
    record: &mut Record,
    losses: &mut LossWriters,
    timing: Option<&OutputTiming>,
) {
    let mut events = [TapEvent {
        frame: Frame::ZERO,
        ump: Ump([0; 4]),
    }; DRAIN_CHUNK];
    route_drain(out, record, losses, timing, |push| {
        loop {
            let n = tap.pop_into(&mut events);
            for e in &events[..n] {
                push(e.frame, e.ump);
            }
            if n < DRAIN_CHUNK {
                break;
            }
        }
    });
    losses.lost(tap.take_lost());
}

/// Wires `inputs`' ports as `rules` route them (`tutti_midi_runtime::compile_routes`)
/// to the sinks `resolve` names, replacing every route before: the ports of
/// every input node feed each sink their rule gives ports, so devices merge in
/// the sink's event fan-in. A target `resolve` maps to no node, or to one not in
/// the graph, takes nothing (and still covers its rule's ports): a host's table
/// may name a target it has not made yet or has removed, so this is the one
/// place a missing target is skipped, not refused. A sink fed
/// before and not now is unwired.
fn compile_feeds<'r, T: Copy + Ord + 'r, F: Float>(
    graph: &mut Graph<F>,
    layout: MidiInputPorts,
    inputs: &[NodeKey],
    rules: impl IntoIterator<Item = &'r MidiRouteRule<T>>,
    fallback: Option<T>,
    resolve: impl Fn(T) -> Option<NodeKey>,
) {
    let ports = compile_routes(
        layout,
        inputs,
        rules.into_iter().filter(|r| r.enabled).map(|r| RouteRule {
            group: r.group,
            channel: r.channel,
            targets: &r.targets,
        }),
        fallback,
    );
    let mut wanted: BTreeMap<NodeKey, Vec<EventOutputPort>> = BTreeMap::new();
    for (target, ports) in ports {
        let Some(sink) = resolve(target).filter(|&n| graph.contains(n)) else {
            continue;
        };
        wanted.entry(sink).or_default().extend(ports);
    }
    let stale: Vec<NodeKey> = graph
        .feed_sinks(Feeder::Routes)
        .map(|(sink, _)| sink)
        .filter(|sink| !wanted.contains_key(sink))
        .collect();
    for fed in stale {
        let unfed = graph.set_feed(fed, Feeder::Routes, Vec::new());
        debug_assert!(unfed.is_ok(), "the sink is in the graph");
    }
    for (sink, mut sources) in wanted {
        sources.sort();
        sources.dedup();
        // `wanted` holds only sinks in the graph.
        let fed = graph.set_feed(sink, Feeder::Routes, sources);
        debug_assert!(fed.is_ok(), "the sink is in the graph");
    }
}

/// The node an app key names, as the last patch declared it. `Midi` reads it
/// through this trait because naming `Kept` itself would close a module cycle
/// between the patch and the session's MIDI.
pub(crate) trait KeyNodes<K>: std::fmt::Debug {
    /// The node `key` names, `None` for a key the last patch did not declare.
    fn node(&self, key: &K) -> Option<NodeKey>;
}

impl<K: Ord + std::fmt::Debug, F: PatchFloat> KeyNodes<K> for Kept<K, F> {
    fn node(&self, key: &K) -> Option<NodeKey> {
        self.get(key, Role::Node)
    }
}

/// The session's MIDI: live inputs, clips, the hardware
/// input's routes and the outputs. [`Session::midi`](crate::Session::midi)
/// hands it out; what it edits goes out with the next update's commit.
#[derive(Debug)]
pub struct Midi<'a, K, F: PatchFloat = f32> {
    pub(crate) graph: &'a mut Graph<F>,
    pub(crate) state: &'a mut MidiState,
    /// What the session feeds into the app's nodes, by key.
    pub(crate) feeds: &'a mut Feeds<K>,
    /// The nodes the last patch declared: how a key names its node.
    pub(crate) kept: &'a dyn KeyNodes<K>,
    /// The transport's settings (the tempo map a follower publishes).
    pub(crate) settings: &'a tutti_timeline::TransportSettings,
    /// The project meter a follower publishes.
    pub(crate) meter: tutti_timeline::ProjectMeter,
    /// The base of the tempo and the meter a follower steps.
    pub(crate) bases: crate::value::Bases,
    /// The session's executor, which a file load runs on.
    pub(crate) executor: tutti_platform::WeakExecutor,
    /// The OS MIDI layer, when the builder opened it.
    #[cfg(feature = "midi-hardware")]
    pub(crate) io: Option<std::sync::MutexGuard<'a, tutti_midi_hardware::MidiSession>>,
    /// The link the layer is locked through: its bell and port table.
    #[cfg(feature = "midi-hardware")]
    pub(crate) link: Option<&'a crate::midi_link::MidiLink>,
}

impl<K: AppKey, F: PatchFloat> Midi<'_, K, F> {
    /// Retires the ports and sinks whose handles were all dropped, and ends the
    /// ones the graph has rendered past. An input leaves through
    /// [`Ports::retire`](crate::midi_port::Ports), which `update`'s poll runs as
    /// well; an output or a sink through the sweep `update`'s `Phase::MidiOut`
    /// runs as well. Each stays, its tap drained into its device or sink, until
    /// the graph has rendered past the drop, so what was queued before the drop
    /// is sent; then its node is taken out and its device or sink closes. A
    /// device an output of the session still holds is the exception: opening it
    /// again ends that output at once (what the graph has not rendered is lost).
    /// A sink has no such release.
    ///
    /// **A session that renders no block keeps what it retires**: the node
    /// stays, with the device connection or the sink's `Arc<dyn MidiOut>`,
    /// until blocks render, the device is opened again, or the session drops.
    /// The drain is timed by the
    /// `now` of the last `update`, so it is placed as that update's drain would
    /// have been; before any `update` there is no output clock and it is sent at
    /// once.
    ///
    /// The graph edits go uncommitted here: the next `update` commits them.
    pub(crate) fn close_dropped(&mut self) {
        let timing = self.state.sweep_timing();
        // The sweeps' `edited` results are not read: the graph is edited in
        // place, and the next `update` commits it.
        let _ = self.state.sinks.close_dropped(self.graph, timing.as_ref());
        let _ = self
            .state
            .ports
            .close_dropped_outputs(self.graph, timing.as_ref());
        #[cfg(feature = "midi-hardware")]
        if let Some(io) = self.io.as_deref_mut() {
            let edits = self.state.ports.retire(io, self.graph);
            if edits.routes {
                self.compile_session_routes();
            }
        }
    }

    /// The node `key` names, if it takes MIDI: it is declared, with an event
    /// input.
    fn takes_midi(&self, key: &K) -> Result<NodeKey, K> {
        self.kept
            .node(key)
            .filter(|&node| self.graph.node_event_inputs(node).is_ok_and(|n| n > 0))
            .ok_or_else(|| MidiError::NoEventInput(key.clone()))
    }

    // --- Live input ---

    /// Returns the keys of `target`'s live input: an event inlet fed into the
    /// main event input of **any node that takes MIDI** that is not an
    /// instrument of the session (a plugin effect, a modulator, your own
    /// node), for a keyboard, a preview or an all-notes-off the host sends.
    /// What is sent plays from the next block
    /// ([`Stamp::NextBlock`](tutti_graph::Stamp::NextBlock)) or on a frame of
    /// the engine's clock.
    ///
    /// **An instrument has its keys already**: one declared as an
    /// [`InstrumentDecl`](crate::InstrumentDecl) or made by
    /// [`Session::instrument`](crate::Session::instrument) is played through
    /// [`InstrumentHandle::keys_mut`](crate::InstrumentHandle::keys_mut), and
    /// asking for its input here is refused, so an instrument never has two
    /// live inlets.
    ///
    /// Like the handle's, these keys are a performance: they play in the live
    /// graph and reach the device output, and a bounce does not contain them
    /// (an event inlet's fork is silent). Notes an export must hold are a
    /// clip ([`play_clip`](Self::play_clip)).
    ///
    /// A target has one live input and its keys are the inlet's one
    /// producer: they are handed out once. [`tap`](Self::tap) records what
    /// they play. The input follows `target` when a patch declares it again as
    /// another node, and goes with it when a patch drops it: the keys then
    /// count what they push as lost.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoEventInput`] when `target` is not declared or takes no
    /// MIDI; [`MidiError::InstrumentKeys`] when `target` is an instrument
    /// with a handle; [`MidiError::InputTaken`] when the keys were handed out
    /// already.
    pub fn input(&mut self, target: &K) -> Result<MidiKeys, K> {
        self.live_inlet(target)?;
        self.feeds
            .live
            .get_mut(target)
            .and_then(|live| live.keys.take())
            .ok_or_else(|| MidiError::InputTaken(target.clone()))
    }

    /// The queue the handle of instrument `node` plays through, if it has a
    /// handle.
    fn instrument_queue(&self, node: NodeKey) -> Option<NodeKey> {
        self.graph
            .feed(node, Feeder::Instrument)
            .ok()?
            .first()
            .map(|port| port.node())
    }

    /// The node of `target`'s live input, opened with its keys held if it has
    /// none.
    fn live_inlet(&mut self, target: &K) -> Result<NodeKey, K> {
        let node = self.takes_midi(target)?;
        if let Some(live) = self.feeds.live.get(target) {
            return Ok(live.node);
        }
        if self.instrument_queue(node).is_some() {
            return Err(MidiError::InstrumentKeys(target.clone()));
        }
        let (inlet, keys) = open_keys(self.graph);
        let inlet = inlet.erase();
        self.graph
            .set_feed(
                node,
                Feeder::LiveInput,
                vec![EventOutputPort::new(inlet, 0)],
            )
            .map_err(|_| MidiError::NoEventInput(target.clone()))?;
        self.feeds.live.insert(
            target.clone(),
            Live {
                node: inlet,
                keys: Some(keys),
            },
        );
        Ok(inlet)
    }

    // --- Clips ---

    /// Plays `events` on `target` through its clip, `at` the beat the
    /// events' beat 0 lands on: the clip it has, its events replaced in place
    /// (which ends the notes the old events left sounding), or a new
    /// [`MidiClipNode`] fed into its event input. A target has one clip,
    /// emptied with [`stop_clip`](Self::stop_clip).
    ///
    /// The events are [`TimedMidiEvent`]s, positioned in beats from the
    /// clip's own start, in any order; the `packets` of a file's
    /// [`MetricalView::timeline`](tutti_midi_file::MetricalView::timeline) are
    /// the `(Beat, Ump)` pairs they are built from, and
    /// a loaded file's tracks are played with [`play_track`](Self::play_track). The clip reads its
    /// block's `Env`, so a note lands on its frame through seeks and loop
    /// wraps, and **a bounce contains it**: an export forks the clip with its
    /// target, where the keys of a live input are not in one.
    ///
    /// A clip built here has no header: a loaded Clip File's configuration
    /// header plays only with [`play_track`](Self::play_track), which keeps it.
    ///
    /// **A clip does not loop itself**: it plays on the transport's timeline,
    /// so a repeat is the transport's loop
    /// (`session.transport_handle().looping()`) over the beats it
    /// occupies. The clip follows `target` when a patch declares it again as
    /// another node, and goes with it when a patch drops it.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // The melody's beats 0..4, played from bar 3 of 4/4.
    /// session.midi().play_clip(&"synth", Beat::new(8.0), melody)?;
    /// ```
    ///
    /// # Errors
    ///
    /// [`MidiError::NoEventInput`] when `target` is not declared or takes
    /// no MIDI; [`MidiError::BeatNotFinite`] when `at`, or an event moved by
    /// it, is not a finite beat (nothing changes); [`MidiError::ClipEvents`]
    /// when the target's clip cannot be written (nothing changes).
    pub fn play_clip(
        &mut self,
        target: &K,
        at: Beat,
        events: impl IntoIterator<Item = TimedMidiEvent>,
    ) -> Result<(), K> {
        let node = self.takes_midi(target)?;
        if !at.get().is_finite() {
            return Err(MidiError::BeatNotFinite(at));
        }
        let by = BeatDuration::new(at.get());
        let events = events
            .into_iter()
            .map(|e| e.shifted(by).ok_or(MidiError::BeatNotFinite(at)))
            .collect::<Result<Vec<_>, K>>()?;
        let events: Arc<ClipEvents> = Arc::new(events.into_iter().collect());
        self.install_clip(target, node, events)
    }

    /// Plays the clip `events` on `target`, whose node `node` takes MIDI: the
    /// clip it has, replaced in place, or a new one fed into its event input.
    fn install_clip(
        &mut self,
        target: &K,
        node: NodeKey,
        events: Arc<ClipEvents>,
    ) -> Result<(), K> {
        let transform = match self.feeds.clips.get(target) {
            Some(clip) => {
                self.publish_clip(clip.clip, events)?;
                clip.transform
            }
            None => {
                let clip = self
                    .graph
                    .add(MidiClipNode::from(MidiClipConfig::default()));
                // A clip that cannot take its events is not left in the
                // graph.
                if let Err(refused) = self.publish_clip(clip.erase(), events) {
                    // `remove` fails only for a key not in the graph, and
                    // this one was added above.
                    let removed = self.graph.remove(clip);
                    debug_assert!(removed.is_ok(), "the clip just added is in the graph");
                    return Err(refused);
                }
                let clip = clip.erase();
                // The clip's MIDI is classic MPE until the transform says
                // otherwise: it is the one holder of the zones.
                let transform = self.graph.add(NodeConfig::<F>::build(
                    &MpeTransformConfig::new(),
                    self.state.host_values(),
                ));
                let transform = transform.erase();
                // The transform was just added, so it is in the graph.
                let fed = self.graph.set_feed(
                    transform,
                    Feeder::Sequencer,
                    vec![EventOutputPort::new(clip, 0)],
                );
                debug_assert!(fed.is_ok(), "the transform just added is in the graph");
                self.feeds
                    .clips
                    .insert(target.clone(), Clip { clip, transform });
                transform
            }
        };
        // Set on every call: `set_feed` leaves an unchanged feed (and the
        // edit flag) alone.
        self.graph
            .set_feed(
                node,
                Feeder::Sequencer,
                vec![EventOutputPort::new(transform, 0)],
            )
            .map_err(|_| MidiError::NoEventInput(target.clone()))?;
        Ok(())
    }

    /// Plays a loaded track on `target` through its clip: its events from
    /// the transport's beat 0, with [`play_clip`](Self::play_clip)'s clip,
    /// looping and bounce behaviour. The clip starts at its own beats; a
    /// caller who wants an offset rebuilds the events and uses `play_clip`. The track is the one
    /// [`load_midi`](Self::load_midi) returned
    /// ([`LoadedMidi::track`](crate::LoadedMidi::track)); its events are built
    /// already, so this publishes a shared value and converts nothing. A Clip
    /// File's configuration header is part of that value, sent where the clip
    /// starts.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoEventInput`] when `target` is not declared or takes
    /// no MIDI; [`MidiError::ClipEvents`] when the target's clip cannot be
    /// written (nothing changes).
    pub fn play_track(&mut self, target: &K, track: &crate::LoadedTrack) -> Result<(), K> {
        let node = self.takes_midi(target)?;
        self.install_clip(target, node, Arc::clone(&track.events))
    }

    /// Ends `target`'s clip: its events are emptied, which ends the notes it
    /// left sounding at the next block. The clip and its MPE transform stay,
    /// to play the next [`play_clip`](Self::play_clip) in place; they leave
    /// with the key's node.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoClip`] when `target` has none;
    /// [`MidiError::ClipEvents`] when the clip's events cannot be written (it
    /// is then left as it was).
    #[must_use = "a target with no clip is an error"]
    pub fn stop_clip(&mut self, target: &K) -> Result<(), K> {
        let clip = self
            .feeds
            .clips
            .get(target)
            .ok_or_else(|| MidiError::NoClip(target.clone()))?;
        self.publish_clip(clip.clip, ClipEvents::default())
    }

    /// Writes `events` as the events of `clip`.
    fn publish_clip(&self, clip: NodeKey, events: impl Into<Arc<ClipEvents>>) -> Result<(), K> {
        self.graph
            .value_table()
            .write(Key::<MidiClipNode>::new(clip).events().to(events.into()))
            .map_err(MidiError::ClipEvents)
    }

    /// Moves `from`'s clip to `to`, which hears it from now on and `from`
    /// hears no more. A target takes one clip: one `to` had is no longer fed.
    /// A live input moves with [`retarget_input`](Self::retarget_input).
    ///
    /// A key declared again as another node needs neither: its clip and live
    /// input follow it. This moves them between two keys.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoEventInput`] when `to` is not declared or takes no
    /// MIDI; [`MidiError::NoClip`] when `from` has no clip.
    pub fn retarget(&mut self, from: &K, to: &K) -> Result<(), K> {
        let node = self.takes_midi(to)?;
        let clip = self
            .feeds
            .clips
            .remove(from)
            .ok_or_else(|| MidiError::NoClip(from.clone()))?;
        self.refeed(clip.transform, node, Feeder::Sequencer);
        // What `to` had is fed no more: its clip and transform leave.
        if let Some(old) = self.feeds.clips.insert(to.clone(), clip) {
            let _ = self.graph.remove(old.clip);
            let _ = self.graph.remove(old.transform);
        }
        Ok(())
    }

    /// Moves the live input of `from` to `to`: the same inlet and keys, now
    /// playing `to`. A target takes one live input: one `to` had is no longer
    /// fed.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoEventInput`] when `to` is not declared or takes no
    /// MIDI; [`MidiError::NoLiveInput`] when `from` has no live input.
    pub fn retarget_input(&mut self, from: &K, to: &K) -> Result<(), K> {
        let node = self.takes_midi(to)?;
        let live = self
            .feeds
            .live
            .remove(from)
            .ok_or_else(|| MidiError::NoLiveInput(from.clone()))?;
        self.refeed(live.node, node, Feeder::LiveInput);
        if let Some(old) = self.feeds.live.insert(to.clone(), live) {
            let _ = self.graph.remove(old.node);
        }
        Ok(())
    }

    /// Moves the feed of `node`'s event output from the sink `feeder` feeds
    /// it into to `target`.
    fn refeed(&mut self, node: NodeKey, target: NodeKey, feeder: Feeder) {
        let source = EventOutputPort::new(node, 0);
        let old = self
            .graph
            .feed_sinks(feeder)
            .find_map(|(sink, fed)| fed.contains(&source).then_some(sink));
        if let Some(old) = old.filter(|&old| old != target) {
            // `old` is in the graph, as a feed names it.
            let unfed = self.graph.set_feed(old, feeder, Vec::new());
            debug_assert!(unfed.is_ok(), "the sink was just read");
        }
        // The callers checked `target` takes MIDI, so it is in the graph.
        let fed = self
            .graph
            .set_feed(target, feeder, vec![EventOutputPort::new(node, 0)]);
        debug_assert!(fed.is_ok(), "the target takes MIDI");
    }

    // --- Routes ---

    /// Adds a rule routing the hardware input to its targets. Returns its
    /// id, for [`unroute`](Self::unroute).
    ///
    /// The routes have one declarer: these rules and
    /// [`set_route_fallback`](Self::set_route_fallback), or a host's
    /// [`set_routes`](Self::set_routes).
    ///
    /// A target is a key: the rule feeds whatever node a patch declares under
    /// it. A rule whose target key a later patch drops takes nothing until a
    /// patch declares the key again.
    ///
    /// # Errors
    ///
    /// [`MidiError::TwoRouteDeclarers`] while a host's `set_routes` declares
    /// the routes, and [`MidiError::NoEventInput`] naming a target that is not
    /// declared or takes no MIDI. Nothing changes.
    pub fn route(&mut self, rule: MidiRouteRule<K>) -> Result<MidiRouteId, K> {
        self.own_may_declare()?;
        for target in &rule.targets {
            self.takes_midi(target)?;
        }
        let id = MidiRouteId::mint(&self.state.minted);
        self.feeds.rules.insert(id, rule);
        self.compile_session_routes();
        Ok(id)
    }

    /// Removes a rule [`route`](Self::route) added.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoSuchRoute`] when there is no rule `id` (removed already, or
    /// never added); nothing changes.
    pub fn unroute(&mut self, id: MidiRouteId) -> Result<(), K> {
        if self.feeds.rules.remove(&id).is_none() {
            return Err(MidiError::NoSuchRoute(id));
        }
        self.compile_session_routes();
        Ok(())
    }

    /// Where an event matching no rule goes, if anywhere: every port no
    /// rule covers. `None` (the default) drops unmatched events.
    ///
    /// # Errors
    ///
    /// [`MidiError::TwoRouteDeclarers`] while a host's
    /// [`set_routes`](Self::set_routes) declares the routes, and
    /// [`MidiError::NoEventInput`] naming a fallback that is not in the graph
    /// or takes no MIDI. Nothing changes.
    pub fn set_route_fallback(&mut self, fallback: Option<&K>) -> Result<(), K> {
        self.own_may_declare()?;
        if let Some(target) = fallback {
            self.takes_midi(target)?;
        }
        self.feeds.fallback = fallback.cloned();
        self.compile_session_routes();
        Ok(())
    }

    fn own_may_declare(&self) -> Result<(), K> {
        if self.state.host_routes {
            Err(MidiError::TwoRouteDeclarers(RouteDeclarer::Host))
        } else {
            Ok(())
        }
    }

    /// Compiles the session's own rules onto every input port.
    pub(crate) fn compile_session_routes(&mut self) {
        if self.state.host_routes {
            return;
        }
        let kept = self.kept;
        self.state
            .compile_feeds_for(self.feeds, |key| kept.node(key), self.graph);
    }

    /// Routes `input` (a `MidiInputNode`: one event output per channel and
    /// one for channelless messages, in each Group it hears) by `rules`, keyed by the host's own
    /// `T` and resolved to nodes through `resolve`, replacing every route
    /// before (the session's own rules included).
    ///
    /// A channel rule gives its targets that channel's port in its Group and
    /// the Group's channelless one, an any-channel rule all of them, several rules the
    /// union (`tutti_midi_runtime::compile_routes`); the fallback takes
    /// every port no armed rule covers. A target `resolve` maps to no node,
    /// or to one not in the graph, takes nothing (and still covers its
    /// rule's ports); one fed before and not now is unwired.
    ///
    /// The routes have one declarer: while this declares any rule or a
    /// fallback, the session's own [`route`](Self::route) and
    /// [`set_route_fallback`](Self::set_route_fallback) are refused; a call
    /// with neither hands the routes back.
    ///
    /// # Errors
    ///
    /// [`MidiError::TwoRouteDeclarers`] while the session's own rules or
    /// fallback are declared ([`unroute`](Self::unroute) them first), and
    /// [`MidiError::NotAnInput`] when `input` is not in the graph or has no event
    /// output. Nothing is changed. Those are the only refusals: any node with event
    /// outputs may be the source (a host's own `MidiInputNode`, or a stand-in
    /// that sends on the input layout's ports), because a host routes from
    /// sources the session did not make, so a port's input node is not required.
    pub fn set_routes<'r, T: Copy + Ord + 'r>(
        &mut self,
        input: impl Into<NodeKey>,
        rules: impl IntoIterator<Item = &'r MidiRouteRule<T>>,
        fallback: Option<T>,
        resolve: impl Fn(T) -> Option<NodeKey>,
    ) -> Result<(), K> {
        let input = input.into();
        if !self
            .graph
            .shape(input)
            .is_some_and(|shape| shape.event_out > 0)
        {
            return Err(MidiError::NotAnInput(input));
        }
        if !self.feeds.rules.is_empty() || self.feeds.fallback.is_some() {
            return Err(MidiError::TwoRouteDeclarers(RouteDeclarer::Session));
        }
        let rules: Vec<&MidiRouteRule<T>> = rules.into_iter().collect();
        self.state.host_routes = !rules.is_empty() || fallback.is_some();
        self.compile_routes(input, rules, fallback, resolve);
        Ok(())
    }

    /// `rules` onto `input`'s ports, replacing every route before (the
    /// session's own rules included).
    fn compile_routes<'r, T: Copy + Ord + 'r>(
        &mut self,
        input: NodeKey,
        rules: impl IntoIterator<Item = &'r MidiRouteRule<T>>,
        fallback: Option<T>,
        resolve: impl Fn(T) -> Option<NodeKey>,
    ) {
        let layout = self.state.input_ports;
        compile_feeds(self.graph, layout, &[input], rules, fallback, resolve);
    }

    // --- Tapping what is played ---

    /// Taps what is played into `target`: an event tap on the event output
    /// of the inlet that feeds it, which every note sent through its keys
    /// passes. For an instrument with a handle
    /// ([`InstrumentDecl`](crate::InstrumentDecl),
    /// [`Session::instrument`](crate::Session::instrument)) that inlet is the
    /// handle's own queue, so **what the handle's
    /// [`keys`](crate::InstrumentHandle::keys_mut) play is recorded**; any
    /// other target is tapped on the live input [`input`](Self::input)
    /// opened for it. A reader of
    /// `capacity` events (a non-note-off is refused once that many are held, a
    /// note-off is kept up to [`note_off_room`](tutti_graph::note_off_room) of
    /// it; both counted by [`EventTapReader::take_lost`]).
    ///
    /// Read it with [`EventTapReader::drain`] from a thread of your own. Each
    /// event's [`frame`](TapEvent::frame) is the frame of the graph's clock it
    /// was due on, as it left the inlet and before the target heard it; where
    /// a take places it on the timeline is
    /// [`TakeLatency::place`](crate::TakeLatency::place) (the frame minus the input and
    /// output latency and the inlet's lead, plus the user's trim).
    ///
    /// The tap is on **the keys' inlet only**: a clip ([`play_clip`](Self::play_clip))
    /// is already on the timeline, and notes a hardware input routes straight to
    /// `target` ([`route`](Self::route)) do not pass it. To record a
    /// hardware player, tap the input node's port with `Graph::taps`, or
    /// send what its device pushes through the keys.
    ///
    /// The tap is closed when its reader is dropped (the next
    /// [`Reclaim`](crate::Phase::Reclaim) phase) or with
    /// `Graph::taps().close_event`. A re-prepare at another rate reopens the
    /// session's own taps only (the outputs'); reopen this one with
    /// `Graph::taps().reopen_event`.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoEventInput`] when `target` is not declared or takes no MIDI,
    /// [`MidiError::NoLiveInput`] when it is no instrument and has no live input
    /// yet, and [`MidiError::Tap`] when the live input's port is gone from the graph.
    pub fn tap(
        &mut self,
        target: &K,
        capacity: tutti_graph::EventCapacity,
    ) -> Result<EventTapReader, K> {
        let node = self.takes_midi(target)?;
        let source = if let Some(queue) = self.instrument_queue(node) {
            queue
        } else {
            self.feeds
                .live
                .get(target)
                .map(|live| live.node)
                .ok_or_else(|| MidiError::NoLiveInput(target.clone()))?
        };
        self.graph
            .taps()
            .open_event(
                EventOutputPort::new(source, 0),
                EventTapOptions::new(capacity).align(tutti_graph::TapAlign::Raw),
            )
            .map_err(MidiError::Tap)
    }

    // --- Holding what is played ---

    /// Opens a [`HeldReader`](crate::HeldReader) on `instrument`'s main event input
    /// (event input 0): the keys and
    /// controllers held there, of everything it hears with every source
    /// merged. It rides an event tap of `capacity` events
    /// ([`EventCapacity`](tutti_graph::EventCapacity), as for
    /// [`tap`](Self::tap)); what the tap loses is counted in each
    /// [`update`](crate::HeldReader::update).
    ///
    /// The tap is closed when the reader is dropped (the next
    /// [`Reclaim`](crate::Phase::Reclaim) phase) or with
    /// `Graph::taps().close_event`; a re-prepare at another rate leaves the
    /// fold as it is.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoEventInput`] when `instrument` is not declared or has no
    /// event input; nothing is opened.
    pub fn held(
        &mut self,
        instrument: &K,
        capacity: tutti_graph::EventCapacity,
    ) -> Result<crate::HeldReader, K> {
        let node = self.takes_midi(instrument)?;
        self.graph
            .taps()
            .open_event(
                crate::EventInputPort::new(node, 0),
                EventTapOptions::new(capacity).align(tutti_graph::TapAlign::Raw),
            )
            .map(crate::HeldReader::new)
            .map_err(MidiError::Tap)
    }

    /// What the sync node sends and could not send: the app's way to switch
    /// Beat Clock, MTC and Machine Control on
    /// ([`messages`](tutti_midi_runtime::SyncOutControls::messages), off until
    /// set) and to read what it could not send
    /// ([`losses`](tutti_midi_runtime::SyncOutControls::losses): events past the
    /// node's port, positions no time code or Song Position names, Machine
    /// Control messages with no room).
    #[must_use]
    pub fn sync_controls(&self) -> std::sync::Arc<tutti_midi_runtime::SyncOutControls> {
        self.state.sync_controls()
    }

    // --- Following an outside tempo ---

    /// A tap on the channelless port of `group` of the input `end` names, for a
    /// follower to read.
    fn follow_tap(
        &mut self,
        end: &crate::SessionEnd,
        group: MidiGroup,
        capacity: tutti_graph::EventCapacity,
    ) -> Result<EventTapReader, K> {
        let input = self
            .state
            .end_node(end)
            .ok_or_else(|| MidiError::NoSuchEnd(end.clone()))?;
        let port = self
            .state
            .channelless_port(input, group)
            .ok_or(MidiError::GroupNotHeard(group))?;
        self.graph
            .taps()
            .open_event(
                port,
                EventTapOptions::new(capacity).align(tutti_graph::TapAlign::Raw),
            )
            .map_err(MidiError::Tap)
    }

    /// A tap on what the session's sync node sends, for a clock follower to tell
    /// its source from the session's own clock.
    fn sent_tap(&mut self) -> Result<EventTapReader, K> {
        let sync = self.state.sync.0;
        self.graph
            .taps()
            .open_event(
                EventOutputPort::new(sync, 0),
                EventTapOptions::new(CLOCK_TAP_CAPACITY).align(tutti_graph::TapAlign::Raw),
            )
            .map_err(MidiError::Tap)
    }

    /// Follows the tempo (and, if `follow.meter`, the time signature) the session's MIDI
    /// input's `follow.group` sends as Flex Data Set Tempo and Set Time Signature
    /// (M2-104 §7.5.3, §7.5.4): the session reads them from an event tap on
    /// that Group's channelless port in each
    /// [`Poll`](crate::Phase::Poll) phase and publishes them to the transport,
    /// reported as [`MidiEvent::TempoFollowed`] and [`MidiEvent::MeterFollowed`].
    /// **Off by default**: until this is called, a Flex tempo changes nothing.
    ///
    /// The source is Flex Set Tempo on one Group; MIDI Beat Clock and MIDI Time
    /// Code are followed by [`follow_clock`](Self::follow_clock).
    /// **It lays its steps over the app's maps; it does not replace them.**
    /// The tempo map and meter the app writes are the base: from the beat of
    /// each change, the map the engine uses is the base up to there and the
    /// live steps after, so a base point or ramp ahead of the playhead is not
    /// played while following (a ramp a step lands in is cut at its beat). A
    /// write to the tempo target while following lands in the base, and the
    /// published map is rebuilt over it; `get(tempo.effective())` reads the map
    /// the engine uses. [`unfollow_tempo`](Self::unfollow_tempo) publishes the
    /// base as it stands then.
    ///
    /// A change takes effect at the start of the next block (a meter at the next
    /// bar line at or after it), at the latest one block and one update after it
    /// was sent; a device that needs a tempo change on a beat sends it ahead,
    /// which Flex allows (a Flex message carries no time of its own). The
    /// transport's beat stays continuous when a publish lands late.
    ///
    /// **While it follows, the session's own clock output sends the followed
    /// tempo**: the sync node sends the map the transport plays, the base then
    /// the steps, on the frame the transport takes each step.
    ///
    /// **A source that is the session's own output ends the follower.** A Flex
    /// Set Tempo that the session's sync node sent (`flex`) and the followed
    /// input repeats within 50 ms (and the input's block) is an echo (a device's
    /// thru, a loopback port): the follower ends, [`MidiEvent::Unfollowed`] says
    /// [`UnfollowCause::Loop`], and the base is published again. **A peer that
    /// mirrors or repeats what the session sent within that window is taken for
    /// a loop and ends the follower too.** Without it the echo of a stale tempo
    /// would step the tempo back and forth.
    ///
    /// **One follower at a time**: following again replaces the first. The
    /// steps laid so far stay over the base, and the tempo in force stays until
    /// the new source sends one.
    ///
    /// **A follower whose input node is removed ends** at the
    /// [`Poll`](crate::Phase::Poll) after the removal is applied, once it has
    /// applied what its tap still held: it is dropped, the base maps are
    /// published again as [`unfollow_tempo`](Self::unfollow_tempo) does, and
    /// the update reports [`MidiEvent::Unfollowed`].
    ///
    /// # Errors
    ///
    /// [`MidiError::NoSuchEnd`] when `follow.input` is closed, or a peer not established,
    /// [`MidiError::GroupNotHeard`] for a Group the input does not hear,
    /// [`MidiError::Tap`] when the tap cannot open because the host removed the node, and
    /// [`MidiError::TempoSourceTaken`] while a Beat Clock
    /// [`follow_clock`](Self::follow_clock) publishes the tempo. Nothing changes.
    pub fn follow_tempo(&mut self, follow: FollowTempo) -> Result<(), K> {
        if self
            .state
            .clock
            .as_ref()
            .is_some_and(ClockFollow::owns_tempo)
        {
            return Err(MidiError::TempoSourceTaken);
        }
        let tap = self.follow_tap(follow.input(), follow.group(), FOLLOW_TAP_CAPACITY)?;
        let sent = self.sent_tap()?;
        let core = tutti_midi_runtime::TempoFollower::new(follow.group(), follow.follows_meter());
        self.state.follow = Some(Follow::new(core, tap, sent));
        Ok(())
    }

    /// Stops following ([`follow_tempo`](Self::follow_tempo)): publishes the
    /// app's tempo map and meter as they stand now, for the ones the follower
    /// stepped. The transport takes them at the next block at its current
    /// beat, so the playhead does not jump, and the tempo from there on is the
    /// base's. Reported as [`MidiEvent::Unfollowed`] by the next update.
    ///
    /// # Errors
    ///
    /// [`MidiError::NotFollowing`] when nothing is followed.
    pub fn unfollow_tempo(&mut self) -> Result<(), K> {
        self.state.follow.take().ok_or(MidiError::NotFollowing)?;
        let event = self.ended(FollowKind::Tempo);
        self.state.follow_events.push(event);
        Ok(())
    }

    // --- Following an outside clock ---

    /// Follows the MIDI clock `follow.kind` that the session's MIDI input's
    /// `follow.group` sends, and drives the transport with it. The session reads
    /// it from an event tap on that Group's channelless port in each
    /// [`Poll`](crate::Phase::Poll) phase. **Off by default**: until this is
    /// called, a Timing Clock or a Quarter Frame changes nothing.
    ///
    /// **[`ClockKind::BeatClock`]**:
    /// the tempo fit from the Timing Clocks' spacing is published into the
    /// tempo map as [`follow_tempo`](Self::follow_tempo)'s is (and reported as
    /// [`MidiEvent::TempoFollowed`]), Start plays from beat 0, Continue plays
    /// from where the source counted to, Stop stops, and a Song Position
    /// Pointer locates to its sixteenth notes (M1 pp.27 to 31).
    ///
    /// **[`ClockKind::Mtc`]**: the position
    /// Quarter Frames spell drives the playhead, `00:00:00:00` being beat 0 on
    /// the tempo map in force. The transport plays once the follower locks,
    /// locates when the source jumps, and a Full Message locates.
    ///
    /// **Lock** is reported as [`MidiEvent::ClockLocked`] and
    /// [`MidiEvent::ClockUnlocked`]; the rules and constants are those of
    /// `tutti_midi_runtime::BeatClockFollower` and `MtcFollower`. A source silent for its dropout
    /// unlocks and stops the transport it was rolling.
    ///
    /// A command is placed on the frame its message arrived on, 20 ms on, and
    /// never sooner than a declick past the next block (`At::Frame`), with the source's
    /// position advanced by the time since the message arrived, so a source that
    /// kept rolling is not trailed. **A Beat
    /// Clock follower steps the tempo map** over the app's base as
    /// `follow_tempo` does: a write to the tempo target lands in the base, and
    /// [`unfollow_clock`](Self::unfollow_clock) publishes the base as it
    /// stands then.
    ///
    /// **Drift is corrected.** In each poll while the transport rolls, the
    /// beat the source counts is compared with the beat the transport reaches
    /// at the next block ([`clock_error`](Self::clock_error)), and the tempo
    /// published is the fit trimmed to close the error in `BeatClockFollower::CATCH_UP`
    /// (4 seconds), by at most 2% of the fit. A trim goes into the map as any
    /// tempo does, a step of at least `BeatClockFollower::TEMPO_STEP` and one point
    /// a beat at most, so an error stays within `TEMPO_STEP * CATCH_UP / 60`
    /// (0.0067 beat) and the fit's noise. An error past `BeatClockFollower::SLIP` (a
    /// quarter of a beat) locates to the source's beat once and is reported as
    /// [`MidiEvent::ClockSlipped`]. MTC has no tempo to trim, and the same slip rule
    /// reads its time against the transport's at `MtcFollower::SLIP_FRAMES` (2
    /// frames). A source off nominal speed is followed by those locates alone; MTC
    /// running backward stops the transport ([`MidiEvent::ClockReversed`]).
    ///
    /// **The session's own clock output sends what the transport plays**: a
    /// followed tempo reaches the outputs on the frame the transport takes it,
    /// and a locate the follower makes is sent on as a Song Position or a Full
    /// Message.
    ///
    /// **A source that is the session's own output ends the follower.** A
    /// Start, Continue, Stop, Song Position or MTC Full Message that the
    /// session's sync node sent and the followed input repeats within 50 ms (and
    /// the input's block) is an echo, and so is a peer that mirrors or repeats
    /// what the session sent within that window: the follower ends with [`UnfollowCause::Loop`] (what the echo
    /// said is not applied) and the base is published again. Without it each
    /// echoed locate is a locate the session sends and hears again, at the
    /// message rate, and the trim of a Beat Clock follower closes the echo's
    /// lag a step at a time, down. **The limit**: a loop that returns only
    /// Timing Clocks and Quarter Frames, with the messages above filtered out
    /// on the way, is not found, because once locked a source's ticks and the
    /// session's carry the same tempo. A Beat Clock one trims the tempo down by
    /// the wire's lag a beat, at most 2% a step; an MTC one locates only past
    /// two frames of lag. [`clock_error`](Self::clock_error) shows it.
    ///
    /// **One clock at a time**: following again replaces the first.
    ///
    /// **A follower whose input node is removed ends** as
    /// [`follow_tempo`](Self::follow_tempo)'s does ([`MidiEvent::Unfollowed`]); a
    /// Beat Clock one frees the tempo for another follower.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoSuchEnd`] when `follow.input` is closed, or a peer not established,
    /// [`MidiError::GroupNotHeard`] for a Group the input does not hear,
    /// [`MidiError::Tap`] when the tap cannot open because the host removed the node, and
    /// [`MidiError::TempoSourceTaken`] for a Beat Clock follow while
    /// [`follow_tempo`](Self::follow_tempo) is active. Nothing changes.
    pub fn follow_clock(&mut self, follow: FollowClock) -> Result<(), K> {
        if follow.kind() == ClockKind::BeatClock && self.state.follow.is_some() {
            return Err(MidiError::TempoSourceTaken);
        }
        let tap = self.follow_tap(follow.input(), follow.group(), CLOCK_TAP_CAPACITY)?;
        let sent = self.sent_tap()?;
        // A second follow replaces the first; the base is published again
        // before the second steps it.
        if let Some(first) = self.state.clock.take()
            && first.owns_tempo()
        {
            self.release_maps();
        }
        self.state.clock = Some(ClockFollow::new(follow.kind(), tap, sent));
        Ok(())
    }

    /// The error of the clock the session follows: the source's position less
    /// the transport's, read at the last [`Poll`](crate::Phase::Poll) phase
    /// (positive when the transport is behind), in beats for Beat Clock and in
    /// seconds for MTC. `None` when no clock is followed, or the follower could
    /// not read one: not locked, not rolling, or a locate that has not landed
    /// yet.
    #[must_use]
    pub fn clock_error(&self) -> Option<ClockOffset> {
        self.state.clock.as_ref().and_then(ClockFollow::error)
    }

    /// Stops following ([`follow_clock`](Self::follow_clock)): the transport
    /// keeps the motion it had, and the app's tempo map and meter are
    /// published again for the ones a Beat Clock follower stepped. Reported as
    /// [`MidiEvent::Unfollowed`] by the next update.
    ///
    /// # Errors
    ///
    /// [`MidiError::NotFollowingClock`] when no clock is followed.
    pub fn unfollow_clock(&mut self) -> Result<(), K> {
        let clock = self
            .state
            .clock
            .take()
            .ok_or(MidiError::NotFollowingClock)?;
        let event = self.ended(FollowKind::Clock(clock.kind()));
        self.state.follow_events.push(event);
        Ok(())
    }

    /// Drops the steps a follower laid and publishes the base again, for the
    /// maps it stepped.
    fn release_maps(&self) {
        self.bases.release(self.settings, &self.meter);
    }

    /// An `unfollow_*` of `follower`: publishes the base again for the maps it
    /// stepped and returns the event for the next update.
    fn ended(&self, follower: FollowKind) -> MidiEvent {
        crate::midi_follow::ended(
            &self.bases,
            self.settings,
            &self.meter,
            follower,
            UnfollowCause::Requested,
        )
    }

    // --- Machine Control ---

    /// Follows the MIDI Machine Control (RP-013) commands the session's MIDI
    /// input's `follow.group` sends to `follow.device`, to a group it was
    /// assigned to or to the all-call, and drives the transport with them. The
    /// session reads them from an event tap on that Group's channelless port in
    /// each [`Poll`](crate::Phase::Poll) phase. **Off by default**: until this
    /// is called, a Machine Control command changes nothing.
    ///
    /// **A separate follower from [`follow_clock`](Self::follow_clock)**, not a
    /// kind of clock: MMC says what to do and carries neither a tempo nor a
    /// running position, so it owns no part of the tempo map and composes with
    /// an MTC or Beat Clock follower (MTC for the position, MMC for the
    /// buttons, as RP-013 p.76 describes). Each reads its own tap.
    ///
    /// STOP and PAUSE stop the transport, PLAY and DEFERRED PLAY play it, and
    /// LOCATE locates to its time code (`00:00:00:00` is beat 0 on the tempo map
    /// in force, as for MTC, and a drop-frame label is counted as SMPTE counts
    /// it). A LOCATE and a play in one message locate and then play. Every
    /// command is placed at the next block (`At::NextBlock`). A command the
    /// transport has no counterpart for is reported as
    /// [`MidiEvent::MachineControlIgnored`]; no response is sent. COMMAND SEGMENT
    /// strings are reassembled first, and a segment that does not belong is
    /// [`MidiEvent::MachineControlSegmentation`].
    ///
    /// **One at a time**: following again replaces the first, forgetting the
    /// groups it was assigned to.
    ///
    /// **A follower whose input node is removed ends**, reported as
    /// [`MidiEvent::Unfollowed`].
    ///
    /// **A source that is the session's own output ends the follower.** A
    /// Machine Control message that the session's sync node sent (`mmc`) and the
    /// followed input repeats within 50 ms (and the input's block) is an echo,
    /// and so is a peer that mirrors or repeats what the session sent within
    /// that window: the follower ends with [`UnfollowCause::Loop`], nothing the
    /// echo said is done, and the transport is left as it was.
    ///
    /// # Errors
    ///
    /// [`MidiError::NoSuchEnd`] when `follow.input` is closed, or a peer not established, and
    /// [`MidiError::GroupNotHeard`] for a Group the input does not hear, and
    /// [`MidiError::Tap`] when the tap cannot open because the host removed the node.
    /// Nothing changes.
    pub fn follow_machine_control(&mut self, follow: FollowMachineControl) -> Result<(), K> {
        let tap = self.follow_tap(follow.input(), follow.group(), MACHINE_TAP_CAPACITY)?;
        let sent = self.sent_tap()?;
        self.state.machine = Some(MachineFollow::new(
            tutti_midi_runtime::MachineControlFollower::new(follow.device()),
            tap,
            sent,
        ));
        Ok(())
    }

    /// Stops following Machine Control ([`follow_machine_control`](Self::follow_machine_control)):
    /// the transport keeps the motion it had. Reported as
    /// [`MidiEvent::Unfollowed`] by the next update.
    ///
    /// # Errors
    ///
    /// [`MidiError::NotFollowingMachineControl`] when nothing is followed.
    pub fn unfollow_machine_control(&mut self) -> Result<(), K> {
        self.state
            .machine
            .take()
            .ok_or(MidiError::NotFollowingMachineControl)?;
        let event = self.ended(FollowKind::MachineControl);
        self.state.follow_events.push(event);
        Ok(())
    }

    // --- Outputs ---

    /// Adds an output node to the graph and opens its tap: the node is fed by
    /// the session's sync node (every output carries it), and the tap is aligned to
    /// the outputs' time so MIDI leaves with the audio. What a host wires to
    /// the node's event input is read from the tap. The departure moves the node's
    /// generation on when its last handle drops.
    pub(crate) fn add_output_node(&mut self) -> (NodeKey, EventTapReader, Departure) {
        let (departure, generation) = Departure::new();
        let key = self.graph.add(tutti_graph::ForkByClone(
            tutti_midi_runtime::MidiOutNode::new().following(&generation),
        ));
        let node = key.erase();
        let sync = self.state.sync.0;
        // The node was just added, so it is in the graph.
        let fed = self
            .graph
            .set_feed(node, Feeder::Clock, vec![EventOutputPort::new(sync, 0)]);
        debug_assert!(fed.is_ok(), "the node just added is in the graph");
        let tap = self
            .graph
            .taps()
            .open_event(
                EventOutputPort::new(node, 0),
                EventTapOptions::new(MIDI_OUT_TAP_CAPACITY),
            )
            .expect("the output node is in the graph with its event output");
        (node, tap, departure)
    }

    /// The outputs' own latency and offset, a target of
    /// [`Session::set`](crate::Session::set): what a MIDI device takes to
    /// sound an event (it is sent that much earlier) and a trim on top
    /// (positive sends later), added to the terms every event is timed by
    /// ([`output_terms`](Self::output_terms)). A write applies from the next
    /// drain, to every sink and output port: it is one setting
    /// of the session, not an output's.
    #[must_use]
    pub const fn output_latency(&self) -> crate::OutputLatencyTarget {
        crate::OutputLatencyTarget::new()
    }

    /// The terms every output's events are timed by now: the audio
    /// output's latency as the device reports it (zero on a system clock, which
    /// has no device), and the output's own
    /// ([`output_latency`](Self::output_latency)). `None` on an offline
    /// session, which has no clock of its own and sends every event at once.
    ///
    /// **While [`is_complete`](OutputTerms::is_complete) is false the audio
    /// output's latency is not reported yet** (before the stream's first
    /// callback, and again after a restart): events are timed with the terms
    /// known, so they leave early by that latency.
    #[must_use]
    pub fn output_terms(&self) -> Option<OutputTerms> {
        self.state.output_terms()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tutti_fixtures::midi;
    use tutti_ump::MessageType;
    use tutti_units::SampleRate;

    /// **A device's inlet holds at least a second of a saturated MIDI 1.0
    /// cable** (MIDI 1.0 Detailed Specification, Hardware: a byte every 320
    /// microseconds, so a two-byte message every 640 at best): the figure of
    /// [`MIDI_INPUT_INLET_CAPACITY`], derived here from the spec's timing.
    /// An output's one cell keeps tap losses and refusals apart: the reader
    /// answers both, each in its own count.
    #[test]
    fn an_outputs_lost_and_refused_events_read_back_as_their_own_counts() {
        let (mut writers, readers) = loss_cells();
        writers.lost(3);
        writers.refused(2);
        writers.refused(1);
        assert_eq!(
            readers.get(),
            tutti_units::Losses::lost(3) + tutti_units::Losses::refused(3)
        );
    }

    #[cfg(feature = "midi-hardware")]
    #[test]
    fn the_inlet_holds_a_second_of_a_saturated_midi1_cable() {
        let shortest_message = Duration::from_micros(2 * 320);
        // 1,563 messages.
        let in_a_second = Duration::from_secs(1).as_micros() / shortest_message.as_micros() + 1;
        assert!(u128::from(MIDI_INPUT_INLET_CAPACITY.get()) >= in_a_second);
    }

    /// Counts what reached the wire. Stands in for a real OS endpoint so
    /// these tests run on every platform.
    struct CountingSink(Arc<AtomicUsize>);
    impl tutti_midi_runtime::MidiOut for CountingSink {
        fn queue_timed(&self, batch: &[tutti_midi_runtime::Outgoing]) -> tutti_midi_runtime::Taken {
            let events: Vec<tutti_graph::UmpAt> = batch.iter().map(|e| (e.at, e.ump)).collect();
            self.0.fetch_add(events.len(), Ordering::SeqCst);
            tutti_midi_runtime::Taken::within(batch, batch.len())
        }
    }

    fn out_with_counter(stamping: Stamping) -> (UmpOut<HostSink>, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let sink = HostSink::new(Arc::new(CountingSink(count.clone())), stamping);
        (UmpOut::new(sink, SampleRate::SR_48K), count)
    }

    fn note(offset: usize) -> UmpAt {
        (
            Offset::of(Samples::new(offset), Samples::new(512)),
            midi::note_on(MidiChannel::FIRST, 60, 0x8000),
        )
    }

    /// Both drains stamp through one stream, so the origin keeps climbing
    /// across them.
    #[test]
    fn both_producers_advance_one_origin() {
        let (mut out, _) = out_with_counter(Stamping::Jr);

        out.send_batch(&[note(511)]);
        assert_eq!(out.origin(), Frame::new(512), "one 512-frame block");

        out.send_batch(&[note(511)]);
        assert_eq!(
            out.origin(),
            Frame::new(1024),
            "the second producer continues from the first, it does not restart"
        );
    }

    /// **Stamping off must still send.** Stamping gates timestamps, not
    /// delivery: there is no second, unstamped transport to fall through
    /// to.
    #[test]
    fn stamping_disabled_still_delivers_events() {
        let (mut out, count) = out_with_counter(Stamping::Off);
        out.send_batch(&[note(0), note(1)]);
        assert_eq!(
            count.load(Ordering::SeqCst),
            2,
            "events must reach the sink with stamping off"
        );
        assert_eq!(
            out.origin(),
            Frame::new(0),
            "and the stream must not advance when it did not stamp"
        );
    }

    /// With stamping on, more messages reach the wire than were handed in
    /// (the JR Timestamp prefixes): what makes the test above non-vacuous.
    #[test]
    fn stamping_enabled_adds_timestamp_messages() {
        let (mut out, count) = out_with_counter(Stamping::Jr);
        out.send_batch(&[note(0)]);
        assert!(
            count.load(Ordering::SeqCst) > 1,
            "a stamped send carries its JR Timestamp prefix too, got {}",
            count.load(Ordering::SeqCst)
        );
    }

    /// An open output takes the batch whole: both events reach the sink and
    /// none is refused.
    #[test]
    fn sending_to_an_open_output_refuses_nothing() {
        let (mut out, count) = out_with_counter(Stamping::Off);
        let refused = out.send_frames(&[at(0), at(1)], None);
        assert_eq!(count.load(Ordering::SeqCst), 2, "both reached the sink");
        assert_eq!(refused, 0, "nothing was dropped");
    }

    /// An event on a frame of the graph's clock.
    fn at(frame: u64) -> (Frame, Ump) {
        (Frame::new(frame), note(0).1)
    }

    /// Keeps every batch it is handed.
    struct Recording(Arc<tutti_rt::Mutex<Vec<Vec<UmpAt>>>>);
    impl tutti_midi_runtime::MidiOut for Recording {
        fn queue_timed(&self, batch: &[tutti_midi_runtime::Outgoing]) -> tutti_midi_runtime::Taken {
            let events: Vec<tutti_graph::UmpAt> = batch.iter().map(|e| (e.at, e.ump)).collect();
            self.0.lock().push(events.to_vec());
            tutti_midi_runtime::Taken::within(batch, batch.len())
        }
    }

    /// **A batch is read as a block from its earliest frame to its last,
    /// inclusive.** Frames 1 000, 1 250 and 1 999 (given out of order) reach
    /// the sink as offsets 250, 0 and 999 of a 1 000-frame span, and a
    /// stamping output advances its origin by that span: 1 000 frames.
    #[test]
    fn a_batch_of_frames_is_a_block_from_its_first_frame() {
        let log = Arc::new(tutti_rt::Mutex::new(Vec::new()));
        let sink = |stamping| HostSink::new(Arc::new(Recording(log.clone())), stamping);
        let mut out = UmpOut::new(sink(Stamping::Off), SampleRate::SR_48K);
        out.send_frames(&[at(1_250), at(1_000), at(1_999)], None);
        let sent = log.lock().remove(0);
        let span = Samples::new(1_000);
        let offsets: Vec<_> = sent.iter().map(|e| e.0).collect();
        assert_eq!(
            offsets,
            [250, 0, 999].map(|o| Offset::of(Samples::new(o), span)),
            "each event's spacing from the earliest"
        );
        let mut out = UmpOut::new(sink(Stamping::Jr), SampleRate::SR_48K);
        let before = out.origin();
        out.send_frames(&[at(1_250), at(1_000), at(1_999)], None);
        assert_eq!(
            out.origin().since(before),
            Some(Samples::new(1_000)),
            "the span"
        );
    }

    /// **Events sharing a frame are sent at that frame's time, whichever
    /// event of the frame a send is looked up by.** The send time is a pure
    /// function of the frame, and an offset is the frame less the batch's
    /// first, so one offset names one frame and one time: three events on two
    /// frames, with stamping on, each go out at the time its own frame has.
    #[test]
    fn events_on_one_frame_share_that_frames_send_time() {
        let t0 = Instant::now() + Duration::from_secs(60);
        let (mut out, log) = timed_out(Stamping::Jr);
        let timing = timing_at(t0, OutputTerms::default());
        let map = timing.map.unwrap();
        out.send_frames(&[at(1_000), at(2_000), at(1_000)], Some(&timing));
        let sent = taken(&log);
        let notes: Vec<_> = sent.iter().filter(|e| e.ump == note(0).1).collect();
        assert_eq!(notes.len(), 3);
        for (note, frame) in notes.iter().zip([1_000, 2_000, 1_000]) {
            assert_eq!(
                note.send,
                SendAt::At(map.os_at(Frame::new(frame)).unwrap()),
                "frame {frame}"
            );
        }
    }

    /// Keeps every batch's events with the time each was sent at.
    struct Timed(Arc<tutti_rt::Mutex<Vec<Outgoing>>>);
    impl tutti_midi_runtime::MidiOut for Timed {
        fn queue_timed(&self, events: &[Outgoing]) -> tutti_midi_runtime::Taken {
            self.0.lock().extend_from_slice(events);
            tutti_midi_runtime::Taken::within(events, events.len())
        }
    }

    fn timing_at(t0: Instant, terms: OutputTerms) -> OutputTiming {
        OutputTiming {
            map: Some(ClockMap::new(
                SampleRate::SR_48K,
                tutti_midi_runtime::ClockReading::new(t0, Frame::ZERO),
            )),
            now: t0 - Duration::from_millis(10),
            terms,
        }
    }

    fn taken(log: &Arc<tutti_rt::Mutex<Vec<Outgoing>>>) -> Vec<Outgoing> {
        log.lock().clone()
    }

    fn timed_out(stamping: Stamping) -> (UmpOut<HostSink>, Arc<tutti_rt::Mutex<Vec<Outgoing>>>) {
        let log = Arc::new(tutti_rt::Mutex::new(Vec::new()));
        let sink = HostSink::new(Arc::new(Timed(log.clone())), stamping);
        let out = UmpOut::new(sink, SampleRate::SR_48K);
        (out, log)
    }

    /// **Events are sent at the instants their frames have, spaced as the
    /// frames are.** Ticks 1 000 frames apart at 48 kHz are 20.833 ms apart in
    /// `SendAt::At`, and the first is where the clock puts frame 1 000.
    #[test]
    fn frames_are_sent_at_their_instants_spaced_by_the_rate() {
        let t0 = Instant::now() + Duration::from_secs(60);
        let (mut out, log) = timed_out(Stamping::Off);
        let timing = timing_at(t0, OutputTerms::default());
        let refused = out.send_frames(&[at(1_000), at(2_000), at(3_000)], Some(&timing));
        assert_eq!(refused, 0);
        let sends: Vec<SendAt> = log.lock().iter().map(|e| e.send).collect();
        let SendAt::At(first) = sends[0] else {
            panic!("not scheduled: {sends:?}")
        };
        assert_eq!(Some(first), timing.map.unwrap().os_at(Frame::new(1_000)));
        // 1,000 frames at 48 kHz are 20.833 ms.
        let spacing = Duration::from_secs_f64(1_000.0 / 48_000.0);
        for pair in sends.windows(2) {
            let (SendAt::At(a), SendAt::At(b)) = (pair[0], pair[1]) else {
                panic!("not scheduled: {pair:?}")
            };
            let off = (b - a).abs_diff(spacing);
            assert!(off < Duration::from_micros(1), "{:?} off", off);
        }
    }

    /// **An output's offset shifts every event by exactly it**, and the audio
    /// latency and the device's go in as the plan says.
    #[test]
    fn the_terms_shift_every_event() {
        let t0 = Instant::now() + Duration::from_secs(60);
        let sent_with = |terms: OutputTerms| {
            let (mut out, log) = timed_out(Stamping::Off);
            out.send_frames(&[at(1_000), at(2_000)], Some(&timing_at(t0, terms)));
            taken(&log)
        };
        let base = sent_with(OutputTerms::default());
        let terms = OutputTerms {
            audio_output: Some(tutti_units::Seconds::new(0.03)),
            latency: OutputLatency::new(
                tutti_units::Seconds::new(0.005),
                tutti_midi_runtime::OutputOffset::new(tutti_units::Seconds::new(0.25)).unwrap(),
            )
            .unwrap(),
        };
        let shifted = sent_with(terms);
        for (a, b) in base.iter().zip(&shifted) {
            let (SendAt::At(a), SendAt::At(b)) = (a.send, b.send) else {
                panic!("not scheduled")
            };
            assert_eq!(b, a + Duration::from_millis(30 - 5 + 250));
        }
    }

    /// **A JR stamp is sent with its event**, so a stamping output schedules
    /// the pair together and the stamps keep the spacing.
    #[test]
    fn a_jr_stamp_is_sent_at_its_events_time() {
        let t0 = Instant::now() + Duration::from_secs(60);
        let (mut out, log) = timed_out(Stamping::Jr);
        let timing = timing_at(t0, OutputTerms::default());
        out.send_frames(&[at(1_000), at(2_000)], Some(&timing));
        let sent = log.lock().clone();
        let events: Vec<&Outgoing> = sent
            .iter()
            .filter(|e| e.ump == note(0).1 || e.ump.message_type() == MessageType::Utility)
            .collect();
        assert!(events.len() >= 4, "a stamp for each event");
        for pair in sent.windows(2) {
            if pair[0].ump.message_type() == MessageType::Utility && pair[1].ump == note(0).1 {
                assert_eq!(pair[0].send, pair[1].send, "a stamp rides with its event");
            }
        }
        assert!(
            sent.iter()
                .all(|e| matches!(e.send, SendAt::At(_))
                    || e.ump.message_type() == MessageType::Utility),
            "every note is scheduled"
        );
    }

    /// **An event beyond the cap is not sent and is reported refused**; one
    /// within it goes.
    #[test]
    fn an_event_beyond_the_cap_is_refused_and_counted() {
        let t0 = Instant::now() + Duration::from_secs(60);
        let (mut out, log) = timed_out(Stamping::Off);
        let timing = timing_at(t0, OutputTerms::default());
        let beyond = 48_000 * 3;
        let refused = out.send_frames(&[at(1_000), at(beyond)], Some(&timing));
        assert_eq!(refused, 1);
        assert_eq!(log.lock().len(), 1, "only the one within the cap");
    }

    /// With no timing, every event is sent at once, as before.
    #[test]
    fn without_timing_every_event_is_sent_now() {
        let (mut out, log) = timed_out(Stamping::Off);
        out.send_frames(&[at(1_000), at(2_000)], None);
        assert!(log.lock().iter().all(|e| e.send == SendAt::Now));
    }
}
