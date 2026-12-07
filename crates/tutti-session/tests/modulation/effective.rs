//! `Session::get(target.effective())` on a declared node: the value a lane
//! drives a native param to, at most one block old, and the base while no lane
//! drives it. Every figure is analytic: a macro at 0.5 routed at depth 0.4
//! into a cutoff of knob 500 over `0..=1000` is `500 + 0.4 * 0.5 * 1000 = 700`.

use crate::common;
use crate::common::declared::{BLOCK, LevelConfig, Parts, cutoff, macro_patch, settle};
use crate::offline::offline_48k;
use tutti_session::{Modulatable, Target};

use tutti_session::{KeyError, Session, ValueErrorKind};
use tutti_units::{Hz, LineRange};

fn effective(s: &Session) -> f64 {
    let key = s.key::<LevelConfig>(&"level").expect("declared");
    s.get(key.cutoff().effective()).unwrap().get()
}

/// **A param no lane drives has the base for its effective value**, before
/// and after a commit and a render, and follows a base that moves.
#[test]
fn an_undriven_param_is_effective_at_its_base() {
    let mut s = offline_48k();
    s.patch(macro_patch(500.0, 1_000.0, &[])).unwrap();
    assert_eq!(effective(&s), 500.0);
    settle(&mut s);
    let _ = common::render(&mut s, 4, BLOCK);
    assert_eq!(effective(&s), 500.0);
    let key = s.key::<LevelConfig>(&"level").unwrap();
    s.set(key.cutoff().to(Hz::new(640.0))).unwrap();
    let _ = common::render(&mut s, 4, BLOCK);
    assert_eq!(effective(&s), 640.0);
}

/// **A lane moves the effective value and leaves the base**; a range narrower
/// than the lane's figure holds the effective value and not the base ("a narrowed
/// range never destroys the base"), and widened again the figure is 700; with the
/// route left out of the patch the effective value is the base again after a
/// block.
#[test]
fn a_lane_moves_the_effective_value_and_never_the_base() {
    let mut s = offline_48k();
    s.patch(macro_patch(500.0, 1_000.0, &[("m", 0.5, 0.4)]))
        .unwrap();
    settle(&mut s);
    let key = s.key::<LevelConfig>(&"level").unwrap();
    let _ = common::render(&mut s, 8, BLOCK);
    let near = |s: &Session, want: f64| {
        let got = effective(s);
        assert!((got - want).abs() < 1e-3, "{got} is not {want}");
    };
    near(&s, 700.0);
    assert_eq!(s.get(key.cutoff()).unwrap(), Hz::new(500.0));

    let range = s.range_of(&cutoff()).unwrap();
    s.set(range.to(LineRange::new(Hz::new(0.0), Hz::new(600.0)).unwrap()))
        .unwrap();
    settle(&mut s);
    let _ = common::render(&mut s, 8, BLOCK);
    near(&s, 600.0);
    assert_eq!(
        s.get(key.cutoff()).unwrap(),
        Hz::new(500.0),
        "the base is not the range's"
    );

    s.set(range.to(LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap()))
        .unwrap();
    settle(&mut s);
    let _ = common::render(&mut s, 8, BLOCK);
    near(&s, 700.0);
    assert_eq!(s.get(key.cutoff()).unwrap(), Hz::new(500.0));

    s.patch(macro_patch(500.0, 1_000.0, &[])).unwrap();
    settle(&mut s);
    let _ = common::render(&mut s, 8, BLOCK);
    assert_eq!(effective(&s), 500.0);
}

/// **An effective read of a node that is gone fails at the call**, as a base
/// read does.
#[test]
fn an_effective_read_of_a_removed_node_is_no_such_target() {
    let mut s = offline_48k();
    s.patch(macro_patch(500.0, 1_000.0, &[])).unwrap();
    let key = s.key::<LevelConfig>(&"level").unwrap();
    let cutoff = key.cutoff();
    s.patch(Parts::default()).unwrap();
    assert_eq!(
        s.key::<LevelConfig>(&"level").unwrap_err(),
        KeyError::Undeclared("level")
    );
    let err = s.get(cutoff.effective()).unwrap_err();
    assert_eq!(err.kind, ValueErrorKind::NoSuchTarget);
}
