//! What a session bounce renders, and what it forks: no pool, a
//! [`Session`] and its [`BounceJob`](tutti_session::BounceJob) driven by hand.
//!
//! An export forks the live graph (`Editor::fork`). The exports are held to
//! the same units wired fresh with `GraphBuilder` (a fork starts reset, which
//! a fresh graph is), to the graph's own latency and tail, and to a prepare
//! hook's edit. The rest pin what only a fork has: it shares nothing with the live graph, it
//! names a node it cannot copy, it is gathered when the export starts and
//! built wherever the job runs, and everything it held is dropped on the
//! main thread.
//!
//! The instruments, the disk voice and
//! the hosted plugin are `export_fork_synth.rs`, `export_fork_sampler.rs` and
//! `export_fork_plugin.rs`.

use crate::bounced::bounced;
use crate::declared::{declare_hard, left_right, node_key, to_main_hard};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use tutti_buffers::InterleavedMut;
use tutti_fixtures::WavePlanes;
use tutti_session::Target;
use tutti_session::ToMemory;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::ThreadId;
use std::time::Duration;
use tutti_buffers::ChannelLayout;
use tutti_fixtures::block_on;
use tutti_graph_node::{
    Cx, ForkBuild, ForkByClone, ForkCause, ForkSource, Forked, HostValues, Initials, IntoNode, Io,
    Node, NodeConfig, NodeKey, NodeParts, Prepare, RenderMode, Shape, Status,
};
use tutti_nodes::testing::{Const, Osc, Sink};
use tutti_nodes::{SvfFilterConfig, SvfType};
use tutti_rt::Mutex;
use tutti_session::{
    Bounce, BounceConfigError, BounceError, BounceLatency, ExportClock, InletDecl, MainOutput,
    Mention, NodeDecl, PreparedGraph, Range, Session, Stem, StemKey, WireStart, Wires,
};
use tutti_units::{Amplitude, Hz, Q, SampleRate, Samples, Seconds, Tail};

use crate::f64_nodes::GainConfig;

const RATE: f64 = 48_000.0;

/// A node with a fork source of its own is its own config: `build` clones it
/// and the config has no value to write.
macro_rules! own_config {
    ($($node:ty),+) => {$(
        impl NodeConfig for $node {
            type Node = $node;

            fn build(&self, _: &HostValues) -> $node {
                self.clone()
            }

            fn same_structure(&self, _: &Self) -> bool {
                true
            }

            fn initials(&self) -> Initials {
                Initials::new()
            }
        }
    )+};
}

own_config!(Counter, PinnedNode, Broken);

/// An offline stereo session whose graph is at the export's rate.
fn session() -> Session {
    Session::builder()
        .sample_rate(SampleRate::of(RATE))
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("an offline session builds")
}

/// A bounce of the mix into memory for `seconds`: stereo at `rate`, on a
/// frozen clock, trimming nothing and keeping no tail (what the figures it
/// does not name come to is each test's to ask for).
fn bounce_at(seconds: f64, rate: f64) -> Bounce<NodeKey, ToMemory> {
    Bounce::new()
        .main_output(
            ToMemory::new().channels(tutti_buffers::ChannelSet::default_for(
                ChannelLayout::STEREO,
            )),
        )
        .range(Range::Seconds(Seconds::new(0.0), Seconds::new(seconds)))
        .sample_rate(SampleRate::of(rate))
        .clock(ExportClock::frozen())
        .latency(BounceLatency::Keep)
        .tail(tutti_session::BounceTail::None)
}

fn buffers(seconds: f64) -> Bounce<NodeKey, ToMemory> {
    bounce_at(seconds, RATE)
}

/// The planes `bounce` renders, run on this thread.
fn render(session: &mut Session, bounce: Bounce<NodeKey, ToMemory>) -> Vec<Vec<f32>> {
    bounced(session, bounce)
        .expect("the bounce renders")
        .into_main_output()
        .to_planes()
}

/// The planes `bounce` renders for each of its stems, in memory, run on this
/// thread: the main output is rendered with them and not returned.
fn render_stems(session: &mut Session, bounce: Bounce<NodeKey, ToMemory>) -> Vec<Vec<Vec<f32>>> {
    let (_, mut done, keys) = bounced(session, bounce)
        .expect("the bounce renders")
        .into_parts();
    keys.iter()
        .map(|key| match key {
            StemKey::Buffers(key) => done.take_buffers(key).expect("its own key").to_planes(),
            other => panic!("expected rendered buffers, got {other:?}"),
        })
        .collect()
}

/// The one stem `node` of a bounce of `seconds`: its planes.
fn stem_of(session: &mut Session, node: NodeKey, seconds: f64) -> Vec<Vec<f32>> {
    render_stems(session, buffers(seconds).stem_with(Stem::new(node)))
        .pop()
        .expect("one stem")
}

/// What the session refuses `bounce` with, started and run on this thread.
fn refused(session: &mut Session, bounce: Bounce<NodeKey, ToMemory>) -> BounceError {
    match bounced(session, bounce) {
        Err(e) => e,
        Ok(out) => panic!(
            "expected a refusal, the bounce rendered {} stems",
            out.stems().len()
        ),
    }
}

// ---------------------------------------------------------------------------
// What any export renders
// ---------------------------------------------------------------------------

/// A saw through a low-pass on channel 0, the raw saw on channel 1: a main output
/// that differs from a node export of the filter on every channel, so the
/// two cannot pass for each other. Returns the filter's key.
fn chain(session: &mut Session) -> NodeKey {
    session
        .patch((
            NodeDecl::new("osc", ForkByClone(Osc::saw(Hz::new(110.0)))),
            NodeDecl::new(
                "filter",
                SvfFilterConfig::new(ChannelLayout::MONO, SvfType::LowPass)
                    .freq(Hz::new(800.0))
                    .q(Q::new(1.0)),
            ),
            Mention::new("osc")
                .output(0)
                .connect(Mention::new("filter").input(0))
                .unfaded(),
            left_right("filter", "osc"),
        ))
        .expect("patches");
    session
        .key::<SvfFilterConfig>(&"filter")
        .expect("declared")
        .erase()
}

