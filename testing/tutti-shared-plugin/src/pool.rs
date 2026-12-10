//! The thread-pool behaviour and its record (`core`, "Pool").
//!
//! Bit 31 of the mode word (`mode | .. | pool << 31`) is the behaviour: [`NONE`],
//! or [`ON_LOAD`], which makes the CLAP shell, on every state load that takes,
//! ask the host's `clap.thread-pool` for [`TASKS`] runs of its `exec` from the
//! loading thread, outside any `process` call, and run the [`TASKS`] tasks itself
//! when the host answers false. Only the CLAP shell has the call; every shell
//! keeps the bit in the mode word it saves.
//!
//! The plugin records, before it orders or repairs anything, the requests the
//! host refused and accepted, the `exec` calls it was given and the tasks it ran
//! itself, over its whole life, in the [`WORDS`] words that end the blob
//! (`Transcript::pool`); the C++ twin leaves them out.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// The plugin asks for no thread pool (the default).
pub const NONE: u32 = 0;
/// The CLAP shell asks the host's thread pool for [`TASKS`] runs on every state load.
pub const ON_LOAD: u32 = 1;
/// The tasks a pool request asks for, and the plugin runs itself on a refusal.
pub const TASKS: u32 = 4;
/// Words of the record: requests refused, requests accepted, `exec` calls the
/// host made, tasks the plugin ran itself.
pub const WORDS: usize = 4;

const REFUSED: usize = 0;
const ACCEPTED: usize = 1;
const EXEC: usize = 2;
const OWN: usize = 3;

/// The behaviour a state selected and the record of what the host answered.
#[derive(Debug, Default)]
pub struct Pool {
    behaviour: AtomicU32,
    seen: [AtomicU32; WORDS],
}

impl Pool {
    /// The behaviour bit of a mode word.
    pub(crate) fn word_bit(&self) -> u32 {
        self.behaviour.load(Relaxed) << 31
    }

    /// Takes the behaviour from a state's mode `word`.
    pub(crate) fn read_word(&self, word: u32) {
        self.behaviour.store(word >> 31, Relaxed);
    }

    /// When the state selected [`ON_LOAD`]: asks for [`TASKS`] runs through
    /// `request`, records its answer, and on a refusal runs the tasks itself.
    pub fn on_load(&self, request: impl FnOnce(u32) -> bool) {
        if self.behaviour.load(Relaxed) != ON_LOAD {
            return;
        }
        let accepted = request(TASKS);
        self.seen[if accepted { ACCEPTED } else { REFUSED }].fetch_add(1, Relaxed);
        if !accepted {
            self.seen[OWN].fetch_add(TASKS, Relaxed);
        }
    }

    /// Records one `exec` call the host made for a request.
    pub fn note_exec(&self) {
        self.seen[EXEC].fetch_add(1, Relaxed);
    }

    /// Appends the record to a state blob.
    pub(crate) fn write(&self, blob: &mut Vec<u8>) {
        for word in &self.seen {
            blob.extend_from_slice(&word.load(Relaxed).to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Core, RINGS, RINGS_LONGER};

    #[test]
    fn the_pool_bit_round_trips_beside_the_rings() {
        let core = Core::new();
        let mut blob = core.save();
        let word = 3 | RINGS_LONGER << 28 | ON_LOAD << 31;
        blob[4..8].copy_from_slice(&word.to_le_bytes());
        core.load(&blob).unwrap();
        assert_eq!((core.rings(), core.save()[7] >> 7), (RINGS_LONGER, 1));
        assert_eq!(&core.save()[4..8], &word.to_le_bytes());
        // A ring past the last behaviour is refused, not read as the pool.
        blob[4..8].copy_from_slice(&(RINGS << 28).to_le_bytes());
        assert!(core.load(&blob).is_err());
    }

    #[test]
    fn the_record_ends_the_blob_in_word_order() {
        let core = Core::new();
        let mut blob = core.save();
        blob[4..8].copy_from_slice(&(ON_LOAD << 31).to_le_bytes());
        core.load(&blob).unwrap();
        core.pool_on_load(|_| false);
        core.pool_on_load(|_| true);
        core.note_pool_exec();
        let saved = core.save();
        let tail: Vec<u32> = saved[saved.len() - 4 * WORDS..]
            .chunks(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        assert_eq!(tail, [1, 1, 1, TASKS]);
    }
}
