//! `loom` model of [`OneShot`]: the shipped code, whose atomics are loom's under the
//! flag (see `src/sync.rs`).
//!
//! ```text
//! cargo xtask loom one_shot_loom
//! ```

#![cfg(loom)]

use loom::sync::Arc;
use loom::sync::atomic::{AtomicU32, Ordering};
use loom::thread;
use tutti_rt::OneShot;

struct Header {
    word: OneShot,
    setup: [AtomicU32; 2],
}

/// A reader that gets the published word sees the setup stored `Relaxed` before it.
/// Needs `publish`'s `Release` store and `get`'s `Acquire` load: with either
/// relaxed, the word is visible without the setup.
#[test]
fn a_published_word_implies_the_setup_before_it_is_visible() {
    loom::model(|| {
        let header = Arc::new(Header {
            word: OneShot::new(),
            setup: [AtomicU32::new(0), AtomicU32::new(0)],
        });
        let creator = {
            let header = Arc::clone(&header);
            thread::spawn(move || {
                header.setup[0].store(2, Ordering::Relaxed);
                header.setup[1].store(3, Ordering::Relaxed);
                header.word.publish(9);
            })
        };
        if let Some(word) = header.word.get() {
            assert_eq!(word, 9);
            assert_eq!(
                header.setup[0].load(Ordering::Relaxed),
                2,
                "setup not visible"
            );
            assert_eq!(
                header.setup[1].load(Ordering::Relaxed),
                3,
                "setup not visible"
            );
        }
        creator.join().expect("creator thread");
        assert_eq!(header.word.get(), Some(9));
    });
}