/// [`chain`]'s units wired fresh, with `GraphBuilder`, and rendered in the
/// export's own blocks for `seconds`: the main output (the filter on channel 0,
/// the saw on channel 1) and the filter alone (the graph's own two channels
/// both the filter, of which a mono stem is the first). A fork starts reset,
/// which is what a fresh graph is.
fn chain_fresh(seconds: f64) -> (Vec<Vec<f32>>, Vec<Vec<f32>>) {
    use tutti_export::{BufferTarget, Control, Job, Output, Outputs, RenderGraph, Setup, render};
    use tutti_graph::GraphBuilder;
    use tutti_nodes::SvfFilterNode;
    use tutti_timeline::FrozenClock;
    let render = |main_output: bool| {
        let mut g = GraphBuilder::new(ChannelLayout::EMPTY, ChannelLayout::STEREO);
        let osc = g.add(Osc::saw(Hz::new(110.0)));
        let (filter, _params) = g.add_with_controls(SvfFilterNode::from(
            SvfFilterConfig::new(ChannelLayout::MONO, SvfType::LowPass)
                .freq(Hz::new(800.0))
                .q(Q::new(1.0)),
        ));
        g.connect(osc, 0, filter, 0).connect_output(filter, 0, 0);
        g.connect_output(if main_output { osc } else { filter }, 0, 1);
        let (editor, executor) = g
            .build(RenderGraph::prepare(SampleRate::of(RATE)))
            .expect("builds");
        let mut graph =
            RenderGraph::assemble(editor, executor, Setup::new()).expect("built together");
        let rate = SampleRate::of(RATE);
        let mut outputs = Outputs::new();
        let planes = outputs.buffers(Output::main_output(BufferTarget::new(
            ChannelLayout::STEREO,
        )));
        render(
            &mut graph,
            &Job::new(
                rate,
                Seconds::new(seconds).to_samples(rate),
                Samples::new(0),
                tutti_export::TailPolicy::Frames(Samples::ZERO),
            )
            .expect("a render"),
            &FrozenClock,
            outputs,
            &mut Control::none(),
        )
        .expect("renders")
        .into_finished()
        .expect("nothing cancels a control with no token")
        .take_buffers(&planes)
        .expect("a key of these outputs")
        .to_planes()
    };
    (render(true), render(false))
}

/// **An export renders its graph as wired fresh**, for the main output and for
/// one node's stem, on a graph whose live side has not run: bit for bit the same
/// units in a `GraphBuilder` graph ([`chain_fresh`]).
///
/// A fork starts reset rather than copying the running state (an
/// oscillator's phase, a filter's memory); with the live side never rendered
/// that makes no difference, so the comparison is like for like.
///
#[test]
fn exports_render_their_graph_as_wired_fresh() {
    let mut session = session();
    let filter = chain(&mut session);
    let forked_main_output = render(&mut session, buffers(0.25));
    let forked_node = stem_of(&mut session, filter, 0.25);
    let (fresh_main_output, fresh_node) = chain_fresh(0.25);
    // The stem is the node's own width: one channel, not the main output's two.
    assert_eq!(forked_node.len(), 1, "the stem is the mono node's width");
    for (what, fresh, forked) in [
        (
            "main_output",
            &fresh_main_output[..],
            &forked_main_output[..],
        ),
        ("node", &fresh_node[..1], &forked_node[..]),
    ] {
        assert_eq!(fresh.len(), forked.len(), "{what}: width");
        let peak = tutti_fixtures::signal::peak(&forked[0]);
        assert!(peak > 0.1, "{what}: silent");
        for (c, (a, b)) in fresh.iter().zip(forked).enumerate() {
            assert_eq!(a.len(), b.len(), "{what}: length of channel {c}");
            if let Some(i) = a
                .iter()
                .zip(b)
                .position(|(x, y)| x.to_bits() != y.to_bits())
            {
                panic!(
                    "{what}: channel {c} parts at frame {i}: fresh {} export {}",
                    a[i], b[i]
                );
            }
        }
    }
    // And the stem is the node: the filter, which is the main output's channel 0
    // and not its channel 1, the raw saw.
    assert_eq!(forked_node[0], forked_main_output[0]);
    assert_ne!(forked_main_output[1], forked_main_output[0]);
}

/// A source that steps from 0 to 1 at frame `LATE` and declares `LATE`
/// frames of latency, with a finite tail of `TAIL` frames: a look-ahead
/// processor reduced to its bookkeeping.
#[derive(Clone, PartialEq)]
struct Late {
    pos: usize,
}

const LATE: usize = 100;
const TAIL: usize = 300;

impl Node for Late {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
            .latency(tutti_units::Latency::new(Samples::new(LATE)))
            .tail(Tail::Finite(Samples::new(TAIL)))
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for y in io.output(0) {
            *y = if self.pos >= LATE { 1.0 } else { 0.0 };
            self.pos += 1;
        }
        Status::Modified
    }
    fn reset(&mut self) {
        self.pos = 0;
    }
}

/// **`trim_reported_latency` and `with_reported_tail` take the figures from
/// the graph that is rendered**: the step a `LATE`-frame source makes at its
/// declared latency lands on frame 0, and the render runs `TAIL` frames
/// past its duration. Asked of the forked plan.
///
/// The tail is resolved by `GraphTail::resolve`: a finite tail under the cap
/// is rendered whole, and a graph whose only node never said (`Tail::Unknown`)
/// renders none — not the cap, which would
/// append silence.
#[test]
fn latency_and_tail_come_from_the_graph() {
    let mut session = session();
    to_main_hard(&mut session, "late", Late { pos: 0 });
    let seconds = 0.01;
    let frames = (seconds * RATE) as usize;
    let planes = render(
        &mut session,
        buffers(seconds)
            .latency(BounceLatency::Graph)
            .tail(tutti_session::BounceTail::Graph {
                cap: Samples::new(48_000).to_seconds(SampleRate::of(RATE)),
            }),
    );
    assert_eq!(planes[0].len(), frames + TAIL, "the tail");
    assert_eq!(planes[0][0], 1.0, "the latency was not trimmed");
    assert!(planes[0].iter().all(|&s| s == 1.0), "a step from frame 0");

    let mut session = self::session();
    declare_hard(
        &mut session,
        NodeDecl::new(
            "unknown",
            Counter {
                n: Arc::new(AtomicU64::new(0)),
            },
        ),
    );
    let planes = render(
        &mut session,
        buffers(seconds).tail(tutti_session::BounceTail::Graph {
            cap: Samples::new(4_800).to_seconds(SampleRate::of(RATE)),
        }),
    );
    assert_eq!(
        planes[0].len(),
        frames,
        "an unknown tail renders none, not the cap"
    );
}

