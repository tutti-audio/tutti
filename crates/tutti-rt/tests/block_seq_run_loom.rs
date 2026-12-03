//! `loom` model of [`BlockSeq`] guarding a run of samples copied through
//! [`load_samples`] and [`store_samples`]: the shipped code, whose atomics and
//! fences are loom's under the flag (see `src/sync.rs`).
//!
//! ```text
//! cargo xtask loom block_seq_run_loom
//! ```
//!
//! A ring of two slots, each a `BlockSeq` and three sample words. Block `n`
//! lives in slot `n % 2` and stores `n` in every word. The writer laps the
//! reader: it copies the whole slot while the reader copies a shorter run that
//! starts inside it, so the copies are of different lengths and overlap on some
//! words and not others. Every access is a whole sample cell at the sample's
//! width; the model asks what the sequence word decides: whether the samples an
//! accepted read returns are one block's.

#![cfg(loom)]

use loom::sync::Arc;
use loom::thread;
use tutti_rt::{BlockSeq, RingFloat, load_samples, store_samples};

const SLOTS: usize = 2;
const WORDS: usize = 3;

struct Region<T: RingFloat> {
    seq: [BlockSeq; SLOTS],
    cells: [[T::Atom; WORDS]; SLOTS],
}

impl<T: RingFloat> Region<T> {
    fn new(word: fn() -> T::Atom) -> Arc<Self> {
        Arc::new(Self {
            seq: std::array::from_fn(|_| BlockSeq::new()),
            cells: std::array::from_fn(|_| std::array::from_fn(|_| word())),
        })
    }

    /// Block `n`, whole: `begin`, every word, `publish`.
    fn publish(&self, n: u8) {
        let slot = usize::from(n) % SLOTS;
        self.seq[slot].begin();
        store_samples(&self.cells[slot], &[T::from_f32(f32::from(n)); WORDS]);
        self.seq[slot].publish(u64::from(n));
    }

    /// The last two words of the slot when its sequence is `want` before and
    /// after the copy.
    fn read(&self, want: u8) -> Option<[T; 2]> {
        let slot = usize::from(want) % SLOTS;
        if self.seq[slot].sequence() != u64::from(want) {
            return None;
        }
        let mut out = [T::default(); 2];
        load_samples(&self.cells[slot][1..], &mut out);
        self.seq[slot].recheck(u64::from(want)).then_some(out)
    }
}

/// The writer laps slot 1 (blocks 1, then 3) while a reader copies a run of
/// block 1: an accepted read is block 1's samples, never one of each block. Needs
/// `begin`'s `Release` fence and `recheck`'s `Acquire` fence; and, if the copy
/// split a sample across two accesses, a sample could be half of each.
fn a_lapped_reader_never_accepts_a_torn_run<T: RingFloat>(word: fn() -> T::Atom) {
    loom::model(move || {
        let region = Region::<T>::new(word);
        let writer = {
            let region = Arc::clone(&region);
            thread::spawn(move || {
                for n in 1..=3u8 {
                    region.publish(n);
                }
            })
        };
        if let Some(run) = region.read(1) {
            assert_eq!(
                run,
                [T::from_f32(1.0); 2],
                "an accepted read of block 1 was torn"
            );
        }
        writer.join().expect("writer thread");
    });
}

#[test]
fn an_f32_reader_overtaken_by_a_lapping_writer_never_accepts_a_torn_run() {
    a_lapped_reader_never_accepts_a_torn_run::<f32>(|| loom::sync::atomic::AtomicU32::new(0));
}

#[test]
fn an_f64_reader_overtaken_by_a_lapping_writer_never_accepts_a_torn_run() {
    a_lapped_reader_never_accepts_a_torn_run::<f64>(|| loom::sync::atomic::AtomicU64::new(0));
}
