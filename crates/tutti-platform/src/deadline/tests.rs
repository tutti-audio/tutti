use std::time::Duration;

use super::Deadline;
use crate::Instant;

const SECOND: Duration = Duration::from_secs(1);

/// A deadline is up at its instant and after, and not before; one the clock
/// cannot hold, and `never`, are never up.
#[test]
fn a_deadline_is_up_at_its_instant_and_after() {
    let t0 = Instant::now();
    let deadline = Deadline::after(t0, SECOND * 15);
    assert!(!deadline.passed(t0));
    assert!(!deadline.passed(t0 + SECOND * 15 - Duration::from_nanos(1)));
    assert!(deadline.passed(t0 + SECOND * 15));
    assert!(deadline.passed(t0 + SECOND * 16));
    assert!(Deadline::after(t0, Duration::ZERO).passed(t0));
    let far = t0 + SECOND * (1 << 30);
    assert!(!Deadline::after(t0, Duration::MAX).passed(far));
    assert!(!Deadline::never().passed(far));
}

/// The time left runs down to zero at the deadline and stays there; a deadline
/// that never passes has none to count.
#[test]
fn the_time_left_runs_down_to_zero_at_the_deadline() {
    let t0 = Instant::now();
    let deadline = Deadline::after(t0, SECOND * 15);
    assert_eq!(deadline.left(t0), Some(SECOND * 15));
    assert_eq!(deadline.left(t0 + SECOND * 14), Some(SECOND));
    assert_eq!(deadline.left(t0 + SECOND * 15), Some(Duration::ZERO));
    assert_eq!(deadline.left(t0 + SECOND * 99), Some(Duration::ZERO));
    assert_eq!(Deadline::never().left(t0), None);
    assert_eq!(Deadline::after(t0, Duration::MAX).left(t0), None);
}

/// `sooner` is the earlier deadline, and `never` is the later of any.
#[test]
fn the_sooner_of_two_deadlines_is_the_earlier() {
    let t0 = Instant::now();
    let (near, far) = (Deadline::after(t0, SECOND), Deadline::after(t0, SECOND * 9));
    assert_eq!(near.sooner(far), near);
    assert_eq!(far.sooner(near), near);
    assert_eq!(Deadline::never().sooner(far), far);
    assert_eq!(far.sooner(Deadline::never()), far);
    assert_eq!(
        Deadline::never().sooner(Deadline::never()),
        Deadline::never()
    );
}

/// `restart` and `extend` move the end exactly; a deadline that never passes
/// stays so.
#[test]
fn restart_and_extend_move_the_end_exactly() {
    let t0 = Instant::now();
    let mut deadline = Deadline::after(t0, SECOND);
    deadline.extend(SECOND * 2);
    assert_eq!(deadline.instant(), Some(t0 + SECOND * 3));
    deadline.extend(Duration::ZERO);
    assert_eq!(deadline.instant(), Some(t0 + SECOND * 3));
    deadline.restart(t0 + SECOND, SECOND);
    assert_eq!(deadline.instant(), Some(t0 + SECOND * 2));
    let mut never = Deadline::never();
    never.extend(SECOND);
    assert_eq!(never, Deadline::never());
    assert_eq!(never.instant(), None);
}