/// **A bounce of a reverb with live cells spends the tail the reverb reports
/// for the room it is set to** (the node declares the largest room's, about
/// nine seconds): a constant fed through a room of 0, the General MIDI room
/// and a room of 0.9 ends at the programme's frames and the bank's own
/// `tail_of` for those controls, long by under a block (the executor counts
/// whole quiet blocks). Whether that report covers the ring-out is the
/// bank's own test. The constant owes nothing itself and is not at rest at
/// the programme's end, so the reverb owes its report in full (a source that
/// still owed would make it owe its ceiling after it).
#[test]
fn a_bounce_ends_at_the_tail_the_reverb_reports_for_its_room() {
    let seconds = 0.2;
    let frames = (seconds * RATE) as usize;
    let block = 1024;
    let bank = tutti_dsp::FreeverbBank::<f32>::new(SampleRate::of(RATE));
    let mut lengths = Vec::new();
    for room in [0.0, 0.5, 0.9] {
        let mut session = session();
        session
            .patch((
                NodeDecl::new("src", ForkByClone(Const::mono(0.5))),
                NodeDecl::new("verb", tutti_nodes::FreeverbConfig::new()),
                Mention::new("src").connect(Mention::new("verb")).unfaded(),
                Mention::new("verb").connect(MainOutput).unfaded(),
            ))
            .expect("patches");
        let verb = session
            .key::<tutti_nodes::FreeverbConfig>(&"verb")
            .expect("declared");
        session
            .set(verb.room_size().to(tutti_units::Mix::new(room)))
            .unwrap();
        let controls = tutti_nodes::FreeverbControls {
            room: tutti_units::Mix::new(room),
            ..tutti_nodes::FreeverbControls::GENERAL_MIDI
        };
        let Tail::Finite(report) = bank.tail_of(&controls) else {
            panic!("room {room}: a finite report")
        };
        let planes = render(
            &mut session,
            buffers(seconds).tail(tutti_session::BounceTail::default()),
        );
        let got = planes[0].len() - frames;
        assert!(
            (report.get()..report.get() + block).contains(&got),
            "room {room}: rang {got} frames, the reverb reports {report:?}"
        );
        lengths.push(got);
    }
    assert!(
        lengths.is_sorted_by(|a, b| a < b),
        "a shorter room ends before a longer one: {lengths:?}"
    );
}

/// **The latency trimmed is the latency of the graph rendered — after the
/// `prepare` hook.** The live graph is a latency-free constant; the hook
/// puts a `LATE`-frame source on the output. Trimmed by what the hook left,
/// the source's step lands on frame 0; by the live graph's figure (0), it
/// would land on frame `LATE`.
#[test]
fn the_trim_is_read_after_the_prepare_hook() {
    let mut session = session();
    to_main_hard(&mut session, "dc", Const::mono(0.5));
    let request = buffers(0.01).latency(BounceLatency::Graph).edit(Box::new(
        |prepared: PreparedGraph<'_>| {
            let key = prepared.fresh_key();
            let editor = prepared.editor;
            editor.insert(key, "test:late", ForkByClone(Late { pos: 0 }));
            let width = editor.spec().topology.outputs.len();
            editor
                .wire_outputs(vec![
                    Some(tutti_graph::PortSource::Node(
                        tutti_graph::OutputPort::new(key, 0)
                    ));
                    width
                ])
                .unwrap();
        },
    ));
    let planes = render(&mut session, request);
    assert_eq!(
        planes[0][0], 1.0,
        "trimmed by the live graph's latency, not the rendered one's"
    );
}

/// **A prepare hook that swaps the fork's editor for another graph's fails the
/// export; it is not rendered**: the editor would never see what the fork's
/// executor retires. The hook holds `&mut Editor`, so `mem::replace` is
/// writable; the job checks the pair before it seals it.
#[test]
fn a_prepare_hook_that_swaps_the_editor_fails_the_export() {
    let mut session = session();
    to_main_hard(&mut session, "dc", Const::mono(0.5));
    let request = buffers(0.01).edit(Box::new(|prepared: PreparedGraph<'_>| {
        let (other, _executor) = tutti_graph::Editor::new(Prepare::new(
            SampleRate::of(RATE),
            tutti_export::GRAPH_MAX_BLOCK,
        ));
        drop(std::mem::replace(prepared.editor, other));
    }));
    match refused(&mut session, request) {
        BounceError::Config(BounceConfigError::PrepareHookUnpaired) => {}
        other => panic!("expected the unpaired refusal, got {other:?}"),
    }
    assert!(
        bounced(&mut session, buffers(0.01)).is_ok(),
        "the token is released"
    );
}

