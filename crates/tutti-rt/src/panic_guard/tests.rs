use super::*;
use crate::tally;

/// **A contained panic answers the fallback and counts one call**: the
/// panic does not unwind out of `run`.
#[test]
fn a_panicking_body_answers_the_fallback_and_counts_one() {
    let panics = tally::<Calls>();
    let guard = PanicTally::new(panics.writer());
    let answered: i32 = guard.run(-1, || panic!("a callback body"));
    assert_eq!(answered, -1);
    assert_eq!(panics.get(), Calls::new(1));
}

/// **A returning body keeps its value and counts nothing**, and a guard runs
/// again after a contained panic.
#[test]
fn a_returning_body_keeps_its_value_and_counts_nothing() {
    let panics = tally::<Calls>();
    let guard = PanicTally::new(panics.writer());
    assert_eq!(guard.run(0_i32, || 41 + 1), 42);
    assert_eq!(panics.get(), Calls::new(0));
    let _: () = guard.run((), || panic!("once"));
    assert_eq!(guard.run(0_i32, || 7), 7);
    assert_eq!(panics.get(), Calls::new(1));
}

/// **A fuse runs its body until one panics**: a returning body answers
/// `Ran` and leaves the fuse whole.
#[test]
fn a_returning_body_answers_ran_and_leaves_the_fuse_whole() {
    let fuse = Fuse::new();
    assert_eq!(fuse.run(|| 7), Fused::Ran(7));
    assert_eq!(fuse.run(|| 8), Fused::Ran(8));
}

/// **The first panic answers `Blew`, and no later call runs its body**:
/// every call after it answers `Blown`.
#[test]
fn the_first_panic_blows_the_fuse_and_later_bodies_do_not_run() {
    let fuse = Fuse::new();
    assert_eq!(
        fuse.run(|| -> u32 { panic!("a bug in the callback") }),
        Fused::Blew
    );

    let mut ran = false;
    assert_eq!(fuse.run(|| ran = true), Fused::Blown);
    assert_eq!(fuse.run(|| -> u32 { panic!("never runs") }), Fused::Blown);
    assert!(!ran, "a blown fuse runs no body");
}
