//! The session's bus edges (doc 013, "Buses and coercion between declared
//! layouts", B2): the bus wires a patch declares, and what a bus edge does to
//! the sum its sink holds.
//!
//! Every figure is analytic: constants of exactly representable values, so
//! `0.5 L + 0.5 R` is exact in `f32`.

use crate::committed::committed;
use crate::offline::offline;
use crate::sources::Src;
use tutti_buffers::Float;
use tutti_buffers::{ChannelLayout, ChannelTopology};
use tutti_buffers::{FoldError, InterleavedMut};
use tutti_graph::{BusError, BusOutputPort, Buses, ForkByClone, NodeBus};
use tutti_graph::{Cx, Io, Node, Prepare, Shape, Status};
use tutti_session::{
    Committed, ConnectError, Declarations, Graph, MainOutput, Mention, NodeDecl, PatchError,
    Session, SessionEvent, WireStart as _,
};

const BLOCK: usize = 64;

fn layout(n: u16) -> ChannelLayout {
    ChannelLayout::from_count(n)
}

fn named(n: u16) -> ChannelTopology {
    ChannelTopology::default_for(layout(n)).unwrap()
}

fn unassigned(n: u16) -> ChannelTopology {
    ChannelTopology::unassigned(layout(n)).unwrap()
}

/// A pass-through of its input, declaring `input` as its bus.
#[derive(Clone, PartialEq)]
struct Pass {
    input: ChannelTopology,
}

impl Node for Pass {
    fn shape(&self) -> Shape {
        Shape::buses(
            Buses::main(self.input),
            Buses::unassigned(self.input.width()),
        )
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Bypass
    }
    fn reset(&mut self) {}
}

/// Commits and renders a block; returns output channel 0.
fn out0(s: &mut Session) -> Vec<f32> {
    let _ = s.update();
    let mut block = vec![f32::NAN; BLOCK * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    block.iter().step_by(2).copied().collect()
}

fn all_are(block: &[f32], want: f32) -> bool {
    block.iter().all(|x| x.to_bits() == want.to_bits())
}

/// The stereo source `"stereo"` (`0.25`, `0.75`), the mono source `"own"`
/// (`0.125`) and the mono pass-through `"sink"` feeding the main output. `own`
/// is wired into the sink when `own_wired`, and the stereo source's bus into the
/// sink's bus when `bus` is `Some`, with no fade when it holds `true`.
fn rig(own_wired: bool, bus: Option<bool>) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([
        NodeDecl::new(
            "stereo",
            ForkByClone(Src {
                values: vec![0.25, 0.75],
                out: named(2),
            }),
        ),
        NodeDecl::new(
            "own",
            ForkByClone(Src {
                values: vec![0.125],
                out: named(1),
            }),
        ),
    ]);
    d.extend([NodeDecl::new("sink", ForkByClone(Pass { input: named(1) }))]);
    d.extend(own_wired.then(|| Mention::new("own").connect(Mention::new("sink")).unfaded()));
    d.extend(bus.map(bus_wire));
    d.extend([Mention::new("sink").connect(MainOutput).unfaded()]);
    d
}

/// The wire from the stereo source's bus into the sink's, `unfaded` or over
/// the declick.
fn bus_wire(unfaded: bool) -> impl tutti_session::IntoPatch<&'static str, Graph> {
    let wire = Mention::new("stereo")
        .bus_output(0)
        .connect(Mention::new("sink").bus_input(0));
    if unfaded { wire.unfaded() } else { wire }
}

/// A bus wire declared twice is one edge, and a bus wire left out is
/// disconnected: the fold sums beside an ordinary source of the sink's port while
/// it is declared, and removing it leaves the ordinary source alone. The
/// declared buses read back.
#[test]
fn declaring_and_leaving_out_a_bus_wire_round_trips() {
    let mut s = offline();
    s.patch(rig(false, None)).unwrap();
    let facts = s.node(&"stereo").expect("declared");
    assert!(
        facts.input_buses().is_empty(),
        "no input channels, no input bus"
    );
    let outs = facts.output_buses();
    assert_eq!(outs.len(), 1);
    assert_eq!(outs.get(0).unwrap().topology, named(2));

    s.patch(rig(true, None)).unwrap();
    assert!(all_are(&out0(&mut s), 0.125));

    // A second wire of the same edge is the same edge.
    let mut twice = rig(true, Some(true));
    twice.extend([bus_wire(true)]);
    s.patch(twice).unwrap();
    // The fold (0.5 * 0.25 + 0.5 * 0.75) summed with the ordinary source
    // (bus edge's node sorts first): (0.125 + 0.375) + 0.125.
    let want = (0.5f32 * 0.25 + 0.5 * 0.75) + 0.125;
    assert_eq!(want, 0.625);
    assert!(all_are(&out0(&mut s), want));

    s.patch(rig(true, None)).unwrap();
    assert!(
        all_are(&out0(&mut s), 0.125),
        "the author's own source stays"
    );
}