/// **A stem that cannot be rendered is refused by name, before anything is
/// forked**: a node that is not in the graph, one no output hears (a sink with
/// no outputs of its own, and a source that is merely unwired: the fork holds
/// what the outputs reach, so it renders nothing there), and a channel the
/// node has not (or none at all). A node the outputs do hear is rendered.
#[test]
fn an_unrenderable_stem_is_refused_by_name() {
    let mut session = session();
    // `Sink::mono()` consumes one channel and produces nothing; `loose` is wired to nothing.
    session
        .patch((
            NodeDecl::new("wired", ForkByClone(Const::mono(0.5))),
            NodeDecl::new("orphan", ForkByClone(Sink::mono())),
            NodeDecl::new("loose", ForkByClone(Const::mono(0.25))),
            Mention::new("wired").connect(MainOutput).unfaded(),
        ))
        .expect("patches");
    let wired = node_key::<_, Const>(&session, "wired");
    let orphan = node_key::<_, Sink>(&session, "orphan");
    let loose = node_key::<_, Const>(&session, "loose");
    let gone = NodeKey::fresh();
    let refusal =
        |session: &mut Session, stem: Stem<NodeKey, tutti_session::ToMemory>| match refused(
            session,
            buffers(0.01).stem_with(stem),
        ) {
            BounceError::Config(why) => why,
            other => panic!("expected a refusal by name, got {other:?}"),
        };
    assert_eq!(
        refusal(&mut session, Stem::new(gone)),
        BounceConfigError::StemNotInGraph { node: gone }
    );
    for node in [orphan, loose] {
        assert_eq!(
            refusal(&mut session, Stem::new(node)),
            BounceConfigError::StemNotAudible { node }
        );
    }
    assert_eq!(
        refusal(&mut session, Stem::new(wired).channels([0, 1])),
        BounceConfigError::StemChannelMissing {
            node: wired,
            channel: 1
        }
    );
    assert_eq!(
        refusal(&mut session, Stem::new(wired).channels([])),
        BounceConfigError::StemChannelMissing {
            node: wired,
            channel: 0
        }
    );
    // Nothing was left in flight by a refusal, and the heard node renders.
    let planes = stem_of(&mut session, wired, 0.01);
    assert!(planes[0].iter().all(|&s| s == 0.5), "a heard node renders");
}

// ---------------------------------------------------------------------------
// What a prepare hook sees and reaches
// ---------------------------------------------------------------------------

/// A one-second-free session with a constant 0.5 on the outputs: a graph a
/// hook's edit is told apart from by its level.
fn graph_with_one_node_on() -> (Session, NodeKey) {
    let mut session = session();
    let node = to_main_hard(&mut session, "node", Const::mono(0.5));
    (session, node)
}

fn short() -> Bounce<NodeKey, ToMemory> {
    bounce_at(0.05, 44_100.0)
}

/// The `prepare` hook runs on the graph that is actually rendered, before
/// the render.
///
/// Pinned by *audio*, not by a call counter: a hook that runs against some
/// other graph, or after the job was built, would leave the rendered signal
/// at the graph's own 0.5 rather than the 0.25 this one writes. The hook
/// edits the fork's editor and does not commit: the session does.
#[test]
fn a_prepare_hook_reaches_the_graph_that_gets_rendered() {
    let (mut session, _node) = graph_with_one_node_on();
    let level = 0.25f32;
    let request = short().edit(Box::new(move |prepared: PreparedGraph<'_>| {
        // Replace the whole graph's output with a constant.
        let key = prepared.fresh_key();
        let editor = prepared.editor;
        editor.insert(key, "test:level", Const::mono(level));
        let width = editor.spec().topology.outputs.len();
        editor
            .wire_outputs(vec![
                Some(tutti_graph::PortSource::Node(
                    tutti_graph::OutputPort::new(key, 0)
                ));
                width
            ])
            .unwrap();
    }));
    let planes = render(&mut session, request);
    let peak = planes[0].iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
    assert_eq!(
        (peak * 1000.0).round() as usize,
        250,
        "the edit must run on the graph that is rendered — an unmodified graph \
         would come back at the 0.5 it was built with"
    );
}

/// **The `prepare` hook is handed the caller's timeline**, for a bounce with a stem.
///
/// `RenderClock` is advance-only, so the session cannot read a timeline back
/// out of the `clock` a caller supplies. Handing the hook a timeline of its
/// own (say 120 BPM at beat 0) while the renderer advanced the caller's would
/// make the two disagree: a node the hook places on a 90 BPM project would
/// land on a 120 BPM playhead that nothing advances.
#[test]
fn the_prepare_hook_sees_the_callers_timeline() {
    use tutti_timeline::{OfflineTimeline, OfflineTimelineConfig};

    let (mut session, node) = graph_with_one_node_on();
    // A deliberately un-default transport: neither 120 BPM nor beat 0.
    let timeline = Arc::new(OfflineTimeline::new(&OfflineTimelineConfig {
        start_beat: tutti_units::Beat::new(16.0),
        tempo_map: Arc::new(
            tutti_tempo::TempoMap::constant(tutti_units::Bpm::of(90.0)).expect("a tempo"),
        ),
        sample_rate: SampleRate::SR_44K1,
        loop_range: None,
    }));
    let seen: Arc<Mutex<Option<(usize, usize)>>> = Arc::default();
    let into = Arc::clone(&seen);
    let request = bounce_at(0.05, 44_100.0)
        .stem_with(Stem::new(node))
        .clock(ExportClock::timeline(timeline))
        .edit(Box::new(move |prepared: PreparedGraph<'_>| {
            let transport = prepared.ctx;
            *into.lock() = Some((
                transport
                    .tempo_map()
                    .tempo_at(transport.beat())
                    .get()
                    .round() as usize,
                transport.beat().get().round() as usize,
            ));
        }));
    render(&mut session, request);
    assert_eq!(
        *seen.lock(),
        Some((90, 16)),
        "the hook must see the caller's timeline — 90 BPM at beat 16 — not a manufactured 120 BPM one at beat 0"
    );
}

/// **A main output export's `prepare` hook sees the caller's timeline too.**
#[test]
fn a_main_output_exports_prepare_hook_sees_the_callers_timeline() {
    use tutti_timeline::{OfflineTimeline, OfflineTimelineConfig};

    let (mut session, _node) = graph_with_one_node_on();
    let timeline = Arc::new(OfflineTimeline::new(&OfflineTimelineConfig {
        start_beat: tutti_units::Beat::new(4.0),
        tempo_map: Arc::new(
            tutti_tempo::TempoMap::constant(tutti_units::Bpm::of(90.0)).expect("a tempo"),
        ),
        sample_rate: SampleRate::SR_44K1,
        loop_range: None,
    }));
    let seen: Arc<Mutex<Option<usize>>> = Arc::default();
    let into = Arc::clone(&seen);
    let request = short()
        .clock(ExportClock::timeline(timeline))
        .edit(Box::new(move |prepared: PreparedGraph<'_>| {
            *into.lock() = Some(
                prepared
                    .ctx
                    .tempo_map()
                    .tempo_at(prepared.ctx.beat())
                    .get()
                    .round() as usize,
            );
        }));
    render(&mut session, request);
    assert_eq!(*seen.lock(), Some(90), "the caller's 90 BPM");
}

