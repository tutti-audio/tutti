//! The gain stage after the fold: each device output ramps to the gain its
//! cells say, over the declick length, never by a swap.
//!
//! The cells ([`StageCells`]) are the control side's: a strip's gain, mute and
//! solo and the dim's gain and switch, each written at the call. The callback
//! reads them once per block ([`StageCells::targets`], the one place the solo
//! rule lives) and the stage ramps each output to its target.

use tutti_buffers::{Float, MAX_CHANNELS};
use tutti_dsp::Ramp;
use tutti_graph_node::LiveWriter;
use tutti_units::Amplitude;

/// A gain cell of the output stage, written from the control side: it refuses a
/// gain that is NaN, infinite or negative, so the callback reads a gain it can
/// apply. A clone shares the cell.
#[derive(Clone, Debug)]
pub struct GainCell(LiveWriter<Amplitude>);

/// Why a [`GainCell`] refused a gain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum GainRefused {
    /// The gain is NaN or an infinity.
    #[error("the value is not a finite number")]
    NotFinite,
    /// The gain is negative.
    #[error("the value is outside the target's range")]
    OutOfRange,
}

impl GainCell {
    /// A cell at unity.
    fn new() -> Self {
        Self(LiveWriter::new(Amplitude::UNITY))
    }

    /// Whether [`set`](Self::set) takes `gain`.
    ///
    /// # Errors
    ///
    /// [`GainRefused::NotFinite`] for NaN and infinity,
    /// [`GainRefused::OutOfRange`] for a negative gain.
    pub fn check(gain: Amplitude) -> Result<(), GainRefused> {
        let gain = gain.get();
        if !gain.is_finite() {
            Err(GainRefused::NotFinite)
        } else if gain < 0.0 {
            Err(GainRefused::OutOfRange)
        } else {
            Ok(())
        }
    }

    /// Stores `gain`; the callback ramps to it over the declick length from
    /// its next block.
    ///
    /// # Errors
    ///
    /// As [`check`](Self::check); the cell keeps its value.
    pub fn set(&self, gain: Amplitude) -> Result<(), GainRefused> {
        Self::check(gain)?;
        self.0.set(gain);
        Ok(())
    }

    /// The gain the cell holds now.
    #[must_use]
    pub fn get(&self) -> Amplitude {
        self.0.get()
    }
}

/// The cells the output stage reads: one set per device output the engine can
/// render, and the dim over all of them. A cell past a narrower device keeps
/// its value and is not read.
#[derive(Debug)]
pub(crate) struct StageCells {
    pub(crate) gain: [GainCell; MAX_CHANNELS],
    pub(crate) mute: [LiveWriter<bool>; MAX_CHANNELS],
    pub(crate) solo: [LiveWriter<bool>; MAX_CHANNELS],
    pub(crate) dim_gain: GainCell,
    pub(crate) dim_engaged: LiveWriter<bool>,
}

impl StageCells {
    /// Every output at unity, none muted or soloed, the dim released (its gain at unity).
    pub(crate) fn new() -> Self {
        Self {
            gain: std::array::from_fn(|_| GainCell::new()),
            mute: std::array::from_fn(|_| LiveWriter::new(false)),
            solo: std::array::from_fn(|_| LiveWriter::new(false)),
            dim_gain: GainCell::new(),
            dim_engaged: LiveWriter::new(false),
        }
    }

    /// The gain each of the first `width` outputs is heard at, read from the
    /// cells once: its strip's gain, silent when muted or when another output
    /// of the device is soloed and it is not, times the dim while the dim is
    /// engaged. Outputs past `width` are unity and not applied.
    pub(crate) fn targets(&self, width: usize) -> [Amplitude; MAX_CHANNELS] {
        let width = width.min(MAX_CHANNELS);
        // Each cell is read once, so a write landing mid-call is heard whole
        // or not at all, and `any_solo` and every strip agree on one reading.
        let solo: [bool; MAX_CHANNELS] = std::array::from_fn(|c| c < width && self.solo[c].get());
        let any_solo = solo.contains(&true);
        let dim = if self.dim_engaged.get() {
            self.dim_gain.get()
        } else {
            Amplitude::UNITY
        };
        let mut targets = [Amplitude::UNITY; MAX_CHANNELS];
        let strips = self.gain.iter().zip(&self.mute).zip(solo);
        for (target, ((gain, mute), solo)) in targets.iter_mut().zip(strips).take(width) {
            *target = if mute.get() || (any_solo && !solo) {
                Amplitude::SILENT
            } else {
                // Two finite gains, so the product is finite unless it
                // overflows: kept at the largest finite gain.
                (gain.get() * dim.get()).min(Amplitude::new(f64::MAX))
            };
        }
        targets
    }
}

/// The audio thread's side of the output gains: where each output's gain
/// stands. Fixed size, so applying it never allocates.
pub(crate) struct OutputStage {
    ramps: [Ramp<f64>; MAX_CHANNELS],
    /// How many outputs a block has been applied to: an output seen for the
    /// first time lands on its target whole, as a graph's param does.
    seen: usize,
}

