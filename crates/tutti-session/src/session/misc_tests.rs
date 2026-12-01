//! Session machinery no declared patch reaches: a node narrowed under a declared
//! wire. A patch refuses a wire to an input the node lacks, so only a swap over
//! the `pub(crate)` graph leaves a declared route on a wire the node no longer has.

use std::time::Duration;

use tutti_buffers::ChannelLayout;
use tutti_graph::{Fade, ForkByClone};
use tutti_modulation::Macro;
use tutti_nodes::testing::{Const, Through};
use tutti_platform::Instant;
use tutti_units::{Bipolar, Gain, LineRange, SampleRate, Samples};

use crate::{
    ChannelEnds, End, MainOutput, Mention, ModProblem, ModulatorDecl, NodeDecl, Owner, PHASES,
    PhaseCx, RangeDecl, Replacement, Session, SessionEvent, WireStart,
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
    s.graph()
        .replace(
            sum,
            Replacement::new(ForkByClone(Through::new(ChannelLayout::MONO)))
                .fade(Fade::new(Samples::new(0))),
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
