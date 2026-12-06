//! The MIDI nodes are event-only and declare `Cost::Light`. Declaring it changes only the parallel schedule: sibling
//! clip-to-output lanes pack into fewer tasks than undeclared ones, and on a
//! pool every event leaves on the frame the one-participant walk sends it on.

use tutti_graph::{
    Editor, EventCapacity, EventInletNode, Executor, OutputPort, PortSource, WorkerPool,
    testing::WireDeclared,
};

use std::sync::Arc;
use tutti_buffers::MaxBlock;

use crate::common;
use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    Cost, Cx, EventKind, ForkByClone, InEvents, Io, Node, NodeKey, Prepare, Shape, Status,
    TransportPosition, Unforkable,
};
use tutti_midi_runtime::{
    ClipEvents, HarmonyConfig, HarmonyNode, MidiClipConfig, MidiClipNode, MidiInputConfig, SyncOut,
    SyncOutConfig, TimedMidiEvent,
};
use tutti_ump::{Message, MidiChannel, NoteNumber, NoteVelocity, Ump, Voice2};
use tutti_units::{Beat, Bpm, SampleRate, Samples};

const SR: f64 = 48_000.0;
const BPM: f64 = 120.0;
const MAX_BLOCK: usize = 256;
/// Clip → out lanes, every node `Light`.
const LANES: u64 = 16;
/// Clip → recorder lanes, the recorder declaring nothing (`Heavy`), so the
/// plan still spreads.
const HEAVY: u64 = 2;

/// `node` as a node that declares nothing: the cost model's default.
struct Undeclared<N>(N);

impl<N: Node> Node for Undeclared<N> {
    fn shape(&self) -> Shape {
        self.0.shape().cost(Cost::Heavy)
    }
    fn prepare(&mut self, p: &Prepare) {
        self.0.prepare(p);
    }
    fn process(&mut self, cx: &Cx<'_>, io: Io<'_>) -> Status {
        self.0.process(cx, io)
    }
    fn reset(&mut self) {
        self.0.reset();
    }
}

/// `(absolute frame, packet)` of every MIDI event a recorder received.
type Seen = tutti_fixtures::Record<(u64, Ump)>;

/// Logs the MIDI on its event input; a silent mono output. Declares
/// nothing.
#[derive(Clone)]
struct Recorder(Seen);

impl Recorder {
    const SHAPE: Shape = Shape::source_unassigned(ChannelLayout::MONO).events(1, 0);
    const IN: InEvents = Self::SHAPE.event_input(0).expect("declared");
}

