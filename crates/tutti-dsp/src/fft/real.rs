//! A real-input FFT whose arithmetic does not depend on the CPU.
//!
//! A real frame of `size` samples has `size / 2 + 1` bins (`DC..=Nyquist` for
//! an even size; an odd size has no Nyquist bin). An even size is one complex
//! FFT of `size / 2` points plus an `O(size)` pre- or post-pass, half the work
//! of a complex transform over the same signal. An odd size runs a complex FFT
//! of `size` points over the real signal.
//!
//! **The inner FFT is rustfft's scalar one, on purpose.** rustfft's auto
//! planner (what `realfft` always uses) picks AVX, SSE or NEON at run time, and
//! those round differently from scalar in most bins. `realfft` cannot be given
//! a planner, so the real-FFT passes are written out here over
//! [`FftPlannerScalar`]. Everything else is plain Rust over the float `F`, which the compiler
//! does not contract into FMAs. The transform's arithmetic is therefore
//! CPU-independent by construction. Its twiddles come from the C library's `sin`
//! and `cos`, so the output is the same bits across CPUs on the same OS, libm
//! and rustfft version, not across libms. The tests hold the transform to the
//! DFT's closed forms, not to those bits.
//!
//! **Licence.** The `RealToComplexEven` and `ComplexToRealEven` passes and the
//! twiddle construction are adapted from realfft 3.5.0 by Henrik Enquist (MIT);
//! the full notice and permission text is in `LICENSE-realfft`, beside this
//! file.
//!
//! Plans and scratch are built on the control thread. A [`RealFft`] is
//! immutable and cheap to clone (the plans are shared); the scratch is the
//! caller's, one per thread that transforms. A transform allocates nothing.

use rustfft::{Fft as InnerFft, FftDirection, FftNum, FftPlannerScalar};
use std::f64::consts::PI;
use std::sync::Arc;
use tutti_buffers::{Float, Mono, MonoMut};

/// num-complex 0.4's complex number, re-exported from rustfft beside
/// [`Complex32`]: a spectrum bin over the float the transform runs in.
/// [`Complex`] and [`Complex32`] follow rustfft's semver: a rustfft bump that
/// changes num-complex changes both.
pub use rustfft::num_complex::Complex;

/// num-complex 0.4's `Complex<f32>`, re-exported from rustfft beside [`Complex`].
pub use rustfft::num_complex::Complex32;

/// num-complex 0.4's complex number over `f64`, re-exported from rustfft beside
/// [`Complex32`]: the type the control-side frequency responses are computed in.
pub use rustfft::num_complex::Complex64;

/// The float formats tutti-dsp's FFT code runs in: the [`Float`] formats rustfft
/// transforms, which are exactly `f32` and `f64`.
pub trait FftFloat: Float + FftNum {}

impl<F: Float + FftNum> FftFloat for F {}

/// The pass twiddles of an even `size`: `size / 4` rounded up, minus the DC
/// term. Forward carries `w^k / 2`, inverse the conjugate of `w^k`, with
/// `w = exp(-2 pi i / size)`.
pub(crate) fn pass_twiddles<F: FftFloat>(size: usize, direction: FftDirection) -> Vec<Complex<F>> {
    (1..size.div_ceil(4))
        .map(|k| {
            // The angle in f64, narrowed once, as `realfft` does.
            let angle = -2.0 * PI / size as f64 * k as f64;
            let w = twiddle(angle);
            match direction {
                FftDirection::Forward => w * F::lit(0.5),
                FftDirection::Inverse => w.conj(),
            }
        })
        .collect()
}

/// `exp(i * angle)`, computed in f64 and narrowed once.
pub(crate) fn twiddle<F: FftFloat>(angle: f64) -> Complex<F> {
    Complex::new(
        F::from_design(libm::cos(angle)),
        F::from_design(libm::sin(angle)),
    )
}

/// One direction of the even-size transform: the inner FFT (`size / 2` points)
/// and the pass twiddles.
struct EvenPass<F: FftFloat> {
    inner: Arc<dyn InnerFft<F>>,
    /// [`pass_twiddles`].
    twiddles: Vec<Complex<F>>,
}

