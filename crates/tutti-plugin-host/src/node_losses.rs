//! What a plugin node loses on the audio thread that is not a parameter point
//! or a MIDI input event: the blocks it did not render, the entries the plugin
//! refused, the MIDI out and harmony it had no room for.

use tutti_rt::{Tally, TallyWriter, tally};
use tutti_units::{Blocks, Losses};

/// One count the audio thread adds to and any thread reads.
#[derive(Debug)]
pub(crate) struct Count {
    tally: Tally<u64>,
    writer: TallyWriter<u64>,
}

impl Default for Count {
    fn default() -> Self {
        let tally = tally();
        Self {
            writer: tally.writer(),
            tally,
        }
    }
}

impl Count {
    /// `n` more. RT-safe: one relaxed add, none for zero.
    pub(crate) fn add(&self, n: u64) {
        if n > 0 {
            self.writer.add(n);
        }
    }

    /// The total so far.
    pub(crate) fn get(&self) -> u64 {
        self.tally.get()
    }

    /// A writer onto the count, for a counter that lives elsewhere.
    pub(crate) fn writer(&self) -> TallyWriter<u64> {
        self.writer.clone()
    }
}

/// The counts behind [`BlockLosses`] and the node's lost MIDI out and
/// harmony, shared between the node and its controls.
#[derive(Debug, Default)]
pub(crate) struct LossCounts {
    pub(crate) unlent: Count,
    pub(crate) restart_silent: Count,
    pub(crate) failed: Count,
    pub(crate) nonfinite: Count,
    pub(crate) entries_refused: Count,
    pub(crate) inputs_refused: Count,
    pub(crate) input_pulls_refused: Count,
    pub(crate) outside_chunk: Count,
    pub(crate) midi_out: Count,
    pub(crate) harmony: Count,
    /// Rate and render-mode changes the plugin refused, in either hosting
    /// (`Instance` counts them as the lifecycle reports them).
    pub(crate) settings_refused: Count,
}

impl LossCounts {
    pub(crate) fn blocks(&self) -> BlockLosses {
        BlockLosses {
            unlent: Blocks::new(self.unlent.get()),
            restart_silent: Blocks::new(self.restart_silent.get()),
            failed: Blocks::new(self.failed.get()),
            nonfinite: Blocks::new(self.nonfinite.get()),
            entries_refused: Blocks::new(self.entries_refused.get()),
            inputs_refused: self.inputs_refused.get(),
            input_pulls_refused: Losses::refused(self.input_pulls_refused.get()),
            outside_chunk: Losses::refused(self.outside_chunk.get()),
        }
    }
}

/// What a plugin node did not render, or the plugin did not take, since it was
/// bound ([`NodeControls::block_losses`](crate::NodeControls::block_losses)).
/// Counted in blocks and entries, not events: the MIDI such a block loses is
/// in [`dropped_midi_in`](crate::NodeControls::dropped_midi_in), except the
/// notes cut past the node's bound, which only the node's lost-event count
/// (the session plugin's `losses()`) holds. A node whose
/// Processor renders in chunks ([`Processor::chunk`](tutti_plugin_types::Processor::chunk))
/// cuts a block into pieces, and each piece is a block here: `unlent`, `failed`
/// and `nonfinite` count the pieces of such a node.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockLosses {
    /// Blocks rendered silent because the realtime end held no Processor
    /// (recalled for a rate, block-size or format change or a rebind, or not
    /// yet arrived), apart from the plugin's own restart's
    /// ([`restart_silent`](Self::restart_silent)).
    pub unlent: Blocks,
    /// Blocks rendered silent because the realtime end held no Processor while
    /// the plugin restarted: from the plugin's own restart request (ports,
    /// latency, reload, rescan) or a render mode only an activation gives, until
    /// the Processor is lent again. The same activation is deactivated and
    /// activated again; a change of rate, block size or format is a new
    /// activation and counts in [`unlent`](Self::unlent). A block is in one
    /// count.
    pub restart_silent: Blocks,
    /// Blocks rendered silent because the Processor failed or declined them
    /// (the logged cause says which).
    pub failed: Blocks,
    /// Blocks the plugin wrote a NaN or an infinity in, passed on with those
    /// samples zeroed.
    pub nonfinite: Blocks,
    /// Audio entries the plugin refused in blocks that otherwise ran (a closed
    /// or dead plugin, a missing entry, pins grown past the buffer): each a
    /// block or a piece of one that rendered silence, not a failed block.
    pub entries_refused: Blocks,
    /// Input messages the plugin's host refused, in the host's unit: a MIDI 1.0
    /// message or a whole SysEx message, not the node's events.
    pub inputs_refused: u64,
    /// Input pulls the plugin made that its host refused for want of an answer:
    /// the plugin heard an error for each, in a block that ran or failed.
    pub input_pulls_refused: Losses,
    /// Parameter points (a map's, a host write's, a lane's) on a frame outside
    /// the chunk they were placed in, skipped: the plugin never heard them.
    pub outside_chunk: Losses,
}

impl std::ops::Add for BlockLosses {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self {
            unlent: self.unlent + rhs.unlent,
            restart_silent: self.restart_silent + rhs.restart_silent,
            failed: self.failed + rhs.failed,
            nonfinite: self.nonfinite + rhs.nonfinite,
            entries_refused: self.entries_refused + rhs.entries_refused,
            inputs_refused: self.inputs_refused.saturating_add(rhs.inputs_refused),
            input_pulls_refused: self.input_pulls_refused + rhs.input_pulls_refused,
            outside_chunk: self.outside_chunk + rhs.outside_chunk,
        }
    }
}

impl std::ops::AddAssign for BlockLosses {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **Blocks sum field by field, restart-silent apart from unlent**: a swap
    /// of the plugin banks the outgoing count beside the incoming's.
    #[test]
    fn block_losses_sum_each_count_apart() {
        let a = BlockLosses {
            unlent: Blocks::new(1),
            restart_silent: Blocks::new(2),
            ..BlockLosses::default()
        };
        let b = BlockLosses {
            unlent: Blocks::new(10),
            restart_silent: Blocks::new(20),
            ..BlockLosses::default()
        };
        let sum = a + b;
        assert_eq!(sum.unlent, Blocks::new(11));
        assert_eq!(sum.restart_silent, Blocks::new(22));
    }
}
