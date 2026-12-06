//! [`HysteresisNode`]: Jiles-Atherton magnetic hysteresis, oversampled.

use tutti_buffers::Float;
use tutti_buffers::{ChannelLayout, ChannelTopology, InputOutput, MaxBlock};
use tutti_dsp::{
    BlockMismatch, COEFF_INTERVAL, Hysteresis, HysteresisControls, HysteresisDrive, Lerp,
    OversamplingFactor,
};
use tutti_graph_node::{Cost, Shape};
use tutti_units::{Db, Normalized, SampleRate, Samples, Tail};

use crate::kernel::{ControlSignals, Kernel, KernelNode, unassigned_bus};
use crate::oversampled::Oversampled;

/// What a [`HysteresisNode`] is made from: its width, its material and drive, and its
/// oversampling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HysteresisConfig {
    width: ChannelLayout,
    controls: HysteresisControls,
    saturation: Normalized,
    coercivity: Normalized,
    factor: OversamplingFactor,
}

impl HysteresisConfig {
    /// A stage of `width` channels at [`HysteresisControls::DEFAULT`] (+12 dB), of the
    /// material `Hysteresis` documents (saturation 0.2, coercivity position 0.5), oversampled
    /// 4 times.
    #[must_use]
    pub fn new(width: impl Into<ChannelLayout>) -> Self {
        Self {
            width: width.into(),
            controls: HysteresisControls::DEFAULT,
            saturation: Normalized::of(0.2),
            coercivity: Normalized::of(0.5),
            factor: OversamplingFactor::X4,
        }
    }

    /// The drive it starts at.
    #[must_use]
    pub fn drive(mut self, drive: HysteresisDrive) -> Self {
        self.controls.drive = drive;
        self
    }

    /// The share of the magnetization that is reversible, `0..=1`: 0 is the widest loop the
    /// coercivity allows and 1 a memoryless saturating curve.
    #[must_use]
    pub fn saturation(mut self, saturation: Normalized) -> Self {
        self.saturation = saturation;
        self
    }

    /// The loop's width, `0..=1`: the pinning of the material, on a scale from a sixteenth of
    /// the set's at 0 through the set's at 0.5 to sixteen times it at 1.
    #[must_use]
    pub fn coercivity(mut self, coercivity: Normalized) -> Self {
        self.coercivity = coercivity;
        self
    }

    /// The oversampling the material runs at; the default is 4 times.
    #[must_use]
    pub fn oversampling(mut self, factor: OversamplingFactor) -> Self {
        self.factor = factor;
        self
    }
}

/// A hysteresis stage of any width: every channel a piece of magnetic material whose
/// magnetization follows the signal as its field ([`Hysteresis`]), run at
/// [`OversamplingFactor`] times the rate. The output is the magnetization in units of the
/// saturation.
///
/// # Controls
///
/// The drive is a live [`Db`] cell (`UnitParam::GainDb`), sampled at the stream grid (16
/// frames) and ramping over [`GAIN_RAMP`](tutti_dsp::GAIN_RAMP). A control signal has no caller
/// to refuse a value to: a drive out of [`HysteresisDrive`]'s range reads as its nearest end
/// ([`HysteresisDrive::held`]).
///
/// # Latency and tail
///
/// It delays the audio by the oversampler's cascade, which it declares. The tail is unbounded:
/// the material keeps its remanence when the signal stops, a constant that never decays, which
/// a DC blocker after the node removes.
///
/// Heavy: up to four Newton steps per substep and up to 128 substeps per sample at the
/// oversampled rate (one for a field that moves under 0.25 `a` a sample). A [`KernelNode`], so
/// a non-finite sample is heard in at most one block. Made from a [`HysteresisConfig`]
/// (`HysteresisNode::from`).
///
/// # Panics
///
/// `HysteresisNode::from` panics past 16 channels: a stage is one bus.
///
/// `F` is the float of the graph it runs in, and of the solve.
pub type HysteresisNode<F> = KernelNode<HysteresisKernel<F>>;

kernel_config!(HysteresisConfig => HysteresisNode<F> where [F: Float + Lerp],
    set(_): HysteresisSet = HysteresisSet);

impl<F: Float + Lerp> From<HysteresisConfig> for HysteresisNode<F> {
    fn from(config: HysteresisConfig) -> Self {
        let input = unassigned_bus(config.width, "a hysteresis stage");
        Self::with_kernel(
            HysteresisKernel::<F>::new(&config, input),
            config.kernel_set(),
            config.controls,
        )
    }
}

/// The cell of a [`HysteresisNode`]: the drive.
#[derive(Clone, Copy, Debug)]
pub struct HysteresisSet;