impl Node for Recorder {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let mut seen = self.0.lock().unwrap();
        for e in io.events(Self::IN) {
            if let EventKind::Midi(Ump(data)) = e.kind {
                seen.push((cx.env.frame.get() + u64::from(e.offset.get()), Ump(data)));
            }
        }
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// Notes every 1/50 beat for lane `k`, each lane a little later.
fn clip(k: u64) -> MidiClipNode {
    MidiClipNode::from(
        MidiClipConfig::default().events(ClipEvents::from_iter((0..20).map(|i| {
            TimedMidiEvent::new(
                Beat::new(0.02 * i as f64 + 0.000_3 * k as f64),
                Message::midi2(
                    MidiChannel::FIRST,
                    Voice2::note_on(NoteNumber::of((36 + k + i) as u8), NoteVelocity::MAX),
                ),
            )
            .unwrap()
        }))),
    )
}

/// [`LANES`] clips each under an event tap, and [`HEAVY`] clips each into a
/// recorder on a main output; on a pool of `workers` when more than one.
/// `declared`: the clips as shipped, or wrapped to declare nothing. The
/// taps' sinks and the recorders' logs.
fn graph(workers: usize, declared: bool) -> (Executor, Vec<common::Sink>, Vec<Seen>) {
    let (mut ed, mut exec) = Editor::new(Prepare::new(
        SampleRate::of(SR),
        MaxBlock::of(Samples::new(MAX_BLOCK)),
    ));
    if workers > 1 {
        exec.set_pool(Some(Arc::new(
            WorkerPool::builder()
                .num_threads(workers)
                .build()
                .expect("a worker pool"),
        )));
    }
    let (mut outs, mut seen, mut outputs) = (Vec::new(), Vec::new(), Vec::new());
    for k in 0..LANES + HEAVY {
        let (source, sink) = (NodeKey(100 + k), NodeKey(k + 1));
        if k >= LANES {
            ed.insert(source, "clip", clip(k));
            let log = tutti_fixtures::Record::new();
            ed.insert(sink, "recorder", ForkByClone(Recorder(log.clone())));
            seen.push(log);
            outputs.push(PortSource::Node(OutputPort::new(sink, 0)));
        } else if declared {
            ed.insert(source, "clip", clip(k));
            outs.push(common::sink(&mut ed, k + 1, &[(source.0, 0)]));
        } else {
            ed.insert(source, "clip", Unforkable(Undeclared(clip(k))));
            outs.push(common::sink(&mut ed, k + 1, &[(source.0, 0)]));
        }
        if k >= LANES {
            common::connect(&mut ed, source.0, sink.0);
        }
    }
    ed.wire_declared_outputs(outputs).unwrap();
    ed.commit().expect("commits");
    exec.apply_pending();
    ed.collect();
    (exec, outs, seen)
}

/// Blocks from one frame to the maximum, ragged, rolling from beat 0.
fn render(exec: &mut Executor) {
    let mut frame = 0usize;
    for i in 0..60 {
        let n = 1 + (i * 37) % MAX_BLOCK;
        let mut chunk = vec![vec![0.0f32; n]; HEAVY as usize];
        let mut outs: Vec<&mut [f32]> = chunk.iter_mut().map(Vec::as_mut_slice).collect();
        let beat = frame as f64 * BPM / 60.0 / SR;
        let t = TransportPosition::new(true, Bpm::of(BPM), Beat::new(beat), None);
        exec.process(n, &t, &[], &mut outs);
        frame += n;
    }
}

/// Everything the graph sent, by absolute frame: each tap's events (the
/// frame is the block's plus the offset, as the tap stamps it), then each
/// recorder's (it adds `Env::frame` itself).
fn sent(outs: &mut [common::Sink], seen: &[Seen]) -> Vec<Vec<(u64, [u32; 4])>> {
    let mut all: Vec<Vec<(u64, [u32; 4])>> = outs
        .iter_mut()
        .map(|o| {
            let mut buf = vec![(0, Ump([0; 4])); 1024];
            let n = o.poll_into(&mut buf);
            buf[..n].iter().map(|e| (u64::from(e.0), e.1.0)).collect()
        })
        .collect();
    all.extend(
        seen.iter()
            .map(|s| s.lock().unwrap().iter().map(|(f, e)| (*f, e.0)).collect()),
    );
    all
}

/// Every MIDI node is `Light`.
#[test]
fn every_midi_node_is_light() {
    assert_eq!(
        tutti_graph_node::Node::<f32>::shape(&clip(0)).cost,
        Cost::Light
    );
    assert_eq!(
        tutti_graph_node::Node::<f32>::shape(&HarmonyNode::from(HarmonyConfig::default())).cost,
        Cost::Light
    );
    assert_eq!(
        tutti_graph_node::Node::<f32>::shape(&SyncOut::from(SyncOutConfig::new(
            tutti_ump::MidiGroup::FIRST
        )))
        .cost,
        Cost::Light
    );
    assert_eq!(
        tutti_graph_node::Node::<f32>::shape(&EventInletNode::pair(EventCapacity::of(8)).0).cost,
        Cost::Light
    );
    assert_eq!(
        tutti_graph_node::Node::<f32>::shape(&common::input_node(MidiInputConfig::new(), None))
            .cost,
        Cost::Light
    );
}

/// Sixteen light clip → out lanes beside two heavy ones: the light lanes
/// pack into fewer tasks than the same lanes declaring nothing, the plan
/// spreads from a one-frame block, and on a pool of two and of four every
/// event is sent on the absolute frame the one-participant walk sends it on.
#[test]
#[cfg_attr(miri, ignore = "spawns a worker pool")]
fn light_lanes_pack_and_send_on_the_one_participant_frames() {
    let (declared, ..) = graph(4, true);
    let (undeclared, ..) = graph(4, false);
    let (plan, bare) = (
        declared.plan().expect("a plan"),
        undeclared.plan().expect("a plan"),
    );
    assert!(
        plan.tasks().len() < bare.tasks().len(),
        "declared {} tasks, undeclared {}",
        plan.tasks().len(),
        bare.tasks().len()
    );
    // Several tasks: every block below spreads on a pool, so the comparison
    // is never one participant against itself.
    assert!(plan.tasks().len() > 1, "{:?}", plan.tasks());

    let (mut exec, mut outs, seen) = graph(1, true);
    render(&mut exec);
    let serial = sent(&mut outs, &seen);
    assert!(serial.iter().all(|lane| !lane.is_empty()));
    for workers in [2, 4] {
        let (mut exec, mut outs, seen) = graph(workers, true);
        assert!(exec.is_parallel());
        render(&mut exec);
        assert_eq!(serial, sent(&mut outs, &seen), "{workers} workers");
    }
}
