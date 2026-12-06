use super::*;
use tutti_units::UnitParam;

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
