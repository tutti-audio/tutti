//! The helpers a design shares: the prewarped gain, the ramp fraction and the held drive.

use tutti_buffers::Float;
use tutti_units::{Db, Hz, Normalized, SampleRate, Samples, Seconds};

/// `k / n` of the way along a ramp of `n` steps, as data of the width `F`: how far a blend
/// of two designs has gone at step `k`.
#[inline]
pub(crate) fn along<F: Float>(k: u32, n: u32) -> F {
    F::from_unit(Normalized::progress(
        Samples::new(k as usize),
        Samples::new(n as usize),
    ))
}

/// The prewarped integrator gain `tan(pi fc / fs)` of a trapezoidal section at the corner
/// `fc` and the rate: where the section's frequency axis sits. It diverges at the Nyquist, so
/// a caller holds `fc` below it.
#[must_use]
pub(crate) fn prewarp(fc: Hz, rate: SampleRate) -> f64 {
    libm::tan(core::f64::consts::PI * fc.get() / rate.get())
}

/// `time` at `rate` as a count of frames, exactly and so possibly fractional; a negative or
/// non-finite time is none.
#[must_use]
pub(crate) fn exact_frames(time: Seconds, rate: SampleRate) -> f64 {
    let frames = time.get() * rate.get();
    if frames.is_finite() {
        frames.max(0.0)
    } else {
        0.0
    }
}

/// The frames under which a time is none: one that short has no frame to reach its end in, and a
/// slope over it would not be finite.
pub(crate) const NO_FRAME: f64 = 1e-12;

/// The value a live drive control reads as: `raw` as `new` takes it, else `min` below 0 dB,
/// `max` above it, and `default` for a NaN.
pub(crate) fn held_drive<T>(
    raw: Db,
    new: impl FnOnce(Db) -> Option<T>,
    min: T,
    max: T,
    default: T,
) -> T {
    new(raw).unwrap_or_else(|| {
        if raw.get().is_nan() {
            default
        } else if raw.get() < 0.0 {
            min
        } else {
            max
        }
    })
}
