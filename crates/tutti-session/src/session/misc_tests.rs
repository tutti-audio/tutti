//! Session machinery no declared patch reaches: a node narrowed under a declared
//! wire. A patch refuses a wire to an input the node lacks, so only a swap over
//! the `pub(crate)` graph leaves a declared route on a wire the node no longer has.

use std::time::Duration;

use tutti_buffers::ChannelLayout;
use tutti_graph::Fade;
use tutti_graph_node::ForkByClone;
use tutti_modulation::Macro;
use tutti_nodes::testing::{Const, Through};
use tutti_platform::Instant;
use tutti_units::{Bipolar, Gain, LineRange, SampleRate, Samples};

use crate::graph::Split;
use crate::value::Redeclared;
use crate::{
    ChannelEnds, End, MainOutput, Mention, ModProblem, ModulatorDecl, NodeDecl, Owner, PHASES,
    PhaseCx, RangeDecl, Session, SessionEvent, WireStart, Wires,
};

/// Every phase at `now`: one update, at a time the test picks.
fn update_at(s: &mut Session, now: Instant) -> Vec<SessionEvent> {
    let cx = PhaseCx::at(now);
    let mut out = Vec::new();
    for &phase in PHASES {
        s.run_phase(phase, cx, &mut out);
    }
    out
}

/// **A route onto a wire a narrower re-insert dropped is unresolved, never a
/// refusal, and the unresolved warning fires after 4 s of `now`, not after N
/// updates.** A stereo pass-through takes a constant into its second input over a
/// wire at unity gain, with a macro routed onto that wire's gain over `-2..=2`.
/// The pass-through is then replaced by a mono one: the route stays declared and
/// reads unresolved, no commit is refused, and a thousand updates at one instant
/// report nothing, nor does one at 3.9 s; the one at 4 s reports it once, and
/// later ones do not repeat it.
#[test]
fn the_unresolved_warning_fires_after_four_seconds_not_n_updates() {
    let mut s = Session::builder()
        .sample_rate(SampleRate::SR_48K)
        .build()
        .expect("builds");
    let wire = Mention::new("a")
        .output(0)
        .connect(Mention::new("sum").input(1))
        .unfaded()
        .initial_gain(Gain::UNITY);
    let source = ModulatorDecl::macro_("macro", Macro(0.5));
    let mut d = crate::Declarations::<&'static str, crate::Graph>::default();
    d.extend([NodeDecl::new("a", ForkByClone(Const::mono(0.5)))]);
    d.extend([NodeDecl::new(
        "sum",
        ForkByClone(Through::new(ChannelLayout::STEREO)),
    )]);
    d.extend([Mention::new("sum").connect(MainOutput).unfaded()]);
    d.extend([RangeDecl::new(
        wire.gain(),
        LineRange::new(Gain::new(-2.0), Gain::new(2.0)).unwrap(),
    )]);
    d.extend([source.modulate(wire.gain(), Bipolar::of(0.25))]);
    d.extend([source]);
    d.extend([wire]);
    s.patch(d).unwrap();
    for _ in 0..4 {
        let _ = s.update();
    }
    assert_eq!(s.modulation_problems(), vec![], "the declarations apply");

    let sum = s.key::<ForkByClone<Through>>(&"sum").expect("declared");
    s.graph
        .replace_split(
            sum.into(),
            Split::of(ForkByClone(Through::new(ChannelLayout::MONO))),
            Some(Fade::new(Samples::new(0))),
            &Redeclared::default(),
        )
        .expect("the node is there");
    let end = End::Gain(ChannelEnds {
        source: Owner::App("a"),
        output: 0,
        sink: Owner::App("sum"),
        input: 1,
    });
    let warnings = |events: Vec<SessionEvent>| -> Vec<Duration> {
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, SessionEvent::CommitRefused(_))),
            "the commit is not refused: {events:?}"
        );
        events
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::Modulation(ModProblem::Unresolved { end: named, waited }) => {
                    assert_eq!(named, end, "the event names the declared wire's end");
                    Some(waited)
                }
                _ => None,
            })
            .collect()
    };

    let t0 = Instant::now();
    for _ in 0..1_000 {
        assert_eq!(warnings(update_at(&mut s, t0)), vec![]);
    }
    assert_eq!(
        s.modulation_problems(),
        vec![ModProblem::Unresolved {
            end: end.clone(),
            waited: Duration::ZERO
        }],
        "one problem, the dropped wire's end"
    );
    let early = t0 + Duration::from_millis(3_900);
    assert_eq!(warnings(update_at(&mut s, early)), vec![]);
    let due = t0 + Duration::from_secs(4);
    assert_eq!(
        warnings(update_at(&mut s, due)),
        vec![Duration::from_secs(4)],
        "reported once it has waited 4 s"
    );
    for later in 1..10 {
        let at = due + Duration::from_secs(later);
        assert_eq!(warnings(update_at(&mut s, at)), vec![], "and once only");
    }
}