/// **A bus edge fades per lane** (doc 030 section 4): both lanes of the fold
/// rise from 0 to their weight along the smootherstep over `DECLICK`, 240 frames
/// (the fifth 64-frame block is at the weight), and leaving the wire out fades
/// them out again.
#[test]
fn a_bus_edge_fades_in_and_out_lane_by_lane() {
    let mut s = offline();
    s.patch(rig(false, Some(false))).unwrap();
    let first = out0(&mut s);
    for (j, &x) in first.iter().enumerate() {
        let k = (j + 1) as f64 / 241.0;
        let s = k * k * k * (6.0 * k * k - 15.0 * k + 10.0);
        let want = 0.5 * s;
        assert!(
            (f64::from(x) - want).abs() < 1e-6,
            "frame {j}: {x}, smootherstep {want}"
        );
    }
    for _ in 0..3 {
        out0(&mut s);
    }
    assert!(all_are(&out0(&mut s), 0.5), "at the fold's weight");

    s.patch(rig(false, None)).unwrap();
    let down = out0(&mut s);
    assert!(
        (down[0] - 0.5).abs() < 1e-3,
        "leaves from the weight it had"
    );
    assert!(down[BLOCK - 1] < down[0]);
    for _ in 0..3 {
        out0(&mut s);
    }
    assert!(all_are(&out0(&mut s), 0.0), "silent after the span");
}

/// A refused bus wire changes nothing and sends no plan: the fold's reason, a
/// bus that is not there, a node that is not declared.
#[test]
fn a_refused_bus_wire_changes_nothing() {
    let mut s = offline();
    let three = || {
        NodeDecl::new(
            "three",
            ForkByClone(Src {
                values: vec![0.0; 3],
                out: unassigned(3),
            }),
        )
    };
    let mut declared = rig(true, None);
    declared.extend([three()]);
    s.patch(declared).unwrap();
    assert!(all_are(&out0(&mut s), 0.125));
    let key = |name: &'static str| {
        s.key::<ForkByClone<Src>>(&name)
            .map(|k| k.erase())
            .or_else(|_| s.key::<ForkByClone<Pass>>(&name).map(|k| k.erase()))
            .expect("declared")
    };
    let (three_key, stereo_key, sink_key) = (key("three"), key("stereo"), key("sink"));
    let cause = |refused: Result<_, PatchError<&'static str>>| match refused {
        Err(PatchError::Wire { cause, .. }) => cause,
        other => panic!("a wire refusal, got {other:?}"),
    };
    let with = |wire| {
        let mut d = rig(true, None);
        d.extend([three()]);
        d.extend([wire]);
        d
    };

    let refused = cause(
        s.patch(with(
            Mention::new("three")
                .bus_output(0)
                .connect(Mention::new("sink").bus_input(0)),
        )),
    );
    assert_eq!(
        refused,
        ConnectError::Bus(BusError::Fold {
            from: BusOutputPort::Node(NodeBus::new(three_key, 0)),
            to: NodeBus::new(sink_key, 0),
            error: FoldError::Unassigned {
                src: layout(3),
                dst: layout(1)
            }
        })
    );
    let refused = cause(
        s.patch(with(
            Mention::new("stereo")
                .bus_output(4)
                .connect(Mention::new("sink").bus_input(0)),
        )),
    );
    assert!(
        matches!(refused, ConnectError::Bus(BusError::NoSuchBus { .. })),
        "{refused:?} of {stereo_key:?}"
    );
    assert_eq!(
        s.patch(with(
            Mention::new("nowhere")
                .bus_output(0)
                .connect(Mention::new("sink").bus_input(0)),
        ))
        .unwrap_err(),
        PatchError::Undeclared("nowhere")
    );
    assert_eq!(committed(&s.update()), 0, "nothing was changed");
    assert!(all_are(&out0(&mut s), 0.125));
}