impl<F: FftFloat> EvenPass<F> {
    fn new(size: usize, direction: FftDirection, planner: &mut FftPlannerScalar<F>) -> Self {
        Self {
            inner: planner.plan_fft(size / 2, direction),
            twiddles: pass_twiddles(size, direction),
        }
    }

    fn scratch_len(&self) -> usize {
        self.inner.get_outofplace_scratch_len()
    }
}

enum Plans<F: FftFloat> {
    Even {
        forward: EvenPass<F>,
        inverse: EvenPass<F>,
    },
    Odd {
        forward: Arc<dyn InnerFft<F>>,
        inverse: Arc<dyn InnerFft<F>>,
    },
}

/// Forward and inverse plans for one real frame length.
///
/// Generic over the float `F` it runs in, `f32` by default: `F` is `f32` or
/// `f64`, the implementors of [`FftFloat`]. The module docs (above) state the
/// determinism guarantee.
pub struct RealFft<F: FftFloat = f32> {
    size: usize,
    plans: Arc<Plans<F>>,
}

impl<F: FftFloat> Clone for RealFft<F> {
    fn clone(&self) -> Self {
        Self {
            size: self.size,
            plans: Arc::clone(&self.plans),
        }
    }
}

impl<F: FftFloat> RealFft<F> {
    /// Plans for a frame of `size` samples (`size >= 1`). Allocates.
    ///
    /// # Panics
    /// If `size` is zero.
    #[must_use]
    pub fn new(size: usize) -> Self {
        assert!(size >= 1, "BUG: an FFT frame has at least one sample");
        let mut planner = FftPlannerScalar::<F>::new();
        let plans = if size.is_multiple_of(2) {
            Plans::Even {
                forward: EvenPass::new(size, FftDirection::Forward, &mut planner),
                inverse: EvenPass::new(size, FftDirection::Inverse, &mut planner),
            }
        } else {
            Plans::Odd {
                forward: planner.plan_fft(size, FftDirection::Forward),
                inverse: planner.plan_fft(size, FftDirection::Inverse),
            }
        };
        Self {
            size,
            plans: Arc::new(plans),
        }
    }

    /// The frame length in samples.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The spectrum length, `size / 2 + 1`: `DC..=Nyquist` for an even size,
    /// `DC` and the positive bins for an odd one.
    pub fn bins(&self) -> usize {
        self.size / 2 + 1
    }

    /// Complex elements of scratch either direction needs. Hand
    /// [`forward`](Self::forward) and [`inverse`](Self::inverse) a slice at
    /// least this long.
    pub fn scratch_len(&self) -> usize {
        self.forward_scratch_len().max(self.inverse_scratch_len())
    }

    /// A zeroed scratch of [`scratch_len`](Self::scratch_len) elements.
    pub fn new_scratch(&self) -> Vec<Complex<F>> {
        vec![Complex::new(F::ZERO, F::ZERO); self.scratch_len()]
    }

    fn forward_scratch_len(&self) -> usize {
        match &*self.plans {
            Plans::Even { forward, .. } => self.size / 2 + forward.scratch_len(),
            Plans::Odd { forward, .. } => self.size + forward.get_inplace_scratch_len(),
        }
    }

    fn inverse_scratch_len(&self) -> usize {
        match &*self.plans {
            Plans::Even { inverse, .. } => self.size / 2 + inverse.scratch_len(),
            Plans::Odd { inverse, .. } => self.size + inverse.get_inplace_scratch_len(),
        }
    }

    /// `real` (`size` samples) to `bins` ([`bins`](Self::bins)). The imaginary
    /// parts of DC (and of Nyquist, for an even size) are exactly zero.
    ///
    /// # Panics
    /// If a slice length is wrong or `scratch` is shorter than
    /// [`scratch_len`](Self::scratch_len).
    pub fn forward(&self, real: Mono<'_, F>, bins: &mut [Complex<F>], scratch: &mut [Complex<F>]) {
        let real = real.samples();
        assert_eq!(real.len(), self.size, "BUG: frame is one window");
        assert_eq!(
            bins.len(),
            self.bins(),
            "BUG: spectrum is size / 2 + 1 bins"
        );
        assert!(scratch.len() >= self.forward_scratch_len(), "BUG: scratch");
        match &*self.plans {
            Plans::Even { forward, .. } => self.forward_even(forward, real, bins, scratch),
            Plans::Odd { forward, .. } => {
                let (work, inner) = scratch.split_at_mut(self.size);
                for (point, &x) in work.iter_mut().zip(real) {
                    *point = Complex::new(x, F::ZERO);
                }
                forward.process_with_scratch(work, &mut inner[..forward.get_inplace_scratch_len()]);
                bins.copy_from_slice(&work[..bins.len()]);
                bins[0].im = F::ZERO;
            }
        }
    }