/// The parts a declaration makes without an app key (an instrument's queue and
/// strip, a clip's transform, a live input's inlet) leave the graph with their
/// key, and a key that changes kind leaves none behind. The graph's node count
/// is the one reading of that: no key names a part, so `Session::node` cannot
/// see an orphan.
#[cfg(all(test, feature = "midi"))]
mod parts {

    use tutti_buffers::ChannelLayout;
    use tutti_graph_node::{
        Cx, ForkByClone, HostValues, Initials, InstrumentNode, IntoNode, Io, Node, NodeConfig,
        NodeParts, Prepare, Shape, Status,
    };

    use crate::{Declarations, Graph, InstrumentDecl, NodeDecl, Session};

    /// A stereo source with one event input, played as an instrument.
    #[derive(Clone, PartialEq)]
    struct Voice;

    impl Node for Voice {
        fn shape(&self) -> Shape {
            Shape::source_unassigned(ChannelLayout::STEREO).events(1, 0)
        }
        fn prepare(&mut self, _: &Prepare) {}
        fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
            Status::Silent
        }
        fn reset(&mut self) {}
    }

    struct Synth(ForkByClone<Voice>);

    impl IntoNode for Synth {
        type Controls = ();
        fn into_parts(self) -> NodeParts<()> {
            self.0.into_parts()
        }
    }

    impl InstrumentNode<f32> for Synth {}

    /// What makes a [`Synth`]: nothing to compare.
    #[derive(Clone)]
    struct SynthConfig;

    impl NodeConfig<f32> for SynthConfig {
        type Node = Synth;
        fn build(&self, _: &HostValues) -> Synth {
            Synth(ForkByClone(Voice))
        }
        fn same_structure(&self, _: &Self) -> bool {
            true
        }
        fn initials(&self) -> Initials {
            Initials::default()
        }
    }

    fn session() -> Session {
        Session::builder().build().expect("builds")
    }

    fn nodes(s: &Session) -> usize {
        s.graph.node_count()
    }

    /// **A patch without an instrument takes the node, the queue and the strip
    /// away**: three nodes are declared by one key, and the graph holds what it did
    /// before once the key is dropped.
    #[test]
    fn a_removed_instrument_leaves_no_part() {
        let mut s = session();
        let before = nodes(&s);
        s.patch(InstrumentDecl::new("i", SynthConfig)).unwrap();
        assert_eq!(nodes(&s), before + 3, "the node, its queue and its strip");

        let patched = s.patch(Declarations::<&str, Graph>::default()).unwrap();
        assert_eq!(patched.removed, ["i"]);
        assert_eq!(nodes(&s), before);
    }

    /// **A key that changes between a node and an instrument is re-added each way**
    /// and no part is left behind: three nodes as an instrument, one as a node.
    #[test]
    fn a_key_changing_kind_leaves_no_orphan_parts() {
        let mut s = session();
        let before = nodes(&s);
        s.patch(NodeDecl::new("i", SynthConfig)).unwrap();
        assert_eq!(nodes(&s), before + 1);

        s.patch(InstrumentDecl::new("i", SynthConfig)).unwrap();
        assert_eq!(nodes(&s), before + 3);

        s.patch(NodeDecl::new("i", SynthConfig)).unwrap();
        assert_eq!(nodes(&s), before + 1);
    }

    /// **A clip and a live input go with the key a patch drops**: the clip, its
    /// transform and the inlet are three nodes beside the target, all gone with it.
    #[test]
    fn a_clip_and_a_live_input_leave_no_node_with_their_key() {
        use tutti_midi_runtime::TimedMidiEvent;
        use tutti_units::Beat;

        let mut s = session();
        s.patch(NodeDecl::new("target", ForkByClone(Voice)))
            .unwrap();
        let declared = nodes(&s);
        let on = tutti_fixtures::midi::note_on(tutti_ump::MidiChannel::FIRST, 60, 0x8000);
        s.midi()
            .play_clip(
                &"target",
                Beat::new(0.0),
                [TimedMidiEvent::new(Beat::new(0.0), on).unwrap()],
            )
            .unwrap();
        let _live = s.midi().input(&"target").unwrap();
        assert_eq!(
            nodes(&s),
            declared + 3,
            "the clip, its transform and the inlet"
        );

        s.patch(NodeDecl::new("other", ForkByClone(Voice))).unwrap();
        assert_eq!(nodes(&s), declared, "all three left with the key");
    }
}
