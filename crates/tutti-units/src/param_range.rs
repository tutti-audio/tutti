//! [`ParamRange`], the range a modulated param is held to.

use crate::{ArcDegrees, Azimuth};

/// The range a modulated param is held to, in the param's own units: clamped
/// for a line, an arc of the circle for a circular param
/// ([`arc`](Self::arc)).
///
/// Bare `f64` bounds, the unit's own width, not a unit type: a param port is
/// erased over its unit (a cutoff is `Hz`, a threshold `Db`), as the
/// `ParamRamp` wire is. A bound is never NaN ([`new`](Self::new) refuses
/// one and the fields are private), so a clamp by it cannot panic or yield
/// NaN; an infinite bound is no clamp on that side. Crossed bounds are
/// ordered where they are applied, never a panic.
///
/// Sixteen bytes, so a port's live range is published whole and a reader sees
/// one publish's `min` and `max` together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamRange {
    min: f64,
    max: f64,
}

impl ParamRange {
    /// No clamp at all.
    pub const UNBOUNDED: Self = Self {
        min: f64::NEG_INFINITY,
        max: f64::INFINITY,
    };

    /// `min..=max`, or `None` when either bound is NaN. For a circular param
    /// ([`UnitParam::is_circular`](crate::UnitParam::is_circular)) the bounds
    /// read as an arc, `min` to `max` counter-clockwise, and `min` must not
    /// exceed `max` (a graph refuses a crossed range on a circular param);
    /// [`arc`](Self::arc) writes one by its centre.
    ///
    /// ```
    /// use tutti_units::ParamRange;
    ///
    /// assert_eq!(ParamRange::new(0.0, 1.0), Some(ParamRange::of(0.0, 1.0)));
    /// assert_eq!(ParamRange::new(f64::NAN, 1.0), None);
    /// assert!(ParamRange::new(f64::NEG_INFINITY, 1.0).is_some());
    /// ```
    #[must_use]
    pub const fn new(min: f64, max: f64) -> Option<Self> {
        if min.is_nan() || max.is_nan() {
            None
        } else {
            Some(Self { min, max })
        }
    }

    /// [`new`](Self::new) for bounds known not to be NaN, such as literals.
    ///
    /// # Panics
    ///
    /// If either bound is NaN (a compile error in a `const`).
    #[must_use]
    pub const fn of(min: f64, max: f64) -> Self {
        match Self::new(min, max) {
            Some(range) => range,
            None => panic!("a range bound is not NaN"),
        }
    }

    /// The lowest bound, never NaN.
    #[inline]
    #[must_use]
    pub const fn min(self) -> f64 {
        self.min
    }

    /// The highest bound, never NaN.
    #[inline]
    #[must_use]
    pub const fn max(self) -> f64 {
        self.max
    }

    /// The arc of the circle `half_span` either side of `centre`: the range
    /// of a circular param ([`UnitParam::is_circular`](crate::UnitParam::is_circular),
    /// `Azimuth`). It is the only way to write a bounded range of one:
    /// `of(170.0, -170.0)` would be ordered into `-170..170`, the opposite
    /// arc, and a graph refuses a crossed range on a circular param.
    ///
    /// `half_span` is taken as its magnitude. The stored bounds are
    /// `centre ∓ half_span`, not wrapped, so an arc across ±180° has
    /// `min <= max` like any range; a half-span of 180° or more is the whole
    /// circle.
    ///
    /// `None` when a bound would be NaN: a NaN centre or half-span, or an
    /// infinite centre with an infinite half-span.
    ///
    /// ```
    /// use tutti_units::{ArcDegrees, Azimuth, ParamRange};
    ///
    /// // 20 degrees either side of straight behind.
    /// let behind = ParamRange::arc(Azimuth::new(180.0), ArcDegrees::new(20.0)).unwrap();
    /// assert_eq!((behind.min(), behind.max()), (160.0, 200.0));
    /// assert_eq!(ParamRange::arc(Azimuth::new(f64::NAN), ArcDegrees::new(20.0)), None);
    /// ```
    #[must_use]
    pub fn arc(centre: Azimuth, half_span: ArcDegrees) -> Option<Self> {
        let half = half_span.get().abs();
        Self::new(centre.get() - half, centre.get() + half)
    }

    /// The bounds, ordered so `clamp` cannot panic.
    #[inline]
    #[must_use]
    pub fn ordered(self) -> (f64, f64) {
        (self.min.min(self.max), self.max.max(self.min))
    }
}

impl Default for ParamRange {
    fn default() -> Self {
        Self::UNBOUNDED
    }
}