// ---------------------------------------------------------------------------
// What a fork has and a plain clone would not
// ---------------------------------------------------------------------------

/// A source that counts frames in a cell its clones **share**, and whose
/// fork source gives a fork a fresh copy of: a node whose live state a copy
/// could move. Its output is the count, so a render that touched the live
/// cell shows as a jump in the live signal. Its tail is `Tail::Unknown`: it
/// never says.
#[derive(Clone)]
struct Counter {
    n: Arc<AtomicU64>,
}

/// [`Counter`]'s fork: a cell of its own, reset (a fork is reset).
struct CounterFork;

impl ForkSource for CounterFork {
    fn fork(&self, _mode: RenderMode) -> Result<Forked, ForkCause> {
        let n = Arc::new(AtomicU64::new(0));
        Ok(Forked::new(Box::new(Counter { n })))
    }
}

impl IntoNode for Counter {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        NodeParts::new(Box::new(self), (), Some(Box::new(CounterFork)), None)
    }
}

impl Node for Counter {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).tail(Tail::Unknown)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for y in io.output(0) {
            *y = self.n.fetch_add(1, Ordering::Relaxed) as f32;
        }
        Status::Modified
    }
    fn reset(&mut self) {
        self.n.store(0, Ordering::Relaxed);
    }
}

/// **Live playback is untouched by an export rendering beside it.** The live
/// session renders on its own thread, block after block, from
/// before the export starts until after it reports; the export renders a
/// fork of the same graph meanwhile. The live signal counts on without a
/// jump, and the export counts from 0 (a fork is reset) — the two never
/// shared the counter.
///
/// A plain clone would share the counter with the live graph, and fail this
/// test by design.
#[test]
fn live_playback_continues_unaffected_while_an_export_renders() {
    let mut session = session();
    declare_hard(
        &mut session,
        NodeDecl::new(
            "node",
            Counter {
                n: Arc::new(AtomicU64::new(0)),
            },
        ),
    );
    let _ = session.update();
    let job = session.bounce(buffers(1.0)).expect("the bounce starts");

    let done = AtomicBool::new(false);
    let (heard, rendered) = std::thread::scope(|s| {
        let device = s.spawn(|| {
            let mut heard = Vec::new();
            let mut block = vec![0.0f32; 256 * 2];
            // At least a few blocks after the export reports, so the two
            // overlap from end to end.
            let mut after = 0;
            while after < 8 {
                session
                    .render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
                heard.extend(block.as_chunks::<2>().0.iter().map(|frame| frame[0]));
                if done.load(Ordering::Acquire) {
                    after += 1;
                }
            }
            heard
        });
        let rendered = block_on(job);
        done.store(true, Ordering::Release);
        (device.join().expect("the live side"), rendered)
    });
    let rendered = session
        .apply(rendered)
        .expect("the render applies")
        .into_main_output()
        .to_planes();

    for (i, &s) in rendered[0].iter().enumerate() {
        assert_eq!(s, i as f32, "the export's count at frame {i}");
    }
    let first = heard[0];
    for (i, &s) in heard.iter().enumerate() {
        assert_eq!(
            s,
            first + i as f32,
            "the live count jumped at frame {i} while the export ran"
        );
    }
}

/// **A main output export forks what the outputs hear**: an unforkable node no
/// output reaches (an unrouted audio inlet) does not refuse it, and the render is
/// the routed node's.
#[test]
fn an_unrouted_unforkable_node_does_not_refuse_a_main_output_export() {
    let mut session = session();
    session
        .patch((
            InletDecl::new("mic", ChannelLayout::MONO, Samples::new(256)),
            NodeDecl::new("dc", ForkByClone(Const::mono(0.25))),
            Mention::new("dc").connect(MainOutput).unfaded(),
        ))
        .expect("patches");
    let planes = render(&mut session, buffers(0.01));
    assert!(planes[0].iter().all(|&s| s == 0.25));
}

// ---------------------------------------------------------------------------
// The fork is gathered when the export starts and built where the job runs
// ---------------------------------------------------------------------------

/// A constant the fork renders: a value the gather read.
#[derive(Clone)]
struct Held(f32);

impl Node for Held {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(self.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// A live node whose level is a cell the host moves (`f32` bits). Its
/// fork is slow, as a hosted plugin's `plugin-server` launch is: the
/// gather reads the cell, and the deferred build waits on `wait` (at
/// most three seconds) before it makes a [`Held`] of that level.
struct Slow {
    level: Arc<AtomicU32>,
    wait: Mutex<Option<Receiver<()>>>,
    built: Arc<AtomicBool>,
}

impl Node for Slow {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0)
            .fill(f32::from_bits(self.level.load(Ordering::SeqCst)));
        Status::Modified
    }
    fn reset(&mut self) {}
}

struct SlowFork {
    level: Arc<AtomicU32>,
    wait: Mutex<Option<Receiver<()>>>,
    built: Arc<AtomicBool>,
}

impl ForkSource for SlowFork {
    fn fork(&self, _mode: RenderMode) -> Result<Forked, ForkCause> {
        unreachable!("an export gathers")
    }

    fn gather(&self, _mode: RenderMode) -> Result<ForkBuild, ForkCause> {
        // Read now, when the export starts.
        let level = f32::from_bits(self.level.load(Ordering::SeqCst));
        let wait = self.wait.lock().take();
        let built = Arc::clone(&self.built);
        Ok(ForkBuild::deferred(move || {
            if let Some(wait) = wait {
                let _ = wait.recv_timeout(Duration::from_secs(3));
            }
            built.store(true, Ordering::SeqCst);
            Ok(Forked::new(Box::new(Held(level))))
        }))
    }
}

