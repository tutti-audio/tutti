use super::*;
use tutti_units::{ArcRange, Hz, LineRange, UnitParam};

/// **A range's two bounds are one publish's.** While another thread
/// publishes `-k..k` as fast as it can, a reader that lends once per
/// block never reads a `min` that is not the negation of its `max` (a
/// torn pair would), and it ends on the last publish; the cell has
/// nothing retired once the reader is idle.
#[test]
fn a_range_is_read_whole_while_another_thread_publishes() {
    use std::sync::atomic::{AtomicBool, Ordering};
    const LAST: u32 = 20_000;
    let addr: UnitAddr = UnitParam::Cutoff.into();
    let mut collector = tutti_rt::Collector::new();
    let ranges = ParamRanges::new(ParamPorts::of(&[addr]), &mut collector);
    let mut reader = ranges.readers().remove(0);
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            for k in 1..=LAST {
                let k = f64::from(k);
                assert!(ranges.store(addr, RangeView::Line { lo: -k, hi: k }));
            }
            done.store(true, Ordering::Release);
        });
        loop {
            let finished = done.load(Ordering::Acquire);
            let r = reader.load();
            let RangeView::Line { lo, hi } = r else {
                panic!("a line was published: {r:?}");
            };
            assert_eq!(lo, -hi, "one publish's bounds: {r:?}");
            if finished {
                break;
            }
        }
    });
    let last = f64::from(LAST);
    assert_eq!(
        reader.load(),
        RangeView::Line {
            lo: -last,
            hi: last
        }
    );
    assert_eq!(
        collector.tick().total(),
        0,
        "nothing is held once the reader idles"
    );
}

const AZ: UnitParam = UnitParam::Azimuth;
const EL: UnitParam = UnitParam::Elevation;

fn line(lo: f64, hi: f64) -> ParamRange {
    LineRange::new(Hz::new(lo), Hz::new(hi))
        .expect("ordered")
        .into()
}

fn arc(centre: f64, half: f64) -> ParamRange {
    ArcRange::new(Azimuth::new(centre), ArcDegrees::new(half))
        .expect("a finite arc")
        .into()
}

fn view(range: ParamRange, param: UnitParam) -> RangeView {
    range_view(range, param).expect("the range fits the param")
}

/// An arc across ±180 contains 180 (and its neighbours either side) and
/// not 0, where a line of the same ends reads the other way.
#[test]
fn an_arc_across_180_contains_180_and_not_0() {
    let behind = view(arc(180.0, 20.0), AZ);
    for v in [180.0, -180.0, 165.0, -165.0, 160.0, -160.0] {
        assert!(behind.contains(v), "{v}");
    }
    for v in [0.0, 90.0, -90.0, 159.0, -159.0] {
        assert!(!behind.contains(v), "{v}");
    }
    let line = view(line(160.0, 200.0), EL);
    assert!(line.contains(180.0) && !line.contains(-180.0));
    assert_eq!(behind.span(), 40.0);
}

/// A circular range's span is its arc's length, the whole circle for an
/// unbounded or wide one; a line's is `hi - lo`.
#[test]
fn a_circular_ranges_span_is_its_arcs_length() {
    assert_eq!(view(ParamRange::UNBOUNDED, AZ).span(), 360.0);
    assert_eq!(view(line(-180.0, 180.0), AZ).span(), 360.0);
    assert_eq!(view(arc(0.0, 90.0), AZ).span(), 180.0);
    assert_eq!(view(arc(0.0, 400.0), AZ).span(), 360.0);
    assert_eq!(view(line(-90.0, 90.0), EL).span(), 180.0);
    assert!(view(ParamRange::UNBOUNDED, EL).span().is_infinite());
    assert!(RangeView::unbounded(UnitParam::Cutoff).span().is_infinite());
}

/// `constrain` wraps for a circle (190 is -170, not 180) and clamps for a
/// line; an arc holds to its nearer end.
#[test]
fn constrain_wraps_a_circle_and_clamps_a_line() {
    let r = line(-180.0, 180.0);
    assert_eq!(view(r, AZ).constrain(190.0), -170.0);
    assert_eq!(view(r, EL).constrain(190.0), 180.0);
    let arc = view(arc(90.0, 30.0), AZ);
    assert_eq!(arc.constrain(100.0), 100.0);
    assert_eq!(arc.constrain(170.0), 120.0);
    assert_eq!(arc.constrain(10.0), 60.0);
    assert_eq!(
        arc.constrain(-170.0),
        120.0,
        "the near end is the short way round"
    );
}
