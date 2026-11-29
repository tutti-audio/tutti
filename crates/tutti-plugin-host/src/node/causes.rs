//! The causes a block's counts, faults and failures give the node's log.
//!
//! A cause is logged in the first block it appears after a block without it:
//! the count (the [`BlockLosses`](crate::BlockLosses) and the Processor's own)
//! is what an app acts on, and the record is for a person, so a fault that
//! stays stuck is one record, not one per block. Fixed size throughout.

use arrayvec::ArrayVec;
use tutti_buffers::Float;
use tutti_graph::{Io, Offset, RtLevel, RtValue};
use tutti_plugin_types::{MAX_FAULTS, ProcessOutput};

/// The causes a block can name: each of the four counts its `ProcessOutput`
/// holds, each fault, and a failed piece's text.
const ROOM: usize = 4 + MAX_FAULTS + 1;

/// The texts a block can log: its causes, and [`MORE`] when they overflowed.
const NAMED: usize = ROOM + 1;

/// What the record says of each count a Processor leaves in its
/// `ProcessOutput`.
const PARAMS_REFUSED: &str = "the plugin refused a parameter write";
const INPUT_REFUSED: &str = "the host refused an input message";
const ENTRY_REFUSED: &str = "the plugin refused an audio entry";
const HARMONY_LOST: &str = "chord or scale past the chunk's room";

/// What the record says when the block named more causes than it has room for.
const MORE: &str = "more plugin faults than a block names";

/// One cause of this block: its level, text, and how often it happened.
type Cause = (RtLevel, &'static str, u64);

/// The causes of the block in progress and the texts of the last block's.
pub(super) struct Causes {
    now: ArrayVec<Cause, ROOM>,
    last: ArrayVec<&'static str, NAMED>,
    // A cause that found no room in `now`.
    more: bool,
    // Whether a piece of this block ran or failed, and was answered: a block that did not leaves
    // `last` as it was, since it says nothing of the plugin.
    answered: bool,
}

impl Causes {
    pub(super) fn new() -> Self {
        Self {
            now: ArrayVec::new(),
            last: ArrayVec::new(),
            more: false,
            answered: false,
        }
    }

    /// Opens a block.
    pub(super) fn begin(&mut self) {
        self.now.clear();
        self.more = false;
        self.answered = false;
    }

    /// Takes in a piece the Processor ran or failed: the counts in `out` if it
    /// ran, its faults, and the failure's text if it failed. A cause already in the block adds to
    /// its count.
    pub(super) fn take(&mut self, out: &ProcessOutput, failure: Option<&'static str>) {
        self.answered |= !out.unanswered() || failure.is_some();
        let counts = [
            (PARAMS_REFUSED, out.params_refused()),
            (INPUT_REFUSED, out.input_refused()),
            (ENTRY_REFUSED, out.entries_refused()),
            (HARMONY_LOST, out.harmony_lost()),
        ];
        // The node counts a piece's counts only when it ran, so a failed
        // piece's are not named: the record follows the count.
        for (text, n) in counts {
            if n > 0 && failure.is_none() {
                self.add(RtLevel::Warn, text, n as u64);
            }
        }
        for (fault, n) in out.faults().iter() {
            self.add(fault.level(), fault.text(), u64::from(n));
        }
        if let Some(why) = failure {
            self.add(RtLevel::Warn, why, 1);
        }
    }

    fn add(&mut self, level: RtLevel, text: &'static str, n: u64) {
        if let Some(cause) = self.now.iter_mut().find(|c| c.1 == text) {
            cause.2 = cause.2.saturating_add(n);
        } else if self.now.try_push((level, text, n)).is_err() {
            self.more = true;
        }
    }

    /// Ends the block: logs each cause the last block did not have, and keeps
    /// this block's as the last's.
    pub(super) fn finish<F: Float>(&mut self, io: &Io<'_, F>) {
        self.edge(|level, text, n| {
            io.log_plugin(level, text, Offset::ZERO, &[("count", RtValue::U64(n))]);
        });
    }

    /// Gives `log` each cause of the block the last block did not have, and
    /// keeps this block's as the last's. An unanswered block keeps the last's.
    fn edge(&mut self, mut log: impl FnMut(RtLevel, &'static str, u64)) {
        if !self.answered {
            return;
        }
        let more = [(RtLevel::Warn, MORE, 1)];
        let named = self.now.iter().chain(self.more.then_some(&more[0]));
        let mut keep = ArrayVec::<&'static str, NAMED>::new();
        for &(level, text, n) in named {
            if !self.last.contains(&text) {
                log(level, text, n);
            }
            // `now` holds at most ROOM and MORE is one more: every text fits.
            keep.push(text);
        }
        self.last = keep;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One block whose pieces fail with more distinct texts than the block
    /// has room for, and what it logs.
    fn overflowing_block(causes: &mut Causes) -> Vec<&'static str> {
        const TEXTS: [&str; ROOM + 2] = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
        causes.begin();
        for why in TEXTS {
            causes.take(&ProcessOutput::default(), Some(why));
        }
        let mut logged = Vec::new();
        causes.edge(|_, text, _| logged.push(text));
        logged
    }

    /// **An overflow is logged once while it lasts**: the first overflowing
    /// block logs its causes and [`MORE`], the next logs nothing.
    #[test]
    fn an_overflow_that_lasts_logs_more_once() {
        let mut causes = Causes::new();
        let first = overflowing_block(&mut causes);
        assert_eq!(first.len(), NAMED, "every cause with room, then MORE");
        assert_eq!(first.last(), Some(&MORE));
        assert!(overflowing_block(&mut causes).is_empty(), "nothing new");
    }
}
