//! The session's node mixes (doc 013, "Bypass and mute are graph state", M4's
//! session half): `Graph::set_mix` and `Graph::mix` over the executor's blend
//! of a node's output with its aligned input (`tutti-graph/tests/mixing/mix.rs` pins
//! the formula, the ramp, the ends and the composition with modes; this suite
//! pins what the session adds: the call reaches the running unit, is a
//! control and not an edit, and refuses a node that is not there or a mix off
//! the scale).
//!
//! Every figure is analytic: a constant `A` through a node that halves it, so
//! the WET output is `A / 2`, the DRY output is `A` (the node has no latency,
//! so its aligned input is its input) and a mix of one half is
//! `A / 2 * 0.5 + A * 0.5`, each exact in `f32`.

use crate::committed::committed;
use crate::halve_rig::{A, Stage, all_are, chain, rig};
use tutti_graph::{Fade, ForkByClone};
use tutti_session::{NodeDecl, NodeMode, Session, SessionEvent, SetRefusal, ValueErrorKind};
use tutti_units::{Mix, Samples};

/// Each mix's steady output, through the session: WET `A / 2`, DRY `A`, one
/// half `A / 2 * 0.5 + A * 0.5`, and WET again.
#[test]
fn each_mix_reaches_the_running_node() {
    let mut r = rig();
    assert!(all_are(&r.settled(), A * 0.5), "WET is the node's output");

    r.s.set(r.halve.mix().to(Mix::DRY)).unwrap();
    assert!(all_are(&r.settled(), A), "DRY is the aligned input");

    r.s.set(r.halve.mix().to(Mix::new(0.5))).unwrap();
    assert!(
        all_are(&r.settled(), A * 0.5 * 0.5 + A * (1.0 - 0.5)),
        "one half is the blend"
    );

    r.s.set(r.halve.mix().to(Mix::WET)).unwrap();
    assert!(all_are(&r.settled(), A * 0.5), "WET again");
}

/// The mode wins over the mix, through the session: a bypassed node at a mix
/// of one half is its aligned input, and muted is `+0.0`.
#[test]
fn the_mode_wins_over_the_mix() {
    let mut r = rig();
    r.s.set(r.halve.mix().to(Mix::new(0.5))).unwrap();
    r.s.set(r.halve.mode().to(NodeMode::Bypassed)).unwrap();
    // The mode's fade is 256 frames: more blocks than a mix needs.
    for _ in 0..6 {
        r.settled();
    }
    assert!(all_are(&r.settled(), A), "bypassed passes the input");
    r.s.set(r.halve.mode().to(NodeMode::Muted)).unwrap();
    for _ in 0..6 {
        r.settled();
    }
    assert!(all_are(&r.settled(), 0.0), "muted is +0.0");
}

/// A mix reads back through `get` the moment it is written, before any
/// update, and is `WET` for a node never given one.
#[test]
fn mix_reads_back_what_was_set() {
    let mut r = rig();
    assert_eq!(r.s.get(r.halve.mix()).unwrap(), Mix::WET);
    r.s.set(r.halve.mix().to(Mix::new(0.25))).unwrap();
    assert_eq!(r.s.get(r.halve.mix()).unwrap(), Mix::new(0.25));
    r.s.set(r.halve.mix().to(Mix::DRY)).unwrap();
    assert_eq!(r.s.get(r.halve.mix()).unwrap(), Mix::DRY);
    let _ = r.settled();
    assert_eq!(r.s.get(r.halve.mix()).unwrap(), Mix::DRY);
}

/// A mix is a control: setting one marks nothing edited.
#[test]
fn a_mix_is_not_an_edit() {
    let mut r = rig();
    r.s.set(r.halve.mix().to(Mix::DRY)).unwrap();
    assert_eq!(
        committed(&r.s.update()),
        0,
        "a mix marks nothing edited, so no plan is sent"
    );
    let _ = r.settled();
}

/// A node that is no longer in the graph is refused (set and read alike); a
/// mix off the scale (NaN, negative, above one) is refused and changes
/// nothing.
#[test]
fn a_removed_node_and_a_bad_mix_are_refused() {
    let mut r = rig();
    r.s.set(r.halve.mix().to(Mix::new(0.5))).unwrap();
    for (bad, why) in [
        (f64::NAN, SetRefusal::NotFinite),
        (f64::INFINITY, SetRefusal::NotFinite),
        (-0.5, SetRefusal::OutOfRange),
        (1.5, SetRefusal::OutOfRange),
    ] {
        let refused = r.s.set(r.halve.mix().to(Mix::new(bad))).unwrap_err();
        assert_eq!(refused.kind, ValueErrorKind::Refused(why), "{bad}");
    }
    assert_eq!(r.s.get(r.halve.mix()).unwrap(), Mix::new(0.5));

    r.s.remove(r.halve).unwrap();
    let refused = r.s.set(r.halve.mix().to(Mix::DRY)).unwrap_err();
    assert_eq!(refused.kind, ValueErrorKind::NoSuchTarget);
}

