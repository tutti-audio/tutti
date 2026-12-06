//! [`Instant`]: a reading of the monotonic clock that exists on every target.

use std::ops::{Add, AddAssign, Sub, SubAssign};
use std::time::Duration;

#[cfg_attr(not(target_arch = "wasm32"), path = "instant/native.rs")]
#[cfg_attr(target_arch = "wasm32", path = "instant/wasm.rs")]
mod os;

/// A point on a monotonic clock, for measuring and ordering time.
///
/// [`now`](Self::now) reads the OS's monotonic clock on a native target and
/// `performance.now()` on the web, where std's `Instant::now` panics. It never
/// goes back, and its origin is not a date: only the difference between two
/// readings means anything. Time spans are `std::time::Duration`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(os::Inner);

impl Instant {
    /// The clock's reading now.
    #[must_use]
    pub fn now() -> Self {
        Self(os::Inner::now())
    }

    /// The time from `earlier` to `self`; zero when `earlier` is the later of the two.
    #[must_use]
    pub fn duration_since(&self, earlier: Self) -> Duration {
        self.0.duration_since(earlier.0)
    }

    /// The time from `earlier` to `self`, or `None` when `earlier` is the later of the two.
    #[must_use]
    pub fn checked_duration_since(&self, earlier: Self) -> Option<Duration> {
        self.0.checked_duration_since(earlier.0)
    }

    /// The time from `earlier` to `self`; zero when `earlier` is the later of the two.
    #[must_use]
    pub fn saturating_duration_since(&self, earlier: Self) -> Duration {
        self.0.saturating_duration_since(earlier.0)
    }

    /// The time from `self` to now.
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    /// `self` moved `duration` later, or `None` where the clock cannot represent it.
    #[must_use]
    pub fn checked_add(&self, duration: Duration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }

    /// `self` moved `duration` earlier, or `None` where the clock cannot represent it.
    #[must_use]
    pub fn checked_sub(&self, duration: Duration) -> Option<Self> {
        self.0.checked_sub(duration).map(Self)
    }
}

impl Add<Duration> for Instant {
    type Output = Self;

    /// Panics where the clock cannot represent the result; [`Instant::checked_add`] returns `None`.
    fn add(self, duration: Duration) -> Self {
        Self(self.0 + duration)
    }
}

impl Sub<Duration> for Instant {
    type Output = Self;

    /// Panics where the clock cannot represent the result; [`Instant::checked_sub`] returns `None`.
    fn sub(self, duration: Duration) -> Self {
        Self(self.0 - duration)
    }
}

impl Sub for Instant {
    type Output = Duration;

    /// [`Instant::duration_since`].
    fn sub(self, earlier: Self) -> Duration {
        self.duration_since(earlier)
    }
}

impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, duration: Duration) {
        *self = *self + duration;
    }
}

impl SubAssign<Duration> for Instant {
    fn sub_assign(&mut self, duration: Duration) {
        *self = *self - duration;
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use super::*;

    const STEP: Duration = Duration::from_millis(250);

    /// **Adding then subtracting a span returns the instant, and the difference
    /// of the two is the span.**
    #[test]
    fn a_span_added_is_the_difference_and_subtracting_it_undoes_it() {
        let a = Instant::now();
        let b = a + STEP;
        let span = b - a;
        let since = b.duration_since(a);
        let back = b - STEP;
        assert_eq!(span, STEP);
        assert_eq!(since, STEP);
        assert_eq!(back, a);
        assert_eq!(a.checked_add(STEP), Some(b));
        assert_eq!(b.checked_sub(STEP), Some(a));
    }

    /// **A later instant is not before an earlier one**: the saturating and
    /// checked differences say so, and the ordering follows the added span.
    #[test]
    fn an_earlier_instant_is_never_after_a_later_one() {
        let a = Instant::now();
        let b = a + STEP;
        assert_eq!(a.saturating_duration_since(b), Duration::ZERO);
        assert_eq!(a.checked_duration_since(b), None);
        assert_eq!(b.checked_duration_since(a), Some(STEP));
        assert_eq!(a.cmp(&b), Ordering::Less);
        assert_eq!(b.cmp(&a), Ordering::Greater);
        assert_ne!(a, b);
    }

    /// **The assigning operators agree with the binary ones.**
    #[test]
    fn assigning_operators_agree_with_the_binary_ones() {
        let a = Instant::now();
        let mut c = a;
        c += STEP;
        assert_eq!(c, a + STEP);
        c -= STEP;
        assert_eq!(c, a);
    }

    /// **A span past what the clock holds is refused by the checked forms**:
    /// `Duration::MAX` is past any clock's range, ahead or behind.
    #[test]
    fn a_span_past_the_clocks_range_is_refused() {
        let a = Instant::now();
        assert_eq!(a.checked_add(Duration::MAX), None);
        assert_eq!(a.checked_sub(Duration::MAX), None);
    }

    /// **Equal instants hash equal.**
    #[test]
    fn equal_instants_hash_equal() {
        use std::hash::{BuildHasher, RandomState};
        let state = RandomState::new();
        let a = Instant::now();
        let round_trip = (a + STEP) - STEP;
        assert_eq!(state.hash_one(a), state.hash_one(round_trip));
    }
}