impl OutputStage {
    pub(crate) fn new() -> Self {
        Self {
            ramps: [Ramp::new(1.0); MAX_CHANNELS],
            seen: 0,
        }
    }

    /// Applies the gains to `block`, interleaved `out_ch` wide. An output whose
    /// target changed starts a ramp of `declick` frames from where it stands, so
    /// a change in mid-ramp turns smoothly; a ramp keeps the length it began
    /// with. An output at unity and steady is not touched.
    pub(crate) fn apply<F: Float>(
        &mut self,
        block: &mut [F],
        out_ch: usize,
        targets: &[Amplitude; MAX_CHANNELS],
        declick: u32,
    ) {
        let frames =
            u32::try_from(block.len().checked_div(out_ch).unwrap_or(0)).unwrap_or(u32::MAX);
        let seen = self.seen;
        self.seen = seen.max(out_ch.min(MAX_CHANNELS));
        for (c, (ramp, target)) in self.ramps.iter_mut().zip(targets).enumerate().take(out_ch) {
            let to = target.get();
            if c >= seen {
                *ramp = Ramp::new(to);
            } else if to.to_bits() != ramp.target().to_bits() {
                // Bit equality: a NaN target equals itself here, so it does not
                // restart the ramp every block, and `-0.0` stays apart from `0.0`.
                ramp.retarget_in(to, declick);
            }
            let samples = block.iter_mut().skip(c).step_by(out_ch);
            if ramp.moving() {
                let taken = ramp.steps_taken();
                for (k, s) in (taken..).zip(samples) {
                    *s *= F::from_unit(Amplitude::new(ramp.at(k.saturating_add(1))));
                }
                ramp.advance(frames);
            } else if ramp.target().to_bits() != 1.0f64.to_bits() {
                let gain = F::from_unit(Amplitude::new(ramp.target()));
                samples.for_each(|s| *s *= gain);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets_of(cells: &StageCells, width: usize) -> Vec<f64> {
        cells
            .targets(width)
            .iter()
            .take(4)
            .map(|a| a.get())
            .collect()
    }

    /// Mute wins over solo; solo silences every output of the device that is not
    /// soloed; the dim scales what is heard; a product past the largest finite
    /// gain is held there.
    #[test]
    fn the_solo_rule_makes_the_targets() {
        let cells = StageCells::new();
        assert_eq!(targets_of(&cells, 4), [1.0, 1.0, 1.0, 1.0]);
        cells.gain[1].set(Amplitude::new(0.25)).unwrap();
        assert_eq!(targets_of(&cells, 4), [1.0, 0.25, 1.0, 1.0]);
        cells.solo[2].set(true);
        assert_eq!(targets_of(&cells, 4), [0.0, 0.0, 1.0, 0.0]);
        cells.mute[2].set(true);
        assert_eq!(targets_of(&cells, 4), [0.0; 4], "mute wins over solo");
        cells.mute[2].set(false);
        cells.solo[2].set(false);
        cells.dim_gain.set(Amplitude::new(0.1)).unwrap();
        assert_eq!(targets_of(&cells, 4), [1.0, 0.25, 1.0, 1.0], "released");
        cells.dim_engaged.set(true);
        assert_eq!(targets_of(&cells, 4), [0.1, 0.025, 0.1, 0.1]);
        cells.gain[0].set(Amplitude::new(f64::MAX)).unwrap();
        cells.dim_gain.set(Amplitude::new(4.0)).unwrap();
        assert_eq!(cells.targets(1)[0].get(), f64::MAX, "overflow is capped");
    }

    /// A gain that is NaN, infinite or negative is refused with its reason and
    /// the cell keeps its value; unity and zero are taken.
    #[test]
    fn a_gain_cell_refuses_what_the_callback_cannot_apply() {
        let cell = GainCell::new();
        cell.set(Amplitude::new(0.5)).unwrap();
        for (bad, why) in [
            (f64::NAN, GainRefused::NotFinite),
            (f64::INFINITY, GainRefused::NotFinite),
            (f64::NEG_INFINITY, GainRefused::NotFinite),
            (-0.5, GainRefused::OutOfRange),
        ] {
            assert_eq!(cell.set(Amplitude::new(bad)), Err(why), "{bad}");
            assert_eq!(cell.get(), Amplitude::new(0.5), "{bad} left the cell");
        }
        cell.set(Amplitude::SILENT).unwrap();
        assert_eq!(cell.get(), Amplitude::SILENT);
    }

    /// A solo past the device's width is not read: it silences no output of
    /// the device.
    #[test]
    fn a_solo_past_the_device_width_silences_no_output() {
        let cells = StageCells::new();
        cells.solo[3].set(true);
        assert_eq!(targets_of(&cells, 2)[..2], [1.0, 1.0]);
        assert_eq!(targets_of(&cells, 4), [0.0, 0.0, 0.0, 1.0]);
    }

    /// The shared ramp the stage must read: unity to one half in `n` steps.
    fn ramp_to_half(n: u32) -> Ramp<f64> {
        let mut ramp = Ramp::new(1.0);
        ramp.retarget_in(0.5, n);
        ramp
    }

    fn at_half() -> [Amplitude; MAX_CHANNELS] {
        let mut t = [Amplitude::UNITY; MAX_CHANNELS];
        t[0] = Amplitude::new(0.5);
        t
    }

    /// A target set before the first block lands whole: a mute is silent from
    /// frame 0 and no ramp runs.
    #[test]
    fn the_first_target_lands_whole() {
        let mut stage = OutputStage::new();
        let mut t = [Amplitude::UNITY; MAX_CHANNELS];
        t[0] = Amplitude::SILENT;
        let mut block = [1.0f32; 8];
        stage.apply(&mut block, 2, &t, 100);
        assert_eq!([block[0], block[2], block[6]], [0.0; 3]);
        assert_eq!([block[1], block[3], block[7]], [1.0; 3]);
        assert!(!stage.ramps[0].moving());
    }

    /// An output's ramp is the shared `Ramp`'s closed form, frame `k` reading
    /// step `k + 1`, narrowed once to the render's float, and ends exactly on the
    /// target: checked in `f32` and in `f64`.
    #[test]
    fn a_ramp_is_the_shared_ramps_closed_form() {
        let n = 10;
        let oracle = |k: u32| ramp_to_half(n).at(k + 1);
        let mut stage = OutputStage::new();
        let mut warm = [1.0f32; 2];
        stage.apply(&mut warm, 1, &[Amplitude::UNITY; MAX_CHANNELS], n);
        let mut a = [1.0f32; 14];
        stage.apply(&mut a, 1, &at_half(), n);
        for (k, s) in a.iter().enumerate() {
            let want = oracle(u32::try_from(k).unwrap());
            assert_eq!(*s, want as f32, "f32 frame {k}");
        }
        assert_eq!(a[9], 0.5);

        let mut stage = OutputStage::new();
        let mut warm = [1.0f64; 2];
        stage.apply(&mut warm, 1, &[Amplitude::UNITY; MAX_CHANNELS], n);
        let mut b = [1.0f64; 14];
        stage.apply(&mut b, 1, &at_half(), n);
        for (k, s) in b.iter().enumerate() {
            assert_eq!(*s, oracle(u32::try_from(k).unwrap()), "f64 frame {k}");
        }
    }

    /// A finished ramp is steady at its target whatever length the next call
    /// carries: a declick length that grew (a re-prepare at a higher rate)
    /// does not restart it, and one in flight keeps the length it began with.
    #[test]
    fn a_ramp_keeps_its_own_length_across_a_rate_change() {
        let mut stage = OutputStage::new();
        let mut warm = [1.0f32; 2];
        stage.apply(&mut warm, 1, &[Amplitude::UNITY; MAX_CHANNELS], 100);
        let to_half = at_half();
        // A 100-frame ramp, run to its end across two calls.
        let mut a = [1.0f32; 60];
        stage.apply(&mut a, 1, &to_half, 100);
        let mut b = [1.0f32; 60];
        stage.apply(&mut b, 1, &to_half, 100);
        assert_eq!(b[39], 0.5, "the ramp ended at frame 100");
        // The next block comes at a rate whose declick is ten times longer: the
        // finished ramp stays at its target, exactly.
        let mut after = [1.0f32; 32];
        stage.apply(&mut after, 1, &to_half, 1_000);
        assert!(after.iter().all(|&s| s == 0.5), "{after:?}");

        // A ramp in flight keeps the length it began with.
        let mut stage = OutputStage::new();
        stage.apply(&mut warm, 1, &[Amplitude::UNITY; MAX_CHANNELS], 20);
        let mut first = [1.0f32; 10];
        stage.apply(&mut first, 1, &to_half, 20);
        let mut rest = [1.0f32; 10];
        stage.apply(&mut rest, 1, &to_half, 2_000);
        assert_eq!(
            rest[9], 0.5,
            "ended at its own 20th frame, not the new 2000"
        );
        let line = |k: u32| ramp_to_half(20).at(k + 1) as f32;
        assert_eq!(first[0], line(0));
        assert_eq!(rest[0], line(10));
    }

    /// A NaN target is the same target on the next block: the ramp to it runs
    /// its length once and is not restarted every block.
    #[test]
    fn a_nan_target_does_not_restart_its_ramp_every_block() {
        let mut stage = OutputStage::new();
        let mut warm = [1.0f32; 2];
        stage.apply(&mut warm, 1, &[Amplitude::UNITY; MAX_CHANNELS], 8);
        let mut to_nan = [Amplitude::UNITY; MAX_CHANNELS];
        to_nan[0] = Amplitude::new(f64::NAN);
        let mut a = [1.0f32; 4];
        stage.apply(&mut a, 1, &to_nan, 8);
        assert_eq!(stage.ramps[0].steps_taken(), 4);
        let mut b = [1.0f32; 4];
        stage.apply(&mut b, 1, &to_nan, 8);
        assert_eq!(
            stage.ramps[0].steps_taken(),
            8,
            "the second block continued the ramp"
        );
        assert!(!stage.ramps[0].moving());
    }
}
