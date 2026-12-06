//! A placed clip enters on its frame (the frame is the source of truth)
//! — not a chunk late, and not a block late.
//!
//! At 90 BPM and 48 kHz a frame is 1/32 000 of a beat, which binary cannot
//! represent. A clock that accumulated its beat (`beat += beats_per_sample`)
//! would drift off frame 96 000's beat, which is exactly 3 (to
//! `2.999999999999891`), and a placement gate comparing beats
//! (`beat < start` → silent) would hold a clip placed at beat 3 silent past
//! its frame. Three properties, each pinned here:
//!
//! - the clocks count frames and derive the beat in closed form, so a node's
//!   `Env` reads beat 3 to the bit on frame 96 000, on every path;
//! - the gate asks whether playback has reached the start by frame
//!   (`TimelineSegment::reached_by`), so a start an ulp after the playhead's
//!   beat on its frame (two roundings of one musical position) still enters
//!   there;
//! - the voice reads the transport from its block's `Env`, per frame, so
//!   it enters on its frame wherever that falls in the block, not at the next
//!   64-frame boundary.
//!
//! A clip at beat 3, a constant wave: its first non-zero frame is exactly
//! 96 000 on every path a voice is driven by — live, the engine
//! (`Engine::new`) in 441-frame device blocks; offline, a graph rendered by
//! `render_graph` in 1023-frame blocks; and a node driven
//! by hand in 77-frame blocks. On none is 96 000 the first frame of a block
//! (a voice renders each block in one piece, seated at its first frame),
//! nor of a 64-frame piece of one, which voices rendered before their
//! scratch was sized from `Prepare::max_block`.

use tutti_graph::{Editor, OutputPort, PortSource, render_graph, testing::WireDeclared};
use tutti_sampler::testing::placed_config;

use tutti_buffers::Interleaved;
use tutti_buffers::{Planes, PlanesMut};
use tutti_sampler::VoiceWindow;

use std::sync::Arc;
use tutti_buffers::MaxBlock;

use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_buffers::Wave;
use tutti_engine::Engine;
use tutti_graph_node::{Cx, Env, Io, Node, NodeKey, Prepare, Shape, Status, TransportChanges};
use tutti_music::FrameClock;
use tutti_sampler::{SlotId, VoiceNodeConfig, VoicePool, VoicePoolConfig};
use tutti_tempo::TempoMap;
use tutti_timeline::{MotionCommand, OfflineTimeline, OfflineTimelineConfig, Transport};
use tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};

const SR: f64 = 48_000.0;
const TEMPO: Bpm = Bpm::of(90.0);
/// Where the clip starts, and the frame that is exactly that beat at 90 BPM:
/// 3 × 60 × 48 000 / 90.
const START: Beat = Beat::new(3.0);
const START_FRAME: usize = 96_000;
/// Rendered: past the start by a few device blocks.
const FRAMES: usize = 98_304;
/// The block lengths of the three paths: none puts 96 000 on a block's (or
/// a 64-frame piece's) first frame.
const DEVICE: usize = 441;
const OFFLINE: usize = 1023;
const HAND: usize = 77;

/// A pool with one voice placed at `start`, playing a constant (so its first
/// frame is already non-zero).
fn pool(start: Beat) -> VoicePool<f32> {
    let mut wave = Wave::new(1, SampleRate::of(SR));
    for _ in 0..SR as usize {
        wave.append(Interleaved::new(&[0.5], wave.layout()).unwrap())
            .unwrap();
    }
    let voice = VoiceNodeConfig::placed(placed_config(Arc::new(wave), VoiceWindow::from(start)))
        .expect("a finite gain");
    let config =
        VoicePoolConfig::new(ChannelLayout::STEREO).expect("stereo is a width a pool runs");
    VoicePool::from(config.row(SlotId(1), voice).expect("one row in a free key"))
}

/// A node that records the beat its block's `Env` gives the frame the clip
/// starts on: what the voice beside it reads there. No outputs.
struct Probe(tutti_fixtures::Shared<Option<Beat>>);

