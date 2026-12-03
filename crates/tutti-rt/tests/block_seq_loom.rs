//! `loom` models of [`BlockSeq`]: the shipped code, whose atomics and fences are loom's
//! under the flag (see `src/sync.rs`).
//!
//! ```text
//! cargo xtask loom block_seq_loom
//! ```
//!
//! A ring of two slots, each a `BlockSeq` and two data words stored and loaded
//! `Relaxed`, so all the ordering is the sequence word's. Two words, so a copy that
//! spans two blocks shows two values. Block `n` lives in slot `n % 2`.

#![cfg(loom)]

use loom::sync::Arc;
use loom::sync::atomic::{AtomicU64, Ordering};
use loom::thread;
use tutti_rt::BlockSeq;

const SLOTS: usize = 2;

struct Region {
    seq: [BlockSeq; SLOTS],
    data: [[AtomicU64; 2]; SLOTS],
}

impl Region {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seq: std::array::from_fn(|_| BlockSeq::new()),
            data: std::array::from_fn(|_| [AtomicU64::new(0), AtomicU64::new(0)]),
        })
    }

    /// Block `n`, whole: `begin`, both words, `publish`.
    fn publish(&self, n: u64) {
        let slot = (n % SLOTS as u64) as usize;
        self.seq[slot].begin();
        self.data[slot][0].store(n, Ordering::Relaxed);
        self.data[slot][1].store(n, Ordering::Relaxed);
        self.seq[slot].publish(n);
    }

    /// The slot's two words when its sequence is `want` before and after the copy.
    fn read(&self, want: u64) -> Option<(u64, u64)> {
        let slot = (want % SLOTS as u64) as usize;
        if self.seq[slot].sequence() != want {
            return None;
        }
        let words = (
            self.data[slot][0].load(Ordering::Relaxed),
            self.data[slot][1].load(Ordering::Relaxed),
        );
        self.seq[slot].recheck(want).then_some(words)
    }
}

/// A reader that observes a published sequence observes the data stored before it.
/// Needs `publish`'s `Release` store and `state`'s `Acquire` load: with either
/// relaxed, the sequence is visible without the words.
#[test]
fn a_matched_sequence_implies_its_data_is_visible() {
    loom::model(|| {
        let region = Region::new();
        let writer = {
            let region = Arc::clone(&region);
            thread::spawn(move || region.publish(1))
        };
        if let Some(data) = region.read(1) {
            assert_eq!(data, (1, 1), "the sequence was visible without its data");
        }
        writer.join().expect("writer thread");
    });
}

/// Two blocks in the two slots: a reader asking for block N is never satisfied by
/// another block's data. Needs the same `Release`/`Acquire` pair, per slot.
#[test]
fn a_slot_reused_by_a_later_block_is_not_mistaken_for_an_earlier_one() {
    loom::model(|| {
        let region = Region::new();
        let writer = {
            let region = Arc::clone(&region);
            thread::spawn(move || {
                region.publish(1);
                region.publish(2);
            })
        };
        for want in 1..=2u64 {
            if let Some(data) = region.read(want) {
                assert_eq!(data, (want, want), "a read of block {want} got {data:?}");
            }
        }
        writer.join().expect("writer thread");
    });
}

/// The writer laps slot 1 (blocks 1, then 3) while a reader copies block 1: an
/// accepted read is block 1's two words, never one word of each. Needs `begin`'s
/// `Release` fence and `recheck`'s `Acquire` fence: without either, a reader that
/// loaded block 3's word rechecks block 1's sequence and accepts the torn pair.
#[test]
fn a_reader_overtaken_by_a_lapping_writer_never_accepts_a_torn_block() {
    loom::model(|| {
        let region = Region::new();
        let writer = {
            let region = Arc::clone(&region);
            thread::spawn(move || {
                for n in 1..=3u64 {
                    region.publish(n);
                }
            })
        };
        if let Some(words) = region.read(1) {
            assert_eq!(words, (1, 1), "an accepted read of block 1 was torn");
        }
        writer.join().expect("writer thread");
    });
}
