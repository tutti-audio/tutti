//! A node's automation is a declaration on its key, so it outlives a swap of the
//! node: the target still reads and writes, the declaration is still held, and
//! the curve still drives the incoming node's param.

use crate::common::declared::{LevelConfig, Parts, cutoff, last, settle};
use crate::offline::offline_48k;
use tutti_session::Target;

use std::sync::Arc;

use tutti_nodes::automation::{Breakpoint, Trajectory};
use tutti_session::{AutomateDecl, MainOutput, Mention, NodeDecl, RangeDecl, WireStart, Wires};
use tutti_units::LineRange;
use tutti_units::{Beat, Hz};

/// A trajectory holding `at` Hz from beat 0.
fn hold(at: f64) -> Trajectory<Hz> {
    let mut curve = Trajectory::new();
    curve.add_breakpoint(Breakpoint::new(Beat::new(0.0), Hz::new(at)));
    curve
}

/// A level (knob `knob`, range `0..=1000`) of the structure `tag`, automated by
/// `curve`, on the main output; swapped with no fade when `cut`.
fn patch(knob: f64, tag: u64, cut: bool, curve: &Arc<Trajectory<Hz>>) -> Parts {
    let level = NodeDecl::new("level", LevelConfig::new().cutoff(Hz::new(knob)).tag(tag));
    let level = if cut { level.unfaded() } else { level };
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
    )]);
    d.extend([AutomateDecl::new(level.ends().cutoff(), Arc::clone(curve))]);
    d.extend([Mention::new("level").connect(MainOutput).unfaded()]);
    d.extend([level]);
    d
}

/// A cutoff level (knob 300, range `0..=1000`) automated to 800, rendered once and
/// swapped for one whose knob is 400, with a fade or none. Asserts, after the
/// swap, that the target reads and writes, the declaration is held and the curve
/// plays on the incoming node.
fn swapped_keeps_automation(cut: bool) {
    let mut s = offline_48k();
    let first = Arc::new(hold(800.0));
    s.patch(patch(300.0, 0, cut, &first)).unwrap();
    settle(&mut s);
    assert_eq!(last(&mut s, 16), 800.0);

    let patched = s.patch(patch(400.0, 1, cut, &first)).unwrap();
    assert_eq!(patched.rebuilt.len(), 1, "the node is swapped");
    settle(&mut s);

    let target = s
        .automation_of(&cutoff())
        .expect("the declaration is still held");
    assert_eq!(s.get(target).unwrap(), first, "the target still reads");
    assert_eq!(
        last(&mut s, 64),
        800.0,
        "the kept curve drives the incoming node's param, not its knob (400)"
    );
    let second = Arc::new(hold(600.0));
    s.set(target.to(Arc::clone(&second)))
        .expect("the target still writes");
    assert_eq!(s.get(target).unwrap(), second);
    let _ = s.update();
    assert_eq!(
        last(&mut s, 64),
        600.0,
        "the curve drives the incoming node's param"
    );
}

/// **A crossfade swap keeps the automation target and its curve.** The target
/// answers, the declaration stays held, and the written curve (600) plays.
#[test]
fn a_crossfade_swap_keeps_the_automation() {
    swapped_keeps_automation(false);
}

/// **A swap with no fade keeps the automation target and its curve.**
#[test]
fn a_swap_keeps_the_automation() {
    swapped_keeps_automation(true);
}