/// A removed node takes its bus edges with it, so the next commit stands.
#[test]
fn a_removed_node_takes_its_bus_edges() {
    let mut s = offline();
    s.patch(rig(false, Some(true))).unwrap();
    assert!(all_are(&out0(&mut s), 0.5));

    let stereo = s.key::<ForkByClone<Src>>(&"stereo").unwrap();
    s.remove(stereo).unwrap();
    // The removed node's lanes fade out over 256 frames before they go.
    let silent = (0..64).any(|_| all_are(&out0(&mut s), 0.0));
    assert!(silent, "the lanes faded out");
}

// ---------------------------------------------------------------------------
// The main output as a bus sink (doc 013, "Buses", B4).
// ---------------------------------------------------------------------------

fn smpte(n: u16) -> ChannelTopology {
    ChannelTopology::default_for(layout(n)).unwrap()
}

/// Both output channels of a committed block.
fn stereo_block(s: &mut Session) -> [Vec<f32>; 2] {
    let _ = s.update();
    let mut block = vec![f32::NAN; BLOCK * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    [0, 1].map(|c| block.iter().skip(c).step_by(2).copied().collect())
}

/// A 5.1 source (FL .5, FR .25, C .125, LFE 0, Ls .0625, Rs .03125) declared
/// as `"src"`, and a declared stereo main output, committed once.
fn main_output_rig() -> Session {
    let mut s = offline();
    s.declare_main_output_topology(smpte(2)).expect("stereo");
    s.patch(src_5_1(false)).unwrap();
    let _ = s.update();
    s
}

/// The 5.1 source `"src"`, with its bus wired into the main output when `wired`.
fn src_5_1(wired: bool) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([NodeDecl::new(
        "src",
        ForkByClone(Src {
            values: vec![0.5, 0.25, 0.125, 0.0, 0.0625, 0.03125],
            out: named(6),
        }),
    )]);
    d.extend(wired.then(|| {
        Mention::new("src")
            .bus_output(0)
            .connect(MainOutput)
            .unfaded()
    }));
    d
}

/// The stereo source `"src"` (`0.25`, `0.75`), its bus wired into the main
/// output with no fade.
fn stereo_src() -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([NodeDecl::new(
        "src",
        ForkByClone(Src {
            values: vec![0.25, 0.75],
            out: named(2),
        }),
    )]);
    d.extend([Mention::new("src")
        .bus_output(0)
        .connect(MainOutput)
        .unfaded()]);
    d
}

/// A 5.1 bus into the declared stereo main output renders the ITU rows (front,
/// centre at -3 dB, surround at -3 dB, no LFE) on the outputs, through
/// `declare_main_output_topology`; leaving the wire out silences them, and each
/// change is one plan.
#[test]
fn a_bus_into_the_declared_main_output_renders_the_itu_rows() {
    let mut s = main_output_rig();
    s.patch(src_5_1(true)).expect("5.1 folds to stereo");
    assert_eq!(committed(&s.update()), 1, "the wire is one plan");
    let [l, r] = stereo_block(&mut s);
    // The unity lane is a plain addend, the others weighted, in source order.
    let left = ((0.0f32 + 0.5) + f32::MINUS_3_DB * 0.125) + f32::MINUS_3_DB * 0.0625;
    let right = ((0.0f32 + 0.25) + f32::MINUS_3_DB * 0.125) + f32::MINUS_3_DB * 0.03125;
    assert!(all_are(&l, left), "{:?}", &l[..2]);
    assert!(all_are(&r, right), "{:?}", &r[..2]);

    s.patch(src_5_1(false)).unwrap();
    assert_eq!(committed(&s.update()), 1, "the removal is one plan");
    let [l, r] = stereo_block(&mut s);
    assert!(all_are(&l, 0.0) && all_are(&r, 0.0));
}

