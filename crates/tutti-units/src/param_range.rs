//! [`ParamRange`], the range a modulated param is held to, and its two kinds:
//! a [`LineRange`] of a unit and the [`ArcRange`] of a circular param.

use crate::{ArcDegrees, Azimuth, Quantity};

/// The range a line param is held to: `lo..=hi` in the unit `U`, either end
/// possibly infinite.
///
/// Neither end is NaN and `lo <= hi` ([`new`](Self::new) refuses what is
/// not), so a clamp by it cannot panic or yield NaN, and an infinite end is no
/// clamp on that side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineRange<U> {
    lo: U,
    hi: U,
}

impl<U: Quantity> LineRange<U> {
    /// `lo..=hi`, or `None` when either end is NaN or `lo` exceeds `hi`.
    ///
    /// ```
    /// use tutti_units::{Hz, LineRange};
    ///
    /// assert!(LineRange::new(Hz::new(20.0), Hz::new(20_000.0)).is_some());
    /// assert!(LineRange::new(Hz::new(f64::NEG_INFINITY), Hz::new(1.0)).is_some());
    /// assert!(LineRange::new(Hz::new(f64::NAN), Hz::new(1.0)).is_none());
    /// assert!(LineRange::new(Hz::new(2.0), Hz::new(1.0)).is_none());
    /// ```
    #[must_use]
    pub fn new(lo: U, hi: U) -> Option<Self> {
        // `lo <= hi` is false when either end is NaN.
        (lo.value() <= hi.value()).then_some(Self { lo, hi })
    }

    /// The lowest value.
    #[inline]
    #[must_use]
    pub fn lo(self) -> U {
        self.lo
    }

    /// The highest value.
    #[inline]
    #[must_use]
    pub fn hi(self) -> U {
        self.hi
    }
}

/// The arc of the circle a circular param ([`Azimuth`]) is held to: within
/// `half` of `centre`, wrapping across ±180°. A half of 180° or more is the
/// whole circle.
///
/// ```
/// use tutti_units::{ArcDegrees, ArcRange, Azimuth};
///
/// // 20 degrees either side of straight behind.
/// let behind = ArcRange::new(Azimuth::new(180.0), ArcDegrees::new(20.0)).unwrap();
/// assert_eq!(behind.centre(), Azimuth::new(180.0));
/// assert_eq!(behind.half(), ArcDegrees::new(20.0));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArcRange {
    centre: Azimuth,
    half: ArcDegrees,
}

impl ArcRange {
    /// The arc `half` either side of `centre`; `half` is taken as its
    /// magnitude. `None` when the centre is not finite or the half is NaN.
    ///
    /// ```
    /// use tutti_units::{ArcDegrees, ArcRange, Azimuth};
    ///
    /// assert!(ArcRange::new(Azimuth::new(f64::NAN), ArcDegrees::new(20.0)).is_none());
    /// assert!(ArcRange::new(Azimuth::new(0.0), ArcDegrees::new(f64::NAN)).is_none());
    /// assert!(ArcRange::new(Azimuth::new(f64::INFINITY), ArcDegrees::new(20.0)).is_none());
    /// // An infinite half is the whole circle.
    /// assert!(ArcRange::new(Azimuth::new(0.0), ArcDegrees::new(f64::INFINITY)).is_some());
    /// ```
    #[must_use]
    pub fn new(centre: Azimuth, half: ArcDegrees) -> Option<Self> {
        let h = half.get();
        (centre.get().is_finite() && !h.is_nan()).then(|| Self {
            centre,
            half: ArcDegrees::new(if h < 0.0 { -h } else { h }),
        })
    }

    /// The arc's middle: finite, not wrapped.
    #[inline]
    #[must_use]
    pub fn centre(self) -> Azimuth {
        self.centre
    }

    /// The arc's half-span: never negative or NaN.
    #[inline]
    #[must_use]
    pub fn half(self) -> ArcDegrees {
        self.half
    }
}

/// A line range with its unit erased: bare `f64` ends, as a param port is
/// erased over its unit (a cutoff is `Hz`, a threshold `Db`) and as the
/// `ParamRamp` wire is. Only a [`LineRange`] makes one, so neither end is NaN
/// and `lo <= hi`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineBounds {
    lo: f64,
    hi: f64,
}

impl LineBounds {
    /// The lowest bound, never NaN.
    #[inline]
    #[must_use]
    pub const fn lo(self) -> f64 {
        self.lo
    }

    /// The highest bound, never NaN and at least [`lo`](Self::lo).
    #[inline]
    #[must_use]
    pub const fn hi(self) -> f64 {
        self.hi
    }
}

/// The range a param is held to, as the graph's unit-erased API takes it: a
/// line, clamped, or an arc of the circle for a circular param.
///
/// A typed range converts into it: a [`LineRange`] of any unit, or an
/// [`ArcRange`]. Whether a param takes an arc is its address's to say
/// ([`UnitParam::is_circular`](crate::UnitParam::is_circular)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParamRange {
    /// Values are clamped to the bounds.
    Line(LineBounds),
    /// Values are wrapped, then held to the arc.
    Circular(ArcRange),
}

impl ParamRange {
    /// No clamp at all.
    pub const UNBOUNDED: Self = Self::Line(LineBounds {
        lo: f64::NEG_INFINITY,
        hi: f64::INFINITY,
    });
}

impl Default for ParamRange {
    fn default() -> Self {
        Self::UNBOUNDED
    }
}

impl<U: Quantity> From<LineRange<U>> for ParamRange {
    fn from(range: LineRange<U>) -> Self {
        Self::Line(LineBounds {
            lo: range.lo.value(),
            hi: range.hi.value(),
        })
    }
}

impl From<ArcRange> for ParamRange {
    fn from(range: ArcRange) -> Self {
        Self::Circular(range)
    }
}
