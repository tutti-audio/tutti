//! [`InletFollowNode`]: an inlet that follows its producer's clock.

use tutti_buffers::{Float, Wave};
use tutti_dsp::{FillController, LoopBandwidth, VariableRate, VariableResampler};
use tutti_graph::{
    Cx, InletRing, IntoNode, Io, Node, NodeParts, Prepare, SampleRates, Shape, Status, TapReader,
};
use tutti_rt::{Counter, CounterWriter, Gauge, GaugeWriter, counter, gauge};
use tutti_units::{Latency, Losses, SampleRate, Samples, Seconds, Tail};

/// The readings of an [`InletFollowNode`] once inserted. Clones share the cells.
///
/// All three are measurements the node writes once per block, so reading them from any
/// thread is wait-free.
#[derive(Clone, Debug)]
pub struct InletFollowControls {
    ratio: Gauge<VariableRate>,
    /// The fill as the time it spans: a frame count is not a `Reading`, a duration is.
    fill: Gauge<Seconds>,
    rate: SampleRate,
    underruns: Counter<Losses>,
}

impl InletFollowControls {
    /// The ratio the last block read the ring at: input frames per output frame.
    /// [`VariableRate::UNITY`] until the first block.
    #[must_use]
    pub fn ratio(&self) -> VariableRate {
        self.ratio.get()
    }

    /// The frames the ring held when the last block began, those carried over from the
    /// block before included.
    #[must_use]
    pub fn fill(&self) -> Samples {
        self.fill.get().to_samples(self.rate)
    }

    /// The input frames the node had to pad with silence because the ring ran dry:
    /// cumulative, never reset on read.
    #[must_use]
    pub fn underruns(&self) -> Losses {
        self.underruns.get()
    }
}

/// A node that copies a ring of its own into the graph at the rate its producer really
/// runs at.
///
/// An [`InletNode`](tutti_graph::InletNode) reads one frame per output frame, so a
/// producer whose clock is a little fast or slow fills or drains the ring until it loses
/// frames or runs dry. This node reads the ring through a [`VariableResampler`] whose
/// ratio a [`FillController`] steers per block from the ring's fill, holding the fill at
/// a target: the resampler absorbs the drift (within [`VariableRate`]'s range, 50 000 ppm)
/// and nothing is dropped or repeated. The ring's rate is still the graph's, and a graph
/// prepared at another rate is refused.
///
/// A ring that holds less than a block needs is padded with silence, and the frames
/// padded are counted in [`InletFollowControls::underruns`]. The latency it
/// reports is the resampler's, [`VariableResampler::LATENCY`] frames, only: the fill the
/// controller holds is extra buffering in the ring, not reported latency.
///
/// Made on the control side from its ring and the fill to hold (`InletFollowNode::from((ring, target))`); `process`
/// allocates and locks nothing. Not `Clone`, and inserted **unforkable**, as the plain
/// inlet is: the ring has one consumer.
#[derive(Debug)]
pub struct InletFollowNode<F: Float> {
    reader: TapReader<F>,
    rate: SampleRate,
    controller: FillController,
    resampler: VariableResampler<F>,
    /// The input a block reads: the frame carried from the block before, then what the
    /// ring gave. Sized in `prepare`.
    scratch: Wave<F>,
    /// The frames at the front of `scratch` the last block did not consume.
    carry: usize,
    readings: InletFollowControls,
    ratio: GaugeWriter<VariableRate>,
    fill: GaugeWriter<Seconds>,
    underruns: CounterWriter<Losses>,
}

/// A node over a ring and the fill to hold, at the default [`LoopBandwidth`].
impl<F: Float> From<(InletRing<F>, Samples)> for InletFollowNode<F> {
    fn from((ring, target): (InletRing<F>, Samples)) -> Self {
        let rate = ring.rate();
        let layout = ring.layout();
        let (ratio, ratio_reading) = gauge(VariableRate::UNITY);
        let (fill, fill_reading) = gauge(Seconds::new(0.0));
        let (underruns, underrun_reading) = counter::<Losses>();
        Self {
            reader: ring.into_reader(),
            rate,
            controller: FillController::new(target, rate),
            resampler: VariableResampler::new(layout),
            scratch: Wave::new(usize::from(layout.count()), rate),
            carry: 0,
            readings: InletFollowControls {
                ratio: ratio_reading,
                fill: fill_reading,
                rate,
                underruns: underrun_reading,
            },
            ratio,
            fill,
            underruns,
        }
    }
}

