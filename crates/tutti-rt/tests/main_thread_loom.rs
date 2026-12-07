//! A `loom` model of [`MainThread`]: the shipped code, whose atomic is loom's
//! under the flag (see `src/sync.rs`).
//!
//! ```text
//! cargo test -p tutti-rt --release --test main_thread_loom   # with the loom cfg flag set
//! ```
//!
//! Over every interleaving, **a rehome is followed**: a thread that joins the
//! rehoming thread reads the cell as homed there and not on the thread that
//! built it.

#![cfg(loom)]

use loom::sync::Arc;
use loom::thread;
use tutti_platform::MainThreadMarker;
use tutti_rt::MainThread;

fn marker() -> MainThreadMarker {
    // SAFETY: the model's threads each stand in for the main thread in turn,
    // and only one of them runs a main-thread entry at a time.
    unsafe { MainThreadMarker::new_unchecked() }
}

#[test]
fn a_rehome_is_followed_by_a_thread_that_joins_it() {
    loom::model(|| {
        let cell = Arc::new(MainThread::new(marker()));
        assert!(cell.is_current());
        let there = {
            let cell = cell.clone();
            thread::spawn(move || {
                cell.rehome(marker());
                cell.is_current()
            })
        };
        assert!(there.join().unwrap());
        assert!(!cell.is_current());
    });
}
