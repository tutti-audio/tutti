//! A range is a range of the end's unit, and a backwards one is refused where it
//! is declared (`RangeDecl::new`). Its value afterwards is the `RangeTarget`'s: it
//! bounds the effective value and never the base.

use crate::common::declared::{LevelConfig, Parts, cutoff, macro_patch, settle};
use crate::offline::offline_48k;

use tutti_session::{DeclarationError, Mention, RangeDecl, SetRefusal, ValueErrorKind};
use tutti_units::{Hz, Mix};

/// **A range with its start above its end is refused with both bounds, and a NaN
/// or infinite bound as not finite**; a range of one point is a range, and a
/// mix's is in `Mix`.
#[test]
fn a_backwards_or_nan_range_is_refused_at_construction() {
    assert_eq!(
        RangeDecl::new(cutoff(), Hz::new(4_000.0)..=Hz::new(100.0)).err(),
        Some(DeclarationError::Backwards {
            min: 4_000.0,
            max: 100.0
        })
    );
    assert_eq!(
        RangeDecl::new(cutoff(), Hz::new(f64::NAN)..=Hz::new(100.0)).err(),
        Some(DeclarationError::NotFinite)
    );
    assert_eq!(
        RangeDecl::new(cutoff(), Hz::new(1.0)..=Hz::new(f64::INFINITY)).err(),
        Some(DeclarationError::NotFinite)
    );
    assert!(RangeDecl::new(cutoff(), Hz::new(500.0)..=Hz::new(500.0)).is_ok());

    let mix = Mention::new("level").mix();
    assert!(RangeDecl::new(mix.clone(), Mix::new(0.0)..=Mix::new(1.0)).is_ok());
    assert!(matches!(
        RangeDecl::new(mix, Mix::new(1.0)..=Mix::new(0.0)).err(),
        Some(DeclarationError::Backwards { .. })
    ));
}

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
    d.extend([RangeDecl::new(level.ends().cutoff(), Hz::new(lo)..=Hz::new(hi)).unwrap()]);
    d.extend([level]);
    s.patch(d).unwrap();
    let range = s.range_of(&cutoff()).unwrap();
    assert_eq!(s.get(range).unwrap(), Hz::new(lo)..Hz::new(hi));
}

/// **A range write is checked at the call and lands nothing when refused**: a
/// start above the end is `Backwards`, a NaN or infinite bound `NotFinite`, and a
/// write that is accepted stands (the range the target holds is what the lane's
/// span is).
#[test]
fn a_range_write_is_refused_at_the_call() {
    let mut s = offline_48k();
    s.patch(macro_patch(500.0, 4_000.0, &[("m", 0.5, 0.4)]))
        .unwrap();
    settle(&mut s);
    let range = s.range_of(&cutoff()).unwrap();
    for (bad, why) in [
        (Hz::new(4_000.0)..Hz::new(100.0), SetRefusal::Backwards),
        (Hz::new(f64::NAN)..Hz::new(100.0), SetRefusal::NotFinite),
        (Hz::new(0.0)..Hz::new(f64::INFINITY), SetRefusal::NotFinite),
    ] {
        let refused = s.set(range.to(bad)).unwrap_err();
        assert_eq!(refused.kind, ValueErrorKind::Refused(why));
    }
    assert_eq!(
        s.get(range).unwrap(),
        Hz::new(0.0)..Hz::new(4_000.0),
        "nothing landed"
    );

    s.set(range.to(Hz::new(200.0)..Hz::new(300.0))).unwrap();
    assert_eq!(
        s.get(range).unwrap(),
        Hz::new(200.0)..Hz::new(300.0),
        "the target's value stands"
    );
}
