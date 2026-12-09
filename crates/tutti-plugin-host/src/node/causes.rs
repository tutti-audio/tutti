//! What a block gives the node's log: the causes its counts, faults and
//! failures name, and the plugin's own lines.
//!
//! A cause is logged in the first block it appears after a block without it:
//! the count (the [`BlockLosses`](crate::BlockLosses) and the Processor's own)
//! is what an app acts on, and the record is for a person, so a fault that
//! stays stuck is one record, not one per block. A line is logged every time,
//! at the start of the piece that carried it. Fixed size throughout.

use arrayvec::ArrayVec;
use tutti_buffers::Float;
use tutti_graph_node::{Io, Offset, RtLevel, RtRecord, RtTarget, RtValue};
use tutti_plugin_types::{MAX_FAULTS, ProcessOutput};

/// The causes a block can name: each of the four counts its `ProcessOutput`
/// holds, each fault, and a failed piece's text.
const ROOM: usize = 4 + MAX_FAULTS + 1;

/// The texts a block can log: its causes, and [`MORE`] when they overflowed.
const NAMED: usize = ROOM + 1;

/// The plugin's lines a block keeps for its node call, beyond the call's four
/// record slots: the lines of a block's pieces, each logged at its piece. A
/// line past them is counted lost by its target and level.
const LINES: usize = 8;

/// The targets and levels a dropped line is counted under, in the order
/// [`slot`] numbers them.
const TARGETS: [RtTarget; 2] = [RtTarget::Rt, RtTarget::Plugin];
const LEVELS: [RtLevel; 5] = [
    RtLevel::Error,
    RtLevel::Warn,
    RtLevel::Info,
    RtLevel::Debug,
    RtLevel::Trace,
];

/// The row and column of a line's target and level in the counts: an index
/// into [`TARGETS`] and [`LEVELS`]. Exhaustive, so a new variant of either
/// enum does not compile until it is numbered.
fn slot(line: &RtRecord) -> (usize, usize) {
    let target = match line.target() {
        RtTarget::Rt => 0,
        RtTarget::Plugin => 1,
    };
    let level = match line.level() {
        RtLevel::Error => 0,
        RtLevel::Warn => 1,
        RtLevel::Info => 2,
        RtLevel::Debug => 3,
        RtLevel::Trace => 4,
    };
    (target, level)
}

/// What the record says of each count a Processor leaves in its
/// `ProcessOutput`.
const PARAMS_REFUSED: &str = "the plugin refused a parameter write";
const INPUT_REFUSED: &str = "the host refused an input message";
const INPUT_PULL_REFUSED: &str = "the host refused an input pull of the plugin";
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
    // The plugin's lines this block, each with the start of its piece.
    lines: ArrayVec<(RtRecord, Offset), LINES>,
    // Lines that found no room in `lines`, by target and level.
    lines_over: [[u64; LEVELS.len()]; TARGETS.len()],
}

impl Causes {
    pub(super) fn new() -> Self {
        Self {
            now: ArrayVec::new(),
            last: ArrayVec::new(),
            more: false,
            answered: false,
            lines: ArrayVec::new(),
            lines_over: Default::default(),
        }
    }

    /// Opens a block.
    pub(super) fn begin(&mut self) {
        self.now.clear();
        self.more = false;
        self.answered = false;
        self.lines.clear();
        self.lines_over = Default::default();
    }

    /// Takes in a piece the Processor ran or failed: the counts in `out` if it
    /// ran, its faults, and the failure's text if it failed. A cause already in the block adds to
    /// its count. The plugin's lines in `out` are kept for the piece that begins
    /// at `start`.
    pub(super) fn take(
        &mut self,
        out: &ProcessOutput,
        failure: Option<&'static str>,
        start: Offset,
    ) {
        for &line in &out.lines {
            if self.lines.try_push((line, start)).is_err() {
                let (target, level) = slot(&line);
                self.lines_over[target][level] += 1;
            }
        }
        self.answered |= !out.unanswered() || failure.is_some();
        let counts = [
            (PARAMS_REFUSED, out.params_refused()),
            (INPUT_REFUSED, out.input_refused()),
            (ENTRY_REFUSED, out.entries_refused()),
            (HARMONY_LOST, out.harmony_lost()),
        ];
        // The node counts these only for a piece that ran, so a failed
        // piece's are not named; it counts the refused input pulls for a
        // failed piece too, so those are named either way: the record and
        // the loss total stay in step.
        if out.input_pulls_refused() > 0 {
            self.add(
                RtLevel::Warn,
                INPUT_PULL_REFUSED,
                out.input_pulls_refused() as u64,
            );
        }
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

    /// Ends the block: logs each cause the last block did not have, keeps this
    /// block's as the last's, then logs each line at its piece. The call has
    /// four record slots for all of them: a record past them is counted lost by
    /// the graph. A line this block had no room to keep is counted by the graph
    /// as lost too, by its target and level (`Io::count_lost_lines`), which
    /// leaves out what the block's filter would not take.
    pub(super) fn finish<F: Float>(&mut self, io: &Io<'_, F>) {
        self.edge(|level, text, n| {
            io.log_plugin(level, text, Offset::ZERO, &[("count", RtValue::U64(n))]);
        });
        for (line, at) in &self.lines {
            io.log_line(line, *at);
        }
        for (target, row) in TARGETS.iter().zip(&self.lines_over) {
            for (level, n) in LEVELS.iter().zip(row) {
                if *n > 0 {
                    io.count_lost_lines(*target, *level, *n);
                }
            }
        }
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

    /// **`slot` numbers a line by its place in `TARGETS` and `LEVELS`**: the
    /// finish loop reads the counts by those arrays, so a reordered array would
    /// file a count under the wrong target or level.
    #[test]
    fn a_slot_is_the_place_of_its_target_and_level_in_the_arrays() {
        for (i, target) in TARGETS.into_iter().enumerate() {
            for (j, level) in LEVELS.into_iter().enumerate() {
                assert_eq!(slot(&RtRecord::line(level, target, "x")), (i, j));
            }
        }
    }

    /// One block whose pieces fail with more distinct texts than the block
    /// has room for, and what it logs.
    fn overflowing_block(causes: &mut Causes) -> Vec<&'static str> {
        const TEXTS: [&str; ROOM + 2] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
        causes.begin();
        for why in TEXTS {
            causes.take(&ProcessOutput::default(), Some(why), Offset::ZERO);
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
