//! A `loom` model of [`handoff`]: the shipped code, whose atomics, slot cell and
//! `Arc` are loom's under the flag (see `src/handoff.rs`).
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p tutti-rt --release --test handoff_loom -- --nocapture
//! ```
//!
//! Over every interleaving:
//!
//! - **a value is in one place**: after the threads join, each value lent is in
//!   exactly one of a withdrawn recall, a returned slot, the audio end, or the
//!   control end's hands (a refused lend), and it drops exactly once; loom's
//!   cell checks that no two threads reach the slot at once;
//! - **a recall is never lost**: a value the audio end still holds after the
//!   join comes back at its next poll, with `last` run on it;
//! - **a lend racing a return** (the control end lends a second value while
//!   the audio end returns the first) loses and duplicates neither;
//! - **lends overlapping the polls** are ordered with them: the take sees the
//!   lend's write, and a second lend writes only after the first was taken.
//! - **a lend never erases a recall** for a value the audio end still holds
//!   (Core's review of #494): the lend is refused and the value comes back.
//! - **the audio end going away destroys nothing**: dropped at any point of a
//!   lend, a recall and a second lend, every value lent ends in the control
//!   end's hands (taken, withdrawn or refused), and none drops before the
//!   control end drops it;
//! - **a reason is one a recall or a relabel wrote, and a lend's value is
//!   found**: the mark and its reason are one word, so a read never has one
//!   without the other; an audio end that read the reason of a recall and later
//!   reads none (a lend cleared it) finds the lent value at its next poll;
//! - **a relabel races a lend and the audio end's reads**: a reader that read
//!   the relabelled reason never reads the earlier one afterwards, and a
//!   relabel after a lend never marks the value away again;
//! - **the ends dropped against each other**, the audio end holding a value,
//!   free it exactly once.

#![cfg(loom)]

use std::sync::atomic::{AtomicUsize, Ordering};

use loom::thread;
use tutti_rt::{AtomicWord, Handback, Handoff, Rt, handoff};

/// Executions loom ran, to report.
static RUNS: AtomicUsize = AtomicUsize::new(0);

/// A value that records whether `last` ran on it and counts its drops.
struct Tracked {
    id: u32,
    stopped: bool,
    drops: std::sync::Arc<AtomicUsize>,
}