impl Node for Probe {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        if let Some(o) = cx.env.offset_of(Frame::new(START_FRAME as u64)) {
            *self.0.lock().expect("probe") = Some(cx.env.transport_at(o).beat());
        }
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// What a path rendered: the left channel, and the beat frame 96 000 read.
struct Run {
    left: Vec<f32>,
    read: Option<Beat>,
}

fn transport() -> Transport {
    let t = Transport::new(SampleRate::of(SR));
    t.settings().set_tempo(TEMPO);
    t
}

/// Render `FRAMES` of `engine` in [`DEVICE`]-frame device blocks, playing; the
/// left channel.
fn play(engine: &Engine, t: &Transport) -> Vec<f32> {
    t.motion().send(MotionCommand::Play).expect("room");
    let mut left = Vec::with_capacity(FRAMES);
    let mut buf = vec![0.0f32; DEVICE * 2];
    while left.len() < FRAMES {
        engine.process(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
        left.extend(buf.iter().step_by(2));
    }
    left
}

/// The pool on the outputs, and a probe beside it.
fn graph_with(
    pool: VoicePool<f32>,
    probe: tutti_fixtures::Shared<Option<Beat>>,
) -> (Editor, tutti_graph::Executor) {
    let (mut ed, exec) = Editor::new(Prepare::new(
        SampleRate::of(SR),
        MaxBlock::of(Samples::new(1024)),
    ));
    ed.insert(NodeKey(1), "voice", pool);
    ed.insert(
        NodeKey(2),
        "probe",
        tutti_graph_node::Unforkable(Probe(probe)),
    );
    ed.wire_declared_outputs(
        (0..2).map(|port| PortSource::Node(OutputPort::new(NodeKey(1), port))),
    )
    .unwrap();
    ed.commit().expect("commits");
    (ed, exec)
}

fn live_graph(start: Beat) -> Run {
    let t = transport();
    let probe = tutti_fixtures::Shared::default();
    let (mut ed, exec) = graph_with(pool(start), probe.clone());
    let engine = Engine::new(&t, &mut ed, exec).expect("within the limits");
    let left = play(&engine, &t);
    let read = *probe.lock().expect("probe");
    Run { left, read }
}

fn offline_graph(start: Beat) -> Run {
    let timeline = OfflineTimeline::new(&OfflineTimelineConfig {
        start_beat: Beat::new(0.0),
        tempo_map: Arc::new(TempoMap::constant(TEMPO).expect("a tempo")),
        sample_rate: SampleRate::of(SR),
        loop_range: None,
    });
    let probe = tutti_fixtures::Shared::default();
    let (_ed, mut exec) = graph_with(pool(start), probe.clone());
    let mut left = Vec::with_capacity(FRAMES);
    let (mut l, mut r) = (vec![0.0f32; OFFLINE], vec![0.0f32; OFFLINE]);
    while left.len() < FRAMES {
        render_graph(
            &timeline,
            &mut exec,
            Planes::default(),
            PlanesMut::new(&mut [&mut l[..], &mut r[..]]).unwrap(),
        );
        left.extend_from_slice(&l);
    }
    let read = *probe.lock().expect("probe");
    Run { left, read }
}

/// The pool driven by hand in [`HAND`]-frame blocks, its `Env` from a host frame
/// clock (counted, as an engine's).
fn manual(start: Beat) -> Run {
    let mut node = tutti_node_contract::prepared(pool(start), SampleRate::of(SR), HAND);
    let mut probe = Probe(tutti_fixtures::Shared::default());
    let mut host = FrameClock::new(Beat::new(0.0), TEMPO, SampleRate::of(SR));
    let mut left = Vec::with_capacity(FRAMES);
    while left.len() < FRAMES {
        let env = Env {
            frame: Frame::new(left.len() as u64),
            sample_rate: SampleRate::of(SR),
            block_len: Samples::new(HAND),
            transport: tutti_graph_node::TransportPosition::counted(
                true,
                TEMPO,
                host.origin(),
                None,
            ),
            changes: TransportChanges::NONE,
            play: tutti_graph_node::PlayClock::ZERO,
        };
        left.extend_from_slice(&tutti_fixtures::render_block(&mut node, &env)[0]);
        tutti_node_contract::drive_input(&mut probe, &env, Planes::default(), &[], &[]);
        host.advance(Samples::new(HAND), None);
    }
    let read = *probe.0.lock().expect("probe");
    Run { left, read }
}

/// The clip enters on `frame`.
fn assert_enters_at(what: &str, run: &Run, frame: usize) {
    assert_eq!(
        run.left.iter().position(|&s| s != 0.0),
        Some(frame),
        "{what}: the clip must enter on frame {frame}"
    );
}

/// Frame 96 000's `Env` reads exactly beat 3, not a rounding of it.
fn assert_read_start_exactly(what: &str, run: &Run) {
    let read = run.read.expect("the render reached frame 96 000");
    assert_eq!(
        read.get().to_bits(),
        START.get().to_bits(),
        "{what}: frame {START_FRAME} read {read:?}, not {START:?}"
    );
}

#[test]
fn a_clip_enters_on_its_frame_live_through_the_graph() {
    let run = live_graph(START);
    assert_enters_at("live, graph", &run, START_FRAME);
    assert_read_start_exactly("live, graph", &run);
}

#[test]
fn a_clip_enters_on_its_frame_offline_through_the_graph() {
    let run = offline_graph(START);
    assert_enters_at("offline, graph", &run, START_FRAME);
    assert_read_start_exactly("offline, graph", &run);
}

#[test]
fn a_clip_enters_on_its_frame_driven_by_hand() {
    let run = manual(START);
    assert_enters_at("by hand", &run, START_FRAME);
    assert_read_start_exactly("by hand", &run);
}

/// The gate's own rule, apart from the clock: a clip whose start is an ulp
/// after the beat the clock reads on its frame still enters on that frame.
/// Two computations of one musical position (a clip start from a project
/// file, a playhead from the frame count) can differ by an ulp; a beat
/// comparison turned that into a frame. A frame's worth later is the next
/// frame — the rule's tolerance is a millionth of a frame — not the next
/// chunk: until the voice read its `Env` per frame, that clip entered at
/// 96 064.
#[test]
fn a_start_an_ulp_after_the_frame_enters_on_it() {
    let start = Beat::new(f64::from_bits(START.get().to_bits() + 1));
    assert_enters_at("an ulp late", &offline_graph(start), START_FRAME);
    let later = Beat::new(START.get() + 1.0 / 32_000.0);
    assert_enters_at("a frame late", &offline_graph(later), START_FRAME + 1);
    assert_enters_at("a frame late, by hand", &manual(later), START_FRAME + 1);
}