impl IntoNode for Slow {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        let fork = SlowFork {
            level: Arc::clone(&self.level),
            wait: Mutex::new(self.wait.lock().take()),
            built: Arc::clone(&self.built),
        };
        NodeParts::new(Box::new(self), (), Some(Box::new(fork)), None)
    }
}

/// What a [`Slow`] is made from: the cells every node built from it shares.
#[derive(Clone)]
struct SlowConfig {
    level: Arc<AtomicU32>,
    wait: Arc<Mutex<Option<Receiver<()>>>>,
    built: Arc<AtomicBool>,
}

impl NodeConfig for SlowConfig {
    type Node = Slow;

    fn build(&self, _: &HostValues) -> Slow {
        Slow {
            level: Arc::clone(&self.level),
            wait: Mutex::new(self.wait.lock().take()),
            built: Arc::clone(&self.built),
        }
    }

    fn same_structure(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.level, &other.level)
    }

    fn initials(&self) -> Initials {
        Initials::new()
    }
}

/// A slow node at `level`, its build released by the returned sender.
fn slow(level: f32) -> (SlowConfig, Arc<AtomicU32>, Sender<()>, Arc<AtomicBool>) {
    let cell = Arc::new(AtomicU32::new(level.to_bits()));
    let built = Arc::new(AtomicBool::new(false));
    let (release, wait) = channel();
    let config = SlowConfig {
        level: Arc::clone(&cell),
        wait: Arc::new(Mutex::new(Some(wait))),
        built: Arc::clone(&built),
    };
    (config, cell, release, built)
}

/// **An export does not wait for a slow fork, and is the graph as it was
/// when it started.** A node whose fork build blocks until released (the
/// shape of a hosted plugin's `plugin-server` launch) is exported beside
/// a `ParamNode` (a gain on a constant). `Session::bounce` returns with the build not yet run (it
/// gathers; the job builds); there the live graph is edited — the slow
/// node's cell and the param moved, the outputs rewired to another node —
/// and only then is the build released and the job run on a thread of its
/// own. The export renders the graph at the start: the slow node's level and
/// the param's value then, on the outputs as they were.
///
/// The gather's own guarantee is pinned in tutti-graph's
/// `a_gathered_fork_is_the_live_graph_at_the_gather`.
#[test]
fn an_export_does_not_wait_for_a_slow_fork_and_takes_no_later_edit() {
    let mut session = session();
    let (node, cell, release, built) = slow(0.5);
    let declare = |session: &mut Session, with_other: bool| {
        session
            .patch((
                NodeDecl::new("slow", node.clone()),
                NodeDecl::new("one", ForkByClone(Const::mono(1.0))),
                NodeDecl::new("level", GainConfig::new()),
                Mention::new("one")
                    .output(0)
                    .connect(Mention::new("level").input(0))
                    .unfaded(),
                left_right("slow", "level"),
                with_other.then(|| {
                    (
                        NodeDecl::new("other", ForkByClone(Const::mono(9.0))),
                        Mention::new("other").connect(MainOutput).unfaded(),
                    )
                }),
            ))
            .expect("patches");
    };
    declare(&mut session, false);
    let volume = session
        .key::<GainConfig>(&"level")
        .expect("declared")
        .volume();
    session.set(volume.to(Amplitude::new(0.75))).unwrap();

    let job = session.bounce(buffers(0.05)).expect("the export starts");
    assert!(
        !built.load(Ordering::SeqCst),
        "the fork's build had run by the time the export started: it does not wait for the build"
    );

    // Edits after the start: none reaches the fork.
    cell.store(0.25f32.to_bits(), Ordering::SeqCst);
    session.set(volume.to(Amplitude::new(0.25))).unwrap();
    declare(&mut session, true);
    let _ = release.send(());

    let rendered = block_on(job);
    let planes = session
        .apply(rendered)
        .expect("the export renders")
        .into_main_output()
        .to_planes();
    assert!(built.load(Ordering::SeqCst), "the build ran");
    assert!(
        planes[0].iter().all(|&s| s == 0.5),
        "the slow node's level at the start, on output 0: {:?}",
        &planes[0][..4]
    );
    assert!(
        planes[1].iter().all(|&s| s == 0.75),
        "the param's value at the start, on output 1: {:?}",
        &planes[1][..4]
    );
}

/// Where a [`Pinned`] unit was built, prepared and dropped.
#[derive(Default)]
struct Threads {
    built: tutti_fixtures::Record<ThreadId>,
    prepared: tutti_fixtures::Record<ThreadId>,
    dropped: tutti_fixtures::Record<ThreadId>,
}

fn here(at: &tutti_fixtures::Record<ThreadId>) {
    at.lock().unwrap().push(std::thread::current().id());
}

/// A unit confined to the main thread, as an in-process VST2 fork is:
/// its source is pinned (`ForkBuild::pinned`), and it records where it
/// is built, prepared and dropped.
struct Pinned {
    threads: Arc<Threads>,
}

