//! A range is a range of the end's unit (`LineRange`, or an `ArcRange` for a
//! bearing), so a backwards or NaN one is unwritable. Its value afterwards is the
//! `RangeTarget`'s: it bounds the effective value and never the base.

use crate::common::declared::{LevelConfig, Parts, cutoff, macro_patch, settle};
use crate::offline::offline_48k;
use tutti_session::Target;

use tutti_session::RangeDecl;
use tutti_units::{Hz, LineRange};

/// **A range keeps its bounds at the unit's width.** `Hz` is `f64`; a bound `f32`
/// rounds to another figure is declared and read back as given.
#[test]
fn a_range_keeps_bounds_f32_cannot_hold() {
    let (lo, hi) = (100.0 + 1.0 / 1_048_576.0, 4_000.0 + 1.0 / 1_048_576.0);
    assert_ne!(f64::from(lo as f32), lo, "f32 loses the lower bound");
    assert_ne!(f64::from(hi as f32), hi, "f32 loses the upper bound");
    let mut s = offline_48k();
    let level = tutti_session::NodeDecl::new("level", LevelConfig::new());
    let mut d = Parts::default();
    d.extend([RangeDecl::new(
        level.ends().cutoff(),
        LineRange::new(Hz::new(lo), Hz::new(hi)).unwrap(),
    )]);
    d.extend([level]);
    s.patch(d).unwrap();
    let range = s.range_of(&cutoff()).unwrap();
    assert_eq!(
        s.get(range).unwrap(),
        LineRange::new(Hz::new(lo), Hz::new(hi)).unwrap()
    );
}

/// **A range write stands**: the range the target holds is what the lane's
/// span is.
#[test]
fn a_range_write_stands() {
    let mut s = offline_48k();
    s.patch(macro_patch(500.0, 4_000.0, &[("m", 0.5, 0.4)]))
        .unwrap();
    settle(&mut s);
    let range = s.range_of(&cutoff()).unwrap();
    let narrow = LineRange::new(Hz::new(200.0), Hz::new(300.0)).unwrap();
    s.set(range.to(narrow)).unwrap();
    assert_eq!(s.get(range).unwrap(), narrow, "the target's value stands");
}