    /// `bins` ([`bins`](Self::bins)) to `real` (`size` samples),
    /// **unnormalized**: the output is `size` times the signal, so the caller
    /// scales by `1 / size`. An even size uses `bins` as scratch, so its
    /// contents are unspecified after.
    ///
    /// The imaginary parts of DC (and of Nyquist, for an even size) do not
    /// belong to a real signal and are ignored: zeroed first, so a NaN there
    /// cannot reach the output.
    ///
    /// # Panics
    /// If a slice length is wrong or `scratch` is shorter than
    /// [`scratch_len`](Self::scratch_len).
    pub fn inverse(
        &self,
        bins: &mut [Complex<F>],
        mut real: MonoMut<'_, F>,
        scratch: &mut [Complex<F>],
    ) {
        let real = real.samples_mut();
        assert_eq!(
            bins.len(),
            self.bins(),
            "BUG: spectrum is size / 2 + 1 bins"
        );
        assert_eq!(real.len(), self.size, "BUG: frame is one window");
        assert!(scratch.len() >= self.inverse_scratch_len(), "BUG: scratch");
        match &*self.plans {
            Plans::Even { inverse, .. } => self.inverse_even(inverse, bins, real, scratch),
            Plans::Odd { inverse, .. } => {
                let (work, inner) = scratch.split_at_mut(self.size);
                // The conjugate-symmetric spectrum, rebuilt from the half,
                // with DC's imaginary part dropped.
                work[0] = Complex::new(bins[0].re, F::ZERO);
                for (k, &bin) in bins.iter().enumerate().skip(1) {
                    work[k] = bin;
                    work[self.size - k] = bin.conj();
                }
                inverse.process_with_scratch(work, &mut inner[..inverse.get_inplace_scratch_len()]);
                for (x, point) in real.iter_mut().zip(work.iter()) {
                    *x = point.re;
                }
            }
        }
    }

    fn forward_even(
        &self,
        pass: &EvenPass<F>,
        real: &[F],
        bins: &mut [Complex<F>],
        scratch: &mut [Complex<F>],
    ) {
        let half = self.size / 2;
        let (work, inner) = scratch.split_at_mut(half);
        // Packs the even and odd samples into one complex value each for the
        // half-size FFT; not a channel interleave.
        for (point, pair) in work.iter_mut().zip(real.as_chunks::<2>().0) {
            *point = Complex::new(pair[0], pair[1]);
        }
        pass.inner.process_outofplace_with_scratch(
            work,
            &mut bins[..half],
            &mut inner[..pass.scratch_len()],
        );

        forward_post_pass(&pass.twiddles, bins);
    }

    fn inverse_even(
        &self,
        pass: &EvenPass<F>,
        bins: &mut [Complex<F>],
        real: &mut [F],
        scratch: &mut [Complex<F>],
    ) {
        let half = self.size / 2;
        inverse_pre_pass(&pass.twiddles, bins);

        let (work, inner) = scratch.split_at_mut(half);
        pass.inner.process_outofplace_with_scratch(
            &mut bins[..half],
            work,
            &mut inner[..pass.scratch_len()],
        );
        // Unpacks each complex value into its even and odd samples; not a
        // channel interleave.
        for (pair, point) in real.as_chunks_mut::<2>().0.iter_mut().zip(work.iter()) {
            pair[0] = point.re;
            pair[1] = point.im;
        }
    }
}

