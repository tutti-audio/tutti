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
    last: ArrayVec<&'static str, ROOM>,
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

    /// Takes in a piece the Processor ran or failed: the counts and faults in `out`, and
    /// the failure's text if it failed. A cause already in the block adds to
    /// its count.
    pub(super) fn take(&mut self, out: &ProcessOutput, failure: Option<&'static str>) {
        self.answered |= !out.unanswered() || failure.is_some();
        let counts = [
            (PARAMS_REFUSED, out.params_refused()),
            (INPUT_REFUSED, out.input_refused()),
            (ENTRY_REFUSED, out.entries_refused()),
            (HARMONY_LOST, out.harmony_lost()),
        ];
        for (text, n) in counts {
            if n > 0 {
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
        if !self.answered {
            return;
        }
        let more = [(RtLevel::Warn, MORE, 1)];
        let named = self.now.iter().chain(self.more.then_some(&more[0]));
        let mut keep = ArrayVec::<&'static str, ROOM>::new();
        for &(level, text, n) in named {
            if !self.last.contains(&text) {
                io.log_plugin(level, text, Offset::ZERO, &[("count", RtValue::U64(n))]);
            }
            let _ = keep.try_push(text);
        }
        self.last = keep;
    }
}
