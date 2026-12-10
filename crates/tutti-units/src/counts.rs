//! The count units: [`Blocks`], [`Calls`], [`Chunks`], [`Messages`], [`Recoveries`],
//! [`Resyncs`] and [`UndoSteps`].
//!
//! One count unit per thing counted, so none can be added to a count of frames
//! ([`Samples`](crate::Samples)) or of any other thing. Like `Samples` each is
//! an integer that is compared, not a [`Unit`](crate::Unit): no parameter cell
//! holds it. A bare number becomes one with `new` and leaves with `get`; there
//! is no `From` either way.
//!
//! Absent on purpose:
//!
//! - `-` between two counts: an unsigned count has no safe `-`. A plain one
//!   wraps in release, and a saturating operator hides the ordering bug that
//!   produced it. The one real use, a count since a baseline reading, is
//!   named: [`Chunks::saturating_sub`] and [`Calls::saturating_sub`].
//! - `*` between two counts: a count squared is not a count.
//! - `+` with a bare `u64`: the operand could be any count; the caller says
//!   `new(n)`.
//! - `+` on [`Chunks`] and [`Resyncs`]: no caller totals them; add it with its
//!   use.
//!
//! ```compile_fail
//! use tutti_units::Resyncs;
//! let _ = Resyncs::new(1) + Resyncs::new(1);
//! ```
//!
//! ```compile_fail
//! use tutti_units::Chunks;
//! let _ = Chunks::new(1) + Chunks::new(1);
//! ```

unit! {
    /// A count of audio blocks: how many of a graph node's process calls
    /// something happened to.
    pub struct Blocks(u64): Display, Counted, Saturating;
}

unit! {
    /// A count of calls: how many calls something happened to.
    pub struct Calls(u64): Display, Counted, Saturating;
}

unit! {
    /// A count of transfer chunks: how many chunks of a pipelined transfer
    /// something happened to.
    pub struct Chunks(u64): Display, Counted;
}

unit! {
    /// A count of MIDI messages: how many messages something happened to (a
    /// message the host cannot translate for a map entry).
    pub struct Messages(u64): Display, Counted, Saturating;
}

unit! {
    /// A count of refused events a node later wrote (a note-off sent again).
    /// Subtracted from the refusals to give what never arrived, so it is no
    /// [`Losses`](crate::Losses): a loss count would add it to them.
    pub struct Recoveries(u64): Display, Counted, Saturating;
}

unit! {
    /// A count of re-anchors: how many times a MIDI input's clock map was set
    /// again on a reading instead of following it (a reading too far off the
    /// prediction, or one the map refused and was rebuilt on).
    pub struct Resyncs(u64): Display, Counted;
}

unit! {
    /// A count of undo steps: how many steps of an edit log something
    /// happened to (dropped when the log is over its cap).
    pub struct UndoSteps(u64): Display, Counted, Saturating;
}

impl Chunks {
    /// Returns the chunks counted since `earlier`, a reading of the same
    /// running count: `self - earlier`, or zero when `earlier` is the later
    /// one (the count was reset between the readings).
    #[inline]
    #[must_use]
    pub const fn saturating_sub(self, earlier: Chunks) -> Chunks {
        Chunks(self.0.saturating_sub(earlier.0))
    }
}

impl Calls {
    /// Returns the calls counted since `earlier`, a reading of the same
    /// running count: `self - earlier`, or zero when `earlier` is the later
    /// one (the count was reset between the readings).
    #[inline]
    #[must_use]
    pub const fn saturating_sub(self, earlier: Calls) -> Calls {
        Calls(self.0.saturating_sub(earlier.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_round_trips_through_new_and_get_and_orders() {
        assert_eq!(Blocks::new(7).get(), 7);
        assert_eq!(Calls::ZERO.get(), 0);
        assert!(Chunks::new(1) < Chunks::new(2));
        assert_eq!(Resyncs::new(3).to_string(), "3");
        assert_eq!(
            Recoveries::new(u64::MAX) + Recoveries::new(1),
            Recoveries::new(u64::MAX)
        );
        assert_eq!(UndoSteps::new(2) + UndoSteps::new(1), UndoSteps::new(3));
        assert_eq!(Messages::new(2).to_string(), "2");
        assert_eq!(Messages::new(2) + Messages::new(1), Messages::new(3));
        assert_eq!(
            Messages::new(u64::MAX) + Messages::new(1),
            Messages::new(u64::MAX)
        );
        assert_eq!(
            UndoSteps::new(u64::MAX) + UndoSteps::new(1),
            UndoSteps::new(u64::MAX)
        );
    }

    #[test]
    fn zero_is_new_of_zero_and_gets_zero() {
        assert_eq!(Blocks::ZERO, Blocks::new(0));
        assert_eq!(Calls::ZERO, Calls::new(0));
        assert_eq!(Chunks::ZERO, Chunks::new(0));
        assert_eq!(Messages::ZERO, Messages::new(0));
        assert_eq!(Resyncs::ZERO, Resyncs::new(0));
        assert_eq!(UndoSteps::ZERO, UndoSteps::new(0));
        assert_eq!(crate::Samples::ZERO, crate::Samples::new(0));
        let zeros = [
            Blocks::ZERO.get(),
            Calls::ZERO.get(),
            Chunks::ZERO.get(),
            Resyncs::ZERO.get(),
            UndoSteps::ZERO.get(),
        ];
        assert_eq!(zeros, [0; 5]);
        assert_eq!(crate::Samples::ZERO.get(), 0);
    }

    #[test]
    fn add_saturates_rather_than_wrapping() {
        assert_eq!(Blocks::new(3) + Blocks::new(4), Blocks::new(7));
        assert_eq!(Calls::new(u64::MAX) + Calls::new(1), Calls::new(u64::MAX));
        let mut acc = Blocks::new(1);
        acc += Blocks::new(2);
        assert_eq!(acc, Blocks::new(3));
        acc += Blocks::new(u64::MAX);
        assert_eq!(acc, Blocks::new(u64::MAX));
    }

    #[test]
    fn a_sum_totals_and_saturates() {
        let none: [Calls; 0] = [];
        assert_eq!(none.into_iter().sum::<Calls>(), Calls::ZERO);
        assert_eq!(
            [1, 2, 3].map(Blocks::new).into_iter().sum::<Blocks>(),
            Blocks::new(6)
        );
        assert_eq!(
            [u64::MAX, 5].map(Blocks::new).into_iter().sum::<Blocks>(),
            Blocks::new(u64::MAX)
        );
    }

    #[test]
    fn saturating_sub_is_the_count_since_and_zero_past_a_reset() {
        assert_eq!(
            Chunks::new(10).saturating_sub(Chunks::new(4)),
            Chunks::new(6)
        );
        assert_eq!(Chunks::new(4).saturating_sub(Chunks::new(10)), Chunks::ZERO);
        assert_eq!(Chunks::new(7).saturating_sub(Chunks::ZERO), Chunks::new(7));
        assert_eq!(Calls::new(10).saturating_sub(Calls::new(4)), Calls::new(6));
        assert_eq!(Calls::new(4).saturating_sub(Calls::new(10)), Calls::ZERO);
        assert_eq!(Calls::new(7).saturating_sub(Calls::ZERO), Calls::new(7));
    }
}
