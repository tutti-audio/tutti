//! The panic guard a test builds a plugin-callback object with.

use tutti_rt::PanicTally;
use tutti_units::Calls;

/// A [`PanicTally`] counting into a tally of its own that nothing reads: for a
/// test that builds a callback object and does not look at its panics. A test
/// that pins one builds its own `tutti_rt::tally::<Calls>()` and reads it.
#[must_use]
pub fn panic_tally() -> PanicTally {
    PanicTally::new(tutti_rt::tally::<Calls>().writer())
}