impl Tracked {
    fn new(id: u32, drops: &std::sync::Arc<AtomicUsize>) -> Self {
        Self {
            id,
            stopped: false,
            drops: std::sync::Arc::clone(drops),
        }
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn stop(v: &mut Tracked) {
    v.stopped = true;
}

/// The control end lends, the audio end polls twice, the control end recalls
/// meanwhile; the value ends in one place and a recall still owed is honoured.
#[test]
fn a_lent_value_is_in_one_place_and_a_recall_is_never_lost() {
    loom::model(|| {
        RUNS.fetch_add(1, Ordering::Relaxed);
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        let (mut hand, mut rt): (Handoff<Tracked>, Rt<Tracked>) = handoff();
        assert!(hand.lend(Tracked::new(1, &drops)).is_ok());

        let audio = thread::spawn(move || {
            for _ in 0..2 {
                let _ = rt.poll(stop);
            }
            rt
        });
        let withdrawn = hand.recall(());
        let mut rt: Rt<Tracked> = audio.join().unwrap();

        let returned = hand.take().map(Handback::into_inner);
        let held = rt.held().is_some();
        let places =
            usize::from(withdrawn.is_some()) + usize::from(returned.is_some()) + usize::from(held);
        assert_eq!(places, 1, "the value is in one place");
        if let Some(v) = &returned {
            assert!(v.stopped, "returned only after `last`");
        }
        if let Some(v) = &withdrawn {
            assert!(!v.stopped, "a withdrawn offer never reached the audio end");
        }
        if held {
            // Recalled while the audio end held it and after its last poll:
            // the bit is still raised, so the next poll returns it.
            assert!(rt.poll(stop).is_none(), "a recall is never lost");
            let Some(Handback::Recalled(back)) = hand.take() else {
                panic!("returned by the poll");
            };
            assert!(back.stopped);
        }
        drop((withdrawn, returned, hand, rt));
        assert_eq!(drops.load(Ordering::SeqCst), 1, "dropped once");
    });
    println!("handoff_loom: {} executions", RUNS.load(Ordering::Relaxed));
}

/// The audio end returns the first value while the control end lends a
/// second: each ends in one place, and both drop once.
#[test]
fn a_lend_racing_a_return_loses_and_duplicates_nothing() {
    loom::model(|| {
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        let (mut hand, mut rt): (Handoff<Tracked>, Rt<Tracked>) = handoff();
        assert!(hand.lend(Tracked::new(1, &drops)).is_ok());
        assert!(rt.poll(stop).is_some(), "taken");
        assert!(hand.recall(()).is_none(), "held by the audio end");

        let audio = thread::spawn(move || {
            let _ = rt.poll(stop);
            rt
        });
        let refused = hand.lend(Tracked::new(2, &drops)).err();
        let mut rt = audio.join().unwrap();

        let mut ids = Vec::new();
        if let Some(v) = &refused {
            ids.push(v.id);
        }
        if let Some(v) = rt.held() {
            ids.push(v.id);
        }
        // The slot: either the returned first value, or the second on offer.
        let returned = hand.take().map(Handback::into_inner);
        if let Some(v) = &returned {
            ids.push(v.id);
        }
        let offered = hand.recall(());
        if let Some(v) = &offered {
            ids.push(v.id);
        }
        ids.sort_unstable();
        assert_eq!(ids, [1, 2], "each value in one place");
        drop((refused, returned, offered, hand, rt));
        assert_eq!(drops.load(Ordering::SeqCst), 2, "each dropped once");
    });
}

/// The control end lends twice while the audio end polls twice, so the slot
/// passes between the threads while both run: a lend's write must be seen by
/// the take that follows it, and a second lend's write must follow the take of
/// the first. Each value ends in one place and drops once.
#[test]
fn lends_overlapping_the_polls_are_ordered_with_them() {
    loom::model(|| {
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        let (mut hand, mut rt): (Handoff<Tracked>, Rt<Tracked>) = handoff();
        let audio = thread::spawn(move || {
            for _ in 0..2 {
                let _ = rt.poll(stop);
            }
            rt
        });
        assert!(
            hand.lend(Tracked::new(1, &drops)).is_ok(),
            "the slot was empty"
        );
        // Without it loom never schedules the audio end's take between the
        // two lends (counted: no execution of 49 had the second lend land);
        // with it, 84 of 262 do.
        thread::yield_now();
        let refused = hand.lend(Tracked::new(2, &drops)).err();
        let mut rt = audio.join().unwrap();

        let mut ids = Vec::new();
        if let Some(v) = rt.held() {
            ids.push(v.id);
        }
        if let Some(v) = &refused {
            ids.push(v.id);
        }
        let offered = hand.recall(());
        if let Some(v) = &offered {
            ids.push(v.id);
        }
        ids.sort_unstable();
        assert_eq!(ids, [1, 2], "each value in one place");
        drop((refused, offered, hand, rt));
        assert_eq!(drops.load(Ordering::SeqCst), 2, "each dropped once");
    });
}

/// Core's sequence on #494: the audio end holds A, a recall is raised, and the
/// control end lends B while the audio end polls. The recall is never erased:
/// A comes back (now or at the next poll), and B is refused, never offered in
/// A's place.
#[test]
fn a_lend_never_erases_a_recall_for_a_held_value() {
    loom::model(|| {
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        let (mut hand, mut rt): (Handoff<Tracked>, Rt<Tracked>) = handoff();
        assert!(hand.lend(Tracked::new(1, &drops)).is_ok());
        assert!(rt.poll(stop).is_some(), "A taken");
        assert!(hand.recall(()).is_none(), "A is held: the bit is raised");

        let audio = thread::spawn(move || {
            let _ = rt.poll(stop);
            rt
        });
        let refused = hand.lend(Tracked::new(2, &drops)).err();
        let mut rt = audio.join().unwrap();

        assert_eq!(refused.as_ref().map(|v| v.id), Some(2), "B is refused");
        // A was returned by the poll, or is returned by the next one: the
        // recall is still raised.
        let _ = rt.poll(stop);
        let Some(Handback::Recalled(back)) = hand.take() else {
            panic!("A comes back, by the recall");
        };
        assert_eq!(back.id, 1);
        assert!(back.stopped);
        assert!(rt.held().is_none());
        drop((refused, back, hand, rt));
        assert_eq!(drops.load(Ordering::SeqCst), 2, "each dropped once");
    });
}

/// The audio end polls up to `polls` times and is then dropped, while the
/// control end recalls and lends a second value. Whatever the interleaving,
/// the control end ends with both values and the primitive destroyed neither.
fn the_audio_end_goes_after(polls: usize) {
    loom::model(move || {
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        let (mut hand, mut rt): (Handoff<Tracked>, Rt<Tracked>) = handoff();
        assert!(hand.lend(Tracked::new(1, &drops)).is_ok());
        let audio = thread::spawn(move || {
            for _ in 0..polls {
                let _ = rt.poll(stop);
            }
            drop(rt);
        });
        let mut mine = Vec::new();
        mine.extend(hand.recall(()));
        mine.extend(hand.lend(Tracked::new(2, &drops)).err());
        audio.join().unwrap();
        assert!(hand.borrower_gone());
        // What the audio end returned at a poll or left as it went, and what
        // is still on offer to nobody.
        for home in [hand.take(), hand.take()].into_iter().flatten() {
            // How it came home is what was done to it: `last` ran on a
            // recalled value and on no other.
            match home {
                Handback::Recalled(v) => {
                    assert!(v.stopped, "recalled: `last` ran");
                    mine.push(v);
                }
                Handback::Dropped(v) => {
                    assert!(!v.stopped, "dropped: as it was");
                    mine.push(v);
                }
            }
        }
        mine.extend(hand.recall(()));
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "the audio end's drop destroys nothing"
        );
        let mut ids: Vec<u32> = mine.iter().map(|v| v.id).collect();
        ids.sort_unstable();
        assert_eq!(ids, [1, 2], "the control end has every value it lent");
        let last = mine.pop().expect("two values");
        let refused = hand.lend(last).expect_err("a lend to nobody is refused");
        drop((mine, refused, hand));
        assert_eq!(drops.load(Ordering::SeqCst), 2, "each dropped once");
    });
}

/// Dropped before it ever polled: the offer is withdrawn or still on offer,
/// never taken by a drop.
#[test]
fn an_audio_end_dropped_before_a_poll_destroys_nothing() {
    the_audio_end_goes_after(0);
}

/// Dropped after a poll that may have taken the value, answered the recall,
/// or cleared a stale one: the held value comes back as the audio end goes.
#[test]
fn an_audio_end_dropped_after_a_poll_returns_what_it_holds() {
    the_audio_end_goes_after(1);
}

/// Dropped after two polls, so a value returned at the second and one held
/// through both are covered as well.
#[test]
fn an_audio_end_dropped_after_two_polls_destroys_nothing() {
    the_audio_end_goes_after(2);
}

/// The two ends dropped at once, the audio end holding a value: whichever
/// goes last frees it, once.
#[test]
fn the_ends_dropped_against_each_other_free_a_held_value_once() {
    loom::model(|| {
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        let (mut hand, mut rt): (Handoff<Tracked>, Rt<Tracked>) = handoff();
        assert!(hand.lend(Tracked::new(1, &drops)).is_ok());
        assert!(rt.poll(stop).is_some(), "held");
        let audio = thread::spawn(move || drop(rt));
        drop(hand);
        audio.join().unwrap();
        assert_eq!(drops.load(Ordering::SeqCst), 1, "freed once");
    });
}

/// Why a value was recalled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, AtomicWord)]
enum Why {
    Rate,
    Restart,
}

/// The audio end holds a value; the control end recalls it for a reason,
/// collects it and lends a second. Whatever the interleaving, a reason the
/// audio end reads is one a recall wrote, and once it has read the recall's
/// reason, a later read of none means the lend is on offer: the next poll
/// finds it.
#[test]
fn an_audio_end_that_reads_no_reason_after_a_lend_finds_the_value() {
    loom::model(|| {
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        let (mut hand, mut rt) = handoff::<Tracked, Why>();
        assert!(hand.lend(Tracked::new(1, &drops)).is_ok());
        assert!(rt.poll(stop).is_some(), "taken");

        let audio = thread::spawn(move || {
            let mut saw_reason = false;
            for _ in 0..3 {
                let polled = rt.poll(stop).is_some();
                match rt.away() {
                    Some(_) => saw_reason = true,
                    None if saw_reason && !polled => {
                        assert!(
                            rt.poll(stop).is_some(),
                            "no reason after a lend: the value is on offer"
                        );
                    }
                    None => {}
                }
            }
            rt
        });
        assert!(hand.recall(Why::Rate).is_none(), "held");
        assert!(
            hand.recall(Why::Restart).is_none(),
            "still held or returned"
        );
        // The control end collects the value once the audio end returned it,
        // then lends the second; the lend is refused until the bit is clear.
        let second = Tracked::new(2, &drops);
        let mut back = None;
        let mut lent = Some(second);
        for _ in 0..3 {
            back = back.or_else(|| hand.take());
            if let Some(v) = lent.take() {
                lent = hand.lend(v).err();
            }
            thread::yield_now();
        }
        let mut rt = audio.join().unwrap();
        drop((back, lent, hand, rt.take_held()));
        drop(rt);
    });
}

/// The audio end holds a value; the control end recalls it for a rate, then
/// relabels the recall a restart, collects the value and lends a second.
/// Whatever the interleaving, a reader that saw the restart never sees the
/// rate afterwards (one writer, one word), a read of none after a reason means
/// the lend is on offer, and the relabel the lend overtook marks nothing away.
#[test]
fn a_relabel_racing_a_lend_never_marks_a_lent_value_away() {
    loom::model(|| {
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        let (mut hand, mut rt) = handoff::<Tracked, Why>();
        assert!(hand.lend(Tracked::new(1, &drops)).is_ok());
        assert!(rt.poll(stop).is_some(), "taken");
        assert!(hand.recall(Why::Rate).is_none(), "held");

        let audio = thread::spawn(move || {
            let (mut saw_restart, mut saw_reason) = (false, false);
            for _ in 0..3 {
                let polled = rt.poll(stop).is_some();
                match rt.away() {
                    Some(Why::Restart) => (saw_restart, saw_reason) = (true, true),
                    Some(Why::Rate) => {
                        assert!(
                            !saw_restart,
                            "a reader never goes back to an earlier reason"
                        );
                        saw_reason = true;
                    }
                    None if saw_reason && !polled => {
                        assert!(rt.poll(stop).is_some(), "no reason after a lend: on offer");
                    }
                    None => {}
                }
            }
            rt
        });
        hand.relabel(Why::Restart);
        let mut back = None;
        let mut lent = Some(Tracked::new(2, &drops));
        for _ in 0..3 {
            back = back.or_else(|| hand.take());
            if let Some(v) = lent.take() {
                lent = hand.lend(v).err();
            }
            thread::yield_now();
        }
        let mut rt = audio.join().unwrap();
        let lent_away = lent.is_none();
        hand.relabel(Why::Rate);
        if lent_away {
            assert_eq!(rt.away(), None, "a relabel after a lend marks nothing away");
        } else {
            assert_eq!(rt.away(), Some(Why::Rate), "still away: relabelled");
        }
        drop((back, lent, hand, rt.take_held()));
        drop(rt);
    });
}