impl Node for Pinned {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {
        here(&self.threads.prepared);
    }
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(1.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

impl Drop for Pinned {
    fn drop(&mut self) {
        here(&self.threads.dropped);
    }
}

struct PinnedFork(Arc<Threads>);

impl ForkSource for PinnedFork {
    fn fork(&self, _mode: RenderMode) -> Result<Forked, ForkCause> {
        here(&self.0.built);
        Ok(Forked::new(Box::new(Pinned {
            threads: Arc::clone(&self.0),
        })))
    }

    fn gather(&self, mode: RenderMode) -> Result<ForkBuild, ForkCause> {
        self.fork(mode).map(ForkBuild::pinned)
    }
}

/// A live [`Pinned`] (recording nothing) whose forks record into
/// `threads`.
#[derive(Clone)]
struct PinnedNode(Arc<Threads>);

impl IntoNode for PinnedNode {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        NodeParts::new(
            Box::new(Pinned {
                threads: Arc::default(),
            }),
            (),
            Some(Box::new(PinnedFork(self.0))),
            None,
        )
    }
}

fn all_main(what: &str, at: &tutti_fixtures::Record<ThreadId>) {
    let main = std::thread::current().id();
    let at = at.lock().unwrap();
    assert!(!at.is_empty(), "the fork was never {what}");
    assert!(
        at.iter().all(|&t| t == main),
        "the fork was {what} off the main thread: {at:?} (main {main:?})"
    );
}

/// **A main-thread-only fork source builds on the main thread** though the
/// job builds the rest of its fork on the thread that runs it: a pinned
/// source (an in-process VST2 plugin's) is built and prepared in the gather,
/// in `Session::bounce`, and the unit it built is dropped by
/// `apply`, on the main thread, after the render on a thread of its own. A slow deferred source beside it keeps the job busy for a while.
#[test]
fn a_main_thread_only_fork_builds_and_drops_on_the_main_thread() {
    let mut session = session();
    let threads = Arc::<Threads>::default();
    let (node, _cell, release, _built) = slow(0.5);
    session
        .patch((
            NodeDecl::new("pinned", PinnedNode(Arc::clone(&threads))),
            NodeDecl::new("slow", node),
            left_right("slow", "pinned"),
        ))
        .expect("patches");
    drop(release); // the slow build goes straight through

    let job = session.bounce(buffers(0.05)).expect("the export starts");
    let rendered = block_on(job);
    let planes = session
        .apply(rendered)
        .expect("the export renders")
        .into_main_output()
        .to_planes();
    assert!(
        planes[1].iter().all(|&s| s == 1.0),
        "the pinned unit renders"
    );
    all_main("built", &threads.built);
    all_main("prepared", &threads.prepared);
    all_main("dropped", &threads.dropped);
}

/// **A job dropped unrun drops its fork on the main thread**, wherever it is
/// dropped: an export whose fork holds a pinned unit (built in the gather)
/// is handed to a thread that drops it unrun (as a cancelled task is dropped
/// by a pool); whatever the job held goes back to the session, and
/// the next `update` drops it on the main thread. No render happened.
#[test]
fn a_dropped_export_job_drops_its_fork_on_the_main_thread() {
    let mut session = session();
    let threads = Arc::<Threads>::default();
    session
        .patch((
            NodeDecl::new("pinned", PinnedNode(Arc::clone(&threads))),
            left_right("pinned", "pinned"),
        ))
        .expect("patches");

    let job = session.bounce(buffers(0.05)).expect("the export starts");
    // Dropped on another thread, never run.
    std::thread::spawn(move || drop(job))
        .join()
        .expect("the dropping thread");
    assert!(
        threads.dropped.lock().unwrap().is_empty(),
        "the pinned unit is held for the main thread, not dropped where the job was"
    );
    let _events = session.update();
    all_main("built", &threads.built);
    all_main("dropped", &threads.dropped);
    assert!(
        session.bounce(buffers(0.05)).is_ok(),
        "the token went with the job"
    );
}

/// Why a [`Broken`] fork's build fails: a type to downcast back out.
#[derive(Debug, PartialEq)]
struct NoServer;

impl std::fmt::Display for NoServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server would not start")
    }
}

impl std::error::Error for NoServer {}

/// A node whose fork's deferred build fails, as a hosted plugin's does
/// when its `plugin-server` will not start.
#[derive(Clone)]
struct Broken;

impl Node for Broken {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Silent
    }
    fn reset(&mut self) {}
}

struct BrokenFork;

impl ForkSource for BrokenFork {
    fn fork(&self, _mode: RenderMode) -> Result<Forked, ForkCause> {
        unreachable!("an export gathers")
    }
    fn gather(&self, _mode: RenderMode) -> Result<ForkBuild, ForkCause> {
        Ok(ForkBuild::deferred(|| Err(ForkCause::new(NoServer))))
    }
}

impl IntoNode for Broken {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        NodeParts::new(Box::new(self), (), Some(Box::new(BrokenFork)), None)
    }
}

/// **A fork whose build fails on the job's thread refuses the export by its
/// node's key**, its cause kept whole, and what the build had made (a pinned
/// unit, built in the gather) is dropped on the main thread, as a rendered
/// graph is.
#[test]
fn a_fork_build_that_fails_names_its_node_and_drops_on_the_main_thread() {
    let mut session = session();
    let threads = Arc::<Threads>::default();
    session
        .patch((
            NodeDecl::new("pinned", PinnedNode(Arc::clone(&threads))),
            NodeDecl::new("broken", Broken),
            left_right("pinned", "broken"),
        ))
        .expect("patches");
    let broken = session.key::<Broken>(&"broken").expect("declared").erase();

    let job = session
        .bounce(buffers(0.05))
        .expect("the export starts: the build fails in the job");
    let rendered = block_on(job);
    match session.apply(rendered) {
        Err(BounceError::Fork(tutti_graph::ForkError::Source { key, cause })) => {
            assert_eq!(key, broken);
            assert_eq!(cause.downcast_ref::<NoServer>(), Some(&NoServer));
        }
        other => panic!("expected the failing build named, got {other:?}"),
    }
    all_main("built", &threads.built);
    all_main("prepared", &threads.prepared);
    all_main("dropped", &threads.dropped);
}

/// Records where it is dropped: captured by a `prepare` hook's edit, it
/// drops when the edit does.
struct EditWitness(tutti_fixtures::Record<ThreadId>);

impl Drop for EditWitness {
    fn drop(&mut self) {
        here(&self.0);
    }
}

/// A request for the mix whose `prepare` edit captures an
/// [`EditWitness`] recording into `drops`.
fn witnessed(drops: &tutti_fixtures::Record<ThreadId>) -> Bounce<NodeKey, ToMemory> {
    let witness = EditWitness(drops.clone());
    buffers(0.05).edit(Box::new(move |_prepared: PreparedGraph<'_>| {
        let _ = &witness;
    }))
}