/// Each mirrored pair of bins `(low, high)` of the even-size transform, replaced by
/// `combine(sum, diff, twiddled_real, twiddled_im)` with `sum = low + high`, `diff = low -
/// high` and the twiddled parts `(sum * w.re).im + (diff * w.im).re` and `(sum * w.im).im -
/// (diff * w.re).re` for the pair's twiddle `w`. The mirror bin's twiddle is `w` with the real
/// part negated, which halves the multiplies. The first bin and an odd count's centre bin are
/// not paired.
fn mirrored_pairs<F: FftFloat>(
    twiddles: &[Complex<F>],
    bins: &mut [Complex<F>],
    mut combine: impl FnMut(Complex<F>, Complex<F>, F, F) -> (Complex<F>, Complex<F>),
) {
    let bins_len = bins.len();
    let (left, right) = bins.split_at_mut(bins_len / 2);
    let right_len = right.len();
    let pairs = twiddles
        .iter()
        .zip(left[1..].iter_mut())
        .zip(right[..right_len - 1].iter_mut().rev());
    for ((twiddle, low), high) in pairs {
        let sum = *low + *high;
        let diff = *low - *high;
        let twiddled_re_sum = sum * twiddle.re;
        let twiddled_im_sum = sum * twiddle.im;
        let twiddled_re_diff = diff * twiddle.re;
        let twiddled_im_diff = diff * twiddle.im;

        let twiddled_real = twiddled_re_sum.im + twiddled_im_diff.re;
        let twiddled_im = twiddled_im_sum.im - twiddled_re_diff.re;

        (*low, *high) = combine(sum, diff, twiddled_real, twiddled_im);
    }
}

/// The even-size forward transform after its inner FFT: `bins[..size / 2]`
/// holds that FFT's output, and becomes the `size / 2 + 1` bins.
pub(crate) fn forward_post_pass<F: FftFloat>(twiddles: &[Complex<F>], bins: &mut [Complex<F>]) {
    let half = bins.len() - 1;
    // DC and Nyquist are the sum and difference of the first point's parts.
    let first = bins[0];
    bins[0] = Complex::new(first.re + first.im, F::ZERO);
    bins[half] = Complex::new(first.re - first.im, F::ZERO);

    // The rest, two mirrored bins at a time. The mirror bin's twiddle is
    // this one's with the real part negated, which halves the multiplies.
    let one_half = F::lit(0.5);
    let bins_len = bins.len();
    mirrored_pairs(twiddles, bins, |sum, diff, twiddled_real, twiddled_im| {
        let half_sum_re = one_half * sum.re;
        let half_diff_im = one_half * diff.im;
        (
            Complex::new(half_sum_re + twiddled_real, half_diff_im + twiddled_im),
            Complex::new(half_sum_re - twiddled_real, twiddled_im - half_diff_im),
        )
    });

    // An odd bin count leaves the centre bin unpaired.
    if bins_len % 2 == 1 {
        bins[bins_len / 2].im = -bins[bins_len / 2].im;
    }
}

/// The even-size inverse transform before its inner FFT: `bins` become the
/// `size / 2` points that FFT takes, in `bins[..size / 2]`.
pub(crate) fn inverse_pre_pass<F: FftFloat>(twiddles: &[Complex<F>], bins: &mut [Complex<F>]) {
    let half = bins.len() - 1;
    bins[0].im = F::ZERO;
    bins[half].im = F::ZERO;

    // Fold DC and Nyquist into the first inner point.
    let first = bins[0];
    let last = bins[half];
    let sum = first + last;
    let diff = first - last;
    bins[0] = Complex::new(sum.re - sum.im, diff.re - diff.im);

    let bins_len = bins.len();
    mirrored_pairs(twiddles, bins, |sum, diff, twiddled_real, twiddled_im| {
        (
            Complex::new(sum.re - twiddled_real, diff.im - twiddled_im),
            Complex::new(sum.re + twiddled_real, -twiddled_im - diff.im),
        )
    });

    // An odd bin count leaves the centre bin unpaired.
    if bins_len % 2 == 1 {
        let centre = bins[bins_len / 2];
        bins[bins_len / 2] = (centre + centre).conj();
    }
}

impl<F: FftFloat> std::fmt::Debug for RealFft<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealFft").field("size", &self.size).finish()
    }
}

#[cfg(test)]
mod tests;
