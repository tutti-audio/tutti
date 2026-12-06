//! What the runtime's integration tests share: a test sink for MIDI leaving a
//! graph (one event tap per source port), a wire between two event nodes, and the
//! clock of a clip at 120 BPM and 48 kHz.

#![allow(dead_code)]

use tutti_fixtures::midi;
use tutti_graph::{
    Editor, EventEdge, EventInputPort, EventOutputPort, EventTapId, EventTapOptions,
    EventTapReader, TapAlign, TapEvent,
};
use tutti_graph_node::{HostValues, NodeConfig, NodeKey, TransportPosition};
use tutti_midi_protocol::MpeMode;
use tutti_midi_runtime::{
    HostedMpeTransform, MidiInputConfig, MidiInputNode, MpeTransformConfig, TimedMidiEvent,
};
use tutti_rt::Publisher;
use tutti_ump::{MidiChannel, Ump};
use tutti_units::{Beat, Bpm};

/// A host that lends `mode` as its MPE mode, or lends none.
pub(crate) fn host(mode: Option<&Publisher<MpeMode>>) -> HostValues {
    mode.map_or_else(HostValues::new, |mode| HostValues::new().provide(mode))
}

/// The input node of `config` over a host that lends `mode`, or none.
pub(crate) fn input_node(
    config: MidiInputConfig,
    mode: Option<&Publisher<MpeMode>>,
) -> MidiInputNode {
    NodeConfig::<f32>::build(&config, &host(mode))
}

/// The MPE transform over a host that lends `mode`, or none.
pub(crate) fn mpe_transform(mode: Option<&Publisher<MpeMode>>) -> HostedMpeTransform {
    NodeConfig::<f32>::build(&MpeTransformConfig::new(), &host(mode))
}

/// Frames in a beat at 120 BPM and 48 kHz, so a frame is exact in beats.
const FRAMES_PER_BEAT: f64 = 24_000.0;

/// The beat `frame` frames in.
pub(crate) fn beat_of(frame: u64) -> Beat {
    Beat::new(frame as f64 / FRAMES_PER_BEAT)
}

/// Rolling at 120 BPM from `frame`.
pub(crate) fn rolling(frame: u64) -> TransportPosition {
    TransportPosition::new(true, Bpm::of(120.0), beat_of(frame), None)
}

/// `event` on `frame`.
pub(crate) fn at(frame: u64, event: Ump) -> TimedMidiEvent {
    TimedMidiEvent::new(beat_of(frame), event).unwrap()
}

/// A full-velocity Note On of key `n` on the first Group and Channel.
pub(crate) fn on(n: u8) -> Ump {
    midi::note_on(MidiChannel::FIRST, n, 0xFFFF)
}

/// A Note Off of key `n` on the first Group and Channel.
pub(crate) fn off(n: u8) -> Ump {
    midi::note_off(MidiChannel::FIRST, n, 0)
}

/// Wires event output 0 of node `from` to event input 0 of node `to`.
pub(crate) fn connect(ed: &mut Editor, from: u64, to: u64) {
    ed.connect_events(
        EventInputPort::new(NodeKey(to), 0),
        EventEdge::Direct(EventOutputPort::new(NodeKey(from), 0)),
    )
    .unwrap();
}

/// The ring's capacity the deleted node had, in events.
const SINK_CAPACITY: tutti_graph::EventCapacity = tutti_graph::EventCapacity::of(1024);

/// The readers of the taps [`sink`] opened.
pub(crate) struct Sink {
    taps: Vec<EventTapReader>,
    lost: u64,
}

/// Opens a raw tap of [`SINK_CAPACITY`] on each `(node, port)` of `sources`,
/// ids `first_id` upward, and returns their readers as one sink. Every source
/// node is in `ed` already; commit after.
pub(crate) fn sink(ed: &mut Editor, first_id: u64, sources: &[(u64, u16)]) -> Sink {
    let taps = sources
        .iter()
        .zip(first_id..)
        .map(|(&(node, port), id)| {
            ed.open_event_tap(
                EventTapId::of(id),
                EventOutputPort::new(NodeKey(node), port),
                EventTapOptions::new(SINK_CAPACITY).align(TapAlign::Raw),
            )
            .expect("the source is in the graph")
        })
        .collect();
    Sink { taps, lost: 0 }
}

impl Sink {
    /// Pops up to `out.len()` events, tap by tap, oldest first within a tap;
    /// each stamp is the event's frame on the graph's clock, truncated to
    /// 32 bits as the node's was. Allocates nothing.
    pub(crate) fn poll_into(&mut self, out: &mut [(u32, Ump)]) -> usize {
        let mut n = 0;
        let mut chunk = [TapEvent {
            at: tutti_units::Moment::new(tutti_units::Frame::ZERO, tutti_units::SampleRate::SR_48K),
            ump: Ump([0; 4]),
        }; 64];
        for tap in &mut self.taps {
            while n < out.len() {
                let want = chunk.len().min(out.len() - n);
                let got = tap.pop_into(&mut chunk[..want]);
                for e in &chunk[..got] {
                    out[n] = (e.at.frame().get() as u32, e.ump);
                    n += 1;
                }
                if got < want {
                    break;
                }
            }
        }
        n
    }

    /// Events the taps refused for want of room, since the last call summed
    /// into the running total.
    pub(crate) fn dropped(&mut self) -> u64 {
        self.lost += self.taps.iter().map(EventTapReader::take_lost).sum::<u64>();
        self.lost
    }
}
