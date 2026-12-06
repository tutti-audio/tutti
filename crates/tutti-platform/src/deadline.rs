//! [`Deadline`]: when a wait's time is up, a rule over clock readings.

use std::time::Duration;

use crate::Instant;

/// When a wait's time is up: a rule over clock readings, which its caller takes.
/// It reads no clock, so a test passes constructed instants.
///
/// A deadline has no order: the one that never passes is the latest, which a derived
/// order would make the earliest. [`sooner`](Self::sooner) is the earlier of two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadline(Option<Instant>);

impl Deadline {
    /// The deadline `timeout` after `now`; one the clock cannot represent never
    /// passes.
    #[must_use]
    pub fn after(now: Instant, timeout: Duration) -> Self {
        Self(now.checked_add(timeout))
    }

    /// A deadline that never passes.
    #[must_use]
    pub const fn never() -> Self {
        Self(None)
    }

    /// Whether the time is up at `now`: at the deadline itself, and after.
    #[must_use]
    pub fn passed(self, now: Instant) -> bool {
        self.0.is_some_and(|at| now >= at)
    }

    /// The time left at `now`: zero once the deadline has passed, `None` for one
    /// that never does.
    #[must_use]
    pub fn left(self, now: Instant) -> Option<Duration> {
        self.0.map(|at| at.saturating_duration_since(now))
    }

    /// The earlier of this deadline and `other`: a wait bounded by both.
    #[must_use]
    pub fn sooner(self, other: Self) -> Self {
        match (self.0, other.0) {
            (Some(a), Some(b)) => Self(Some(a.min(b))),
            (a, b) => Self(a.or(b)),
        }
    }

    /// The deadline runs `timeout` from `now` again.
    pub fn restart(&mut self, now: Instant, timeout: Duration) {
        *self = Self::after(now, timeout);
    }

    /// The deadline ends `by` later than it did; one that never passes stays so,
    /// and so does one pushed past what the clock represents.
    pub fn extend(&mut self, by: Duration) {
        self.0 = self.0.and_then(|at| at.checked_add(by));
    }

    /// The instant the deadline ends, or `None` for one that never passes.
    #[must_use]
    pub fn instant(self) -> Option<Instant> {
        self.0
    }
}

#[cfg(test)]
mod tests;
