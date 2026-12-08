//! The project timecode: the SMPTE position of transport position zero.

use std::sync::Arc;

use tutti_music::SmpteTimecode;
use tutti_rt::{AtomicCell, AtomicWord};

/// The project's timecode, or none: the SMPTE position the transport's zero is
/// stated at, and the frame rate time code is counted at. Time code a node
/// sends (MTC, an MMC Locate) is this plus the transport's time, in whole
/// frames.
///
/// A handle; a clone is the same timecode. The control side
/// [`store`](Self::store)s, the audio side [`load`](Self::load)s once per
/// block: one word, wait-free on both sides.
#[derive(Clone, Debug)]
pub struct ProjectTimecode(Arc<AtomicCell<Word>>);

/// The cell's word: a timecode's bits, or a bit past them for none.
#[derive(Clone, Copy, Debug)]
struct Word(Option<SmpteTimecode>);

/// The word of no timecode: above every `u32` a timecode encodes to.
const NONE: u64 = 1 << 32;

impl AtomicWord for Word {
    fn to_word(self) -> u64 {
        self.0
            .map_or(NONE, |timecode| u64::from(timecode.to_bits()))
    }

    fn from_word(word: u64) -> Option<Self> {
        if word == NONE {
            return Some(Self(None));
        }
        let bits = u32::try_from(word).ok()?;
        SmpteTimecode::from_bits(bits).map(|timecode| Self(Some(timecode)))
    }
}

impl ProjectTimecode {
    /// A project with no timecode.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(AtomicCell::new(Word(None))))
    }

    /// Makes `timecode` the project's, or none.
    pub fn store(&self, timecode: Option<SmpteTimecode>) {
        self.0.store(Word(timecode));
    }

    /// The project's timecode now. Wait-free.
    #[must_use]
    pub fn load(&self) -> Option<SmpteTimecode> {
        self.0.load().0
    }
}

impl Default for ProjectTimecode {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_music::{SmpteFrameRate, TimecodeHours, TimecodeMinutes, TimecodeSeconds};

    /// A stored timecode reads back whole through every handle, and `None`
    /// clears it.
    #[test]
    fn a_stored_timecode_reads_back_through_every_clone_and_none_clears_it() {
        let timecode = ProjectTimecode::new();
        assert_eq!(timecode.load(), None);
        let at = SmpteTimecode::new(
            TimecodeHours::of(1),
            TimecodeMinutes::of(2),
            TimecodeSeconds::of(3),
            4,
            SmpteFrameRate::Fps25,
        );
        let other = timecode.clone();
        other.store(at);
        assert_eq!(timecode.load(), at);
        timecode.store(None);
        assert_eq!(other.load(), None);
    }
}