/// **A `prepare` edit that never runs drops on the main thread**, as the
/// fork does: one whose fork's build fails (the job returns before the
/// edit), and one whose job is dropped unrun on another thread (as a
/// cancelled task is dropped by whichever pool thread reaches it). An edit
/// may capture anything the caller read on the main thread; until it runs it
/// is that state.
#[test]
fn a_prepare_edit_that_never_runs_drops_on_the_main_thread() {
    // A build that fails.
    let mut session = session();
    declare_hard(&mut session, NodeDecl::new("broken", Broken));
    let drops: tutti_fixtures::Record<ThreadId> = tutti_fixtures::Record::default();
    let job = session
        .bounce(witnessed(&drops))
        .expect("the export starts");
    let rendered = block_on(job);
    match session.apply(rendered) {
        Err(BounceError::Fork(tutti_graph::ForkError::Source { .. })) => {}
        other => panic!("expected the failing build, got {other:?}"),
    }
    all_main("dropped (failed build)", &drops);

    // A job dropped before it ran.
    let mut session = self::session();
    to_main_hard(&mut session, "dc", Const::mono(0.5));
    let drops: tutti_fixtures::Record<ThreadId> = tutti_fixtures::Record::default();
    let job = session
        .bounce(witnessed(&drops))
        .expect("the export starts");
    std::thread::spawn(move || drop(job))
        .join()
        .expect("the dropping thread");
    assert!(
        drops.lock().unwrap().is_empty(),
        "the edit is held for the main thread, not dropped where the job was"
    );
    let _events = session.update();
    all_main("dropped (job dropped before it ran)", &drops);
}

/// **An export forks a node's stepped param at the value its key set**: a delay set synced through
/// its key echoes a constant at the quarter note of the session's 120 bpm (24 000 frames at
/// 48 kHz), where the same delay left free echoes at its 0.25 s (12 000), and the live step
/// is the one the key set after the export.
#[test]
fn an_export_forks_a_nodes_stepped_param_at_the_value_its_key_set() {
    use tutti_music::NoteDuration;
    use tutti_nodes::{DelayConfig, DelayControls, DelayLayout, MaxDelay, NoteTimes};
    use tutti_units::DelaySync;
    use tutti_units::Feedback;

    let echo = |sync: Option<DelaySync>| {
        let mut session = self::session();
        let layout = DelayLayout::builder(
            tutti_buffers::ChannelTopology::MONO,
            MaxDelay::of(Seconds::new(2.0)),
        )
        .notes(NoteTimes::all(NoteDuration::QUARTER))
        .build()
        .expect("a layout");
        session
            .patch((
                NodeDecl::new("source", ForkByClone(Const::mono(0.5))),
                NodeDecl::new(
                    "delay",
                    DelayConfig::new(layout).controls(DelayControls {
                        time: Seconds::new(0.25),
                        feedback: Feedback::NONE,
                        ..DelayControls::DEFAULT
                    }),
                ),
                Mention::new("source")
                    .connect(Mention::new("delay"))
                    .unfaded(),
                Mention::new("delay").connect(MainOutput).unfaded(),
            ))
            .expect("patches");
        let delay = session.key::<DelayConfig>(&"delay").expect("declared");
        if let Some(sync) = sync {
            session.set(delay.sync().to(sync)).unwrap();
        }
        let planes = render(&mut session, buffers(0.75));
        if let Some(sync) = sync {
            assert_eq!(session.get(delay.sync()).unwrap(), sync);
        }
        planes[0].iter().position(|&v| v != 0.0).expect("an echo")
    };
    assert_eq!(echo(None), 12_000);
    assert_eq!(echo(Some(DelaySync::Synced)), 24_000);
}

/// A source writing the frame count of the project timecode it is lent
/// (`Cx::project`), or -1 when it has none.
#[derive(Clone, PartialEq)]
struct TimecodeProbe;

impl Node for TimecodeProbe {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let frames = cx
            .project
            .timecode
            .map_or(-1.0, |timecode| timecode.frame_count() as f32);
        io.output(0).fill(frames);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// **A bounce renders the project timecode as set when it was started, and a
/// later set does not reach it.** `01:00:00:00` at 25 fps is frame 90 000 of
/// the day: the fork reads it with no `update` between the set and the
/// bounce, and a timecode set while the job is rendering is read by the
/// next bounce only, which reads `00:00:01:00` at 30 fps, frame 30.
#[test]
fn a_bounce_renders_the_timecode_set_before_it_and_a_later_set_does_not_reach_it() {
    use tutti_music::{
        SmpteFrameRate, SmpteTimecode, TimecodeHours, TimecodeMinutes, TimecodeSeconds,
    };
    let at = |hours, seconds, rate| {
        SmpteTimecode::new(
            TimecodeHours::of(hours),
            TimecodeMinutes::of(0),
            TimecodeSeconds::of(seconds),
            0,
            rate,
        )
    };
    let mut s = session();
    to_main_hard(&mut s, "probe", TimecodeProbe);
    let bounce = || {
        Bounce::new()
            .main_output(ToMemory::new())
            .range(Range::Frames(
                tutti_units::Frame::ZERO,
                tutti_units::Frame::new(64),
            ))
            .latency(BounceLatency::Keep)
            .tail(tutti_session::BounceTail::None)
    };
    let planes = |s: &mut Session, job: tutti_session::BounceJob<ToMemory>| {
        let rendered = block_on(job);
        s.apply(rendered)
            .expect("renders")
            .into_main_output()
            .to_planes()
    };
    let handle = s.transport_handle();
    s.set(handle.timecode().to(at(1, 0, SmpteFrameRate::Fps25)))
        .unwrap();
    let job = s.bounce(bounce()).expect("forks");
    s.set(handle.timecode().to(at(0, 1, SmpteFrameRate::Fps30)))
        .unwrap();
    let _ = s.update();
    let first = planes(&mut s, job);
    assert!(
        first[0].iter().all(|&v| v == 90_000.0),
        "{:?}",
        &first[0][..2]
    );
    let job = s.bounce(bounce()).expect("forks");
    let second = planes(&mut s, job);
    assert!(
        second[0].iter().all(|&v| v == 30.0),
        "{:?}",
        &second[0][..2]
    );
}