/// A commit the editor refuses is an event of the update that first tried
/// it, and of no later update that fails the same way; once a commit is sent,
/// the next refusal is reported again.
#[test]
fn a_refused_commit_is_an_event_of_its_update() {
    let mut s = offline();
    s.declare_main_output_topology(smpte(2)).expect("stereo");
    s.patch(stereo_src()).unwrap();
    let refused = |events: Vec<SessionEvent>| {
        events
            .iter()
            .filter(|e| matches!(e, SessionEvent::CommitRefused(_)))
            .count()
    };
    assert_eq!(
        refused(s.update()),
        0,
        "a stereo bus into a stereo main output commits"
    );

    // Named stereo has no place in one unassigned channel.
    s.declare_main_output_topology(ChannelTopology::unassigned(layout(1)).unwrap())
        .expect("an unassigned mono main output");
    assert_eq!(refused(s.update()), 1, "the refusal is reported once");
    assert_eq!(
        refused(s.update()),
        0,
        "and not again while it fails the same way"
    );

    s.declare_main_output_topology(smpte(2))
        .expect("stereo again");
    assert_eq!(refused(s.update()), 0, "stereo again commits");
    // A declaration made while that main output crossfade runs waits for it, so the
    // fade (240 frames) renders through first.
    for _ in 0..5 {
        let _ = out0(&mut s);
    }
    s.declare_main_output_topology(ChannelTopology::unassigned(layout(1)).unwrap())
        .expect("an unassigned mono main output");
    assert_eq!(
        refused(s.update()),
        1,
        "a refusal after a sent commit is new"
    );
}

/// **An update reports each plan it sent as `Committed`**: an edit reports
/// one, a steady update none, and a refused commit reports `CommitRefused`
/// and no `Committed`.
#[test]
fn an_update_reports_the_plan_it_sent() {
    let mut s = offline();
    s.declare_main_output_topology(smpte(2)).expect("stereo");
    s.patch(stereo_src()).unwrap();
    assert_eq!(committed(&s.update()), 1, "an edit sends one plan");
    assert_eq!(committed(&s.update()), 0, "a steady update sends none");

    // Named stereo has no place in one unassigned channel.
    s.declare_main_output_topology(ChannelTopology::unassigned(layout(1)).unwrap())
        .expect("an unassigned mono main output");
    let events = s.update();
    assert_eq!(committed(&events), 0, "a refused commit sends no plan");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SessionEvent::CommitRefused(_))),
        "and is reported as refused: {events:?}"
    );
}

/// A re-declaration that changes the main output under a main output edge re-lowers it at
/// the next commit (stereo to mono is `0.5 L + 0.5 R`), and one the edge no
/// longer folds to is a refused commit, the plan sent last standing.
#[test]
fn a_redeclared_main_output_relowers_its_edges_and_a_misfit_refuses_the_commit() {
    let mut s = offline();
    s.declare_main_output_topology(smpte(2)).expect("stereo");
    s.patch(stereo_src()).unwrap();
    let [l, r] = stereo_block(&mut s);
    assert!(all_are(&l, 0.25) && all_are(&r, 0.75));

    // Same width, another topology: the main output's lanes are re-lowered, so the
    // graph is edited though no width moved (stereo named to stereo unassigned
    // is the identity, so the render is the same).
    s.declare_main_output_topology(ChannelTopology::unassigned(layout(2)).unwrap())
        .expect("an unassigned pair")
        .unfaded();
    assert_eq!(committed(&s.update()), 1, "the lanes are lowered again");
    let [l, r] = stereo_block(&mut s);
    assert!(all_are(&l, 0.25) && all_are(&r, 0.75));

    // A cut: the render is read at the first block after it.
    s.declare_main_output_topology(smpte(1))
        .expect("mono")
        .unfaded();
    assert_eq!(committed(&s.update()), 1, "the lanes are lowered again");
    let [l, _] = stereo_block(&mut s);
    assert!(all_are(&l, 0.5), "{:?}", &l[..2]);

    // Named stereo has no place in one unassigned channel.
    s.declare_main_output_topology(ChannelTopology::unassigned(layout(1)).unwrap())
        .expect("an unassigned mono main output");
    assert!(matches!(s.commit(), Committed::Refused(_)));
    let [l, _] = stereo_block(&mut s);
    assert!(all_are(&l, 0.5), "the plan sent last stands");
}
