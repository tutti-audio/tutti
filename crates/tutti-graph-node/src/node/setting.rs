//! A setting's cell as one atomic word.

use tutti_rt::{AtomicCell, AtomicWord};

/// A setting's cell as one atomic word, whatever the enum it holds.
pub trait SettingCell: Send + Sync {
    /// The word the cell holds now.
    fn load_word(&self) -> u64;

    /// Stores `word`; whether it decodes as a value of the cell's enum (a word
    /// that does not leaves the cell as it was).
    fn store_word(&self, word: u64) -> bool;
}

impl<W: AtomicWord> SettingCell for AtomicCell<W> {
    fn load_word(&self) -> u64 {
        self.load().to_word()
    }

    fn store_word(&self, word: u64) -> bool {
        W::from_word(word)
            .inspect(|&value| self.store(value))
            .is_some()
    }
}