/// **A swap the commit refuses leaves the last plan sounding, and setting the
/// node's mix or mode back lets the next commit through** (doc 013, "As built
/// (B3)", reversed by #570). A node at a mix of one half, or bypassed, redeclared
/// as one with no pass: the commit is refused (`CommitError::Unplaced`), so the
/// old node's figure goes on (`A/2 * 0.5 + A * 0.5`, or `A`), and once the host sets the mix to WET or the mode to Active the next
/// update commits and the new node is heard alone (`A / 4`).
#[test]
fn a_refused_replace_keeps_the_last_plan_until_the_mix_or_mode_is_set_back() {
    for bypass in [false, true] {
        let mut r = rig();
        let before = if bypass {
            r.s.set(r.halve.mode().to(NodeMode::Bypassed)).unwrap();
            A
        } else {
            r.s.set(r.halve.mix().to(Mix::new(0.5))).unwrap();
            A * 0.5 * 0.5 + A * 0.5
        };
        for _ in 0..6 {
            r.settled();
        }
        assert!(all_are(&r.settled(), before), "bypass {bypass}: before");

        r.s.patch(chain(
            NodeDecl::new("stage", ForkByClone(Stage::Quarter)).fade(Fade::new(Samples::new(0))),
        ))
        .expect("patches");
        let first = r.s.update();
        assert!(
            first
                .iter()
                .any(|e| matches!(e, SessionEvent::CommitRefused(_))),
            "bypass {bypass}: the commit is refused"
        );
        assert_eq!(committed(&first), 0, "bypass {bypass}: no plan is sent");
        for _ in 0..6 {
            r.settled();
        }
        let got = r.settled();
        assert!(
            all_are(&got, before),
            "bypass {bypass}: the refused commit leaves the last plan: {} want {before}",
            got[0]
        );
        if bypass {
            r.s.set(r.halve.mode().to(NodeMode::Active)).unwrap();
        } else {
            r.s.set(r.halve.mix().to(Mix::WET)).unwrap();
        }
        let last = r.s.update();
        assert!(
            !last
                .iter()
                .any(|e| matches!(e, SessionEvent::CommitRefused(_))),
            "bypass {bypass}: the commit goes through"
        );
        assert_eq!(committed(&last), 1, "bypass {bypass}: the plan is sent");
        for _ in 0..6 {
            r.settled();
        }
        assert!(
            all_are(&r.settled(), A * 0.25),
            "bypass {bypass}: set back, the next commit places the new node"
        );
    }
}

/// **A node with no pass refuses a bypass and a blend short of WET at the
/// call, and a batch with a refused item lands none of it**: its input would
/// have to be placed by guess (`PassError::Unplaced`). A mute and a WET mix
/// need no pass, so they land.
#[test]
fn a_node_with_no_pass_refuses_a_bypass_and_a_blend_and_lands_nothing() {
    let mut s = Session::builder().build().expect("builds");
    s.patch(chain(NodeDecl::new("stage", ForkByClone(Stage::Quarter))))
        .expect("patches");
    let q = s.key::<ForkByClone<Stage>>(&"stage").expect("declared");
    let _ = s.update();

    let refused = s.set(q.mode().to(NodeMode::Bypassed)).unwrap_err();
    assert!(
        matches!(
            refused.kind,
            ValueErrorKind::Refused(SetRefusal::Unplaced(_))
        ),
        "{refused:?}"
    );
    assert_eq!(s.get(q.mode()).unwrap(), NodeMode::Active, "nothing landed");

    let refused = s.set(q.mix().to(Mix::new(0.5))).unwrap_err();
    assert!(matches!(
        refused.kind,
        ValueErrorKind::Refused(SetRefusal::Unplaced(_))
    ));
    assert_eq!(s.get(q.mix()).unwrap(), Mix::WET, "nothing landed");

    // The batch's second item is refused: the first lands nothing either.
    let refused = s
        .set((q.mode().to(NodeMode::Muted), q.mix().to(Mix::DRY)))
        .unwrap_err();
    assert_eq!(refused.at, 1);
    assert_eq!(s.get(q.mode()).unwrap(), NodeMode::Active);

    s.set((q.mode().to(NodeMode::Muted), q.mix().to(Mix::WET)))
        .unwrap();
    assert_eq!(s.get(q.mode()).unwrap(), NodeMode::Muted);
}