control_set! {
    HysteresisSet(_s): HysteresisControls = HysteresisControls::DEFAULT;
    live: (all);
    GainDb => Db = drive via HysteresisDrive;

    fn defaults(&self) -> HysteresisControls {
        HysteresisControls::DEFAULT
    }
}

/// The [`Kernel`] of a [`HysteresisNode`].
#[derive(Clone, Debug)]
pub struct HysteresisKernel<F: Float> {
    input: ChannelTopology,
    factor: OversamplingFactor,
    saturation: Normalized,
    coercivity: Normalized,
    stage: Hysteresis<F>,
    oversampled: Option<Oversampled<F>>,
}

impl<F: Float + Lerp> HysteresisKernel<F> {
    fn new(config: &HysteresisConfig, input: ChannelTopology) -> Self {
        Self {
            input,
            factor: config.factor,
            saturation: config.saturation,
            coercivity: config.coercivity,
            stage: Hysteresis::<F>::new(
                config.width,
                SampleRate::SR_48K,
                config.saturation,
                config.coercivity,
            ),
            oversampled: None,
        }
    }
}

impl<F: Float + Lerp> Kernel for HysteresisKernel<F> {
    type Float = F;
    type Set = HysteresisSet;

    const GRID: usize = COEFF_INTERVAL;

    fn shape(&self) -> Shape {
        Shape::through(self.input).cost(Cost::Heavy)
    }

    fn prepare(&mut self, rate: SampleRate, max_block: MaxBlock) {
        let width = usize::from(self.input.width().count());
        let (oversampled, rate) = Oversampled::open(self.factor, rate, max_block, width);
        self.oversampled = oversampled;
        self.stage =
            Hysteresis::<F>::new(self.input.width(), rate, self.saturation, self.coercivity);
    }

    fn reset(&mut self) {
        self.stage.reset();
        Oversampled::reset(&mut self.oversampled);
    }

    fn retarget(&mut self, controls: &HysteresisControls) {
        self.stage.retarget(controls);
    }

    fn jump_to_target(&mut self) {
        self.stage.jump_to_target();
    }

    fn render(
        &mut self,
        block: &mut InputOutput<'_, F>,
        _: ControlSignals<'_, F>,
    ) -> Result<(), BlockMismatch> {
        Oversampled::render_stage(&mut self.oversampled, block, |stage| {
            self.stage.process(stage)
        })
    }

    fn latency(&self) -> Samples {
        Oversampled::latency(&self.oversampled)
    }

    /// The remanence never decays.
    fn tail(&self) -> Tail {
        Tail::Unbounded
    }

    fn tail_of(&mut self, _: &HysteresisControls) -> Tail {
        Tail::Unbounded
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{drive_step_amplitudes, impulse_peak, prepared};
    use tutti_graph_node::{Node, ParamNode};
    use tutti_units::UnitParam;

    fn node(drive: f64) -> HysteresisNode<f32> {
        prepared(HysteresisNode::<f32>::from(
            HysteresisConfig::new(1u16).drive(HysteresisDrive::of(Db::new(drive))),
        ))
    }

    /// The oversampler's cascade is linear phase, so a small pulse (the material is nearly
    /// reversible at -24 dB) peaks at the declared latency, at every factor.
    #[test]
    fn the_oversampler_delays_the_audio_by_the_declared_latency() {
        for factor in [
            OversamplingFactor::X2,
            OversamplingFactor::X4,
            OversamplingFactor::X8,
        ] {
            let mut n = prepared(HysteresisNode::<f32>::from(
                HysteresisConfig::new(1u16)
                    .drive(HysteresisDrive::MIN)
                    .saturation(Normalized::of(1.0))
                    .oversampling(factor),
            ));
            let latency = n.shape().latency.samples().get();
            assert!(latency > 0, "{factor:?}");
            let (peak, _) = impulse_peak(&mut n, 4_000);
            assert_eq!(peak, latency, "{factor:?}");
        }
    }

    /// A drive step of +18 dB (a factor of 7.94 in the field) raises the output by less than
    /// that: the slope of the material falls toward saturation, `m < 1`.
    #[test]
    fn the_drive_is_settable_by_unit_param_and_the_material_saturates() {
        let mut n = node(0.0);
        let (a, b, after) = drive_step_amplitudes(&mut n, Db::new(18.0));
        assert!(b > a && b < 7.94 * a, "{a} -> {b}");
        assert!(
            after.iter().all(|v| v.abs() < 1.1),
            "the output stays within the saturation"
        );
        assert_eq!(
            n.param_set().set(UnitParam::Cutoff, 2.0),
            Err(tutti_graph_node::SetError::NoSuchParam(
                UnitParam::Cutoff.into()
            ))
        );
    }
}