impl<F: Float> InletFollowNode<F> {
    /// The loop bandwidth: how fast the ratio follows the fill.
    #[must_use]
    pub fn bandwidth(mut self, bandwidth: LoopBandwidth) -> Self {
        self.controller = self.controller.bandwidth(bandwidth);
        self
    }
}

impl<F: Float> Node<F> for InletFollowNode<F> {
    /// As wide as the ring and running at its rate only, a live source
    /// ([`Tail::Unbounded`]) that delays by the resampler's latency.
    fn shape(&self) -> Shape {
        Shape::source_unassigned(self.reader.layout())
            .with_rates(SampleRates::of(self.rate, self.rate))
            .latency(Latency::new(VariableResampler::<F>::LATENCY))
            .tail(Tail::Unbounded)
    }

    /// Sizes the input for the longest block at the fastest ratio, with room for the
    /// frame carried and the one the head's position adds.
    fn prepare(&mut self, prepare: &Prepare) {
        let frames = self
            .resampler
            .input_needed(prepare.max_block().samples(), VariableRate::MAX)
            + Samples::new(2);
        self.scratch = Wave::zero(
            self.resampler.channels(),
            self.rate,
            frames.to_seconds(self.rate),
        );
        self.carry = 0;
    }

    fn process(&mut self, _cx: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        let width = self.resampler.channels();
        let (_, mut outputs) = io.split();
        // Nothing is popped unless the block can be written: a popped frame is gone.
        let planes = if outputs.len() == width {
            outputs.planes_mut().ok()
        } else {
            None
        };
        let Some(mut out) = planes else {
            outputs.iter_mut().for_each(|plane| plane.fill(F::ZERO));
            return Status::Modified;
        };
        let block = out.frames();
        let fill = self.reader.available() + Samples::new(self.carry);
        let ratio = self.controller.observe(fill, block);
        let need = self.resampler.input_needed(block, ratio).get();
        // A block the input was not sized for (or an empty one) is silence, the ring untouched.
        if need > self.scratch.len().get() || need < self.carry {
            out.silence();
            return Status::Modified;
        }
        // The ring fills what follows the carried frames; what it lacks is silence.
        let mut input = self.scratch.planes_mut();
        let popped = self
            .reader
            .pop_planes(input.slice_mut(Samples::new(self.carry)..Samples::new(need)))
            .map_or(0, Samples::get);
        let filled = self.carry + popped;
        input
            .slice_mut(Samples::new(filled)..Samples::new(need))
            .silence();
        let consumed = self
            .resampler
            .process(
                input.slice(Samples::ZERO..Samples::new(need)),
                out.reborrow(),
                ratio,
            )
            .map_or(need, Samples::get);
        // The frames not consumed are offered again first next block.
        for channel in 0..width {
            self.scratch
                .channel_mut(channel)
                .samples_mut()
                .copy_within(consumed..need, 0);
        }
        self.carry = need - consumed;
        self.ratio.set(ratio);
        self.fill.set(fill.to_seconds(self.rate));
        if need > filled {
            self.underruns.add(Losses::lost((need - filled) as u64));
        }
        Status::Modified
    }

    fn reset(&mut self) {
        self.resampler.reset();
        self.controller.reset();
        self.carry = 0;
    }
}

/// Inserted **unforkable**, as [`InletNode`](tutti_graph::InletNode) is, with its
/// readings as its controls.
impl<F: Float> IntoNode<F> for InletFollowNode<F> {
    type Controls = InletFollowControls;

    fn into_parts(self) -> NodeParts<InletFollowControls, F> {
        let controls = self.readings.clone();
        NodeParts::new(Box::new(self), controls, None, None)
    }
}
