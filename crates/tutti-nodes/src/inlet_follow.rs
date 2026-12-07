//! [`InletFollowNode`]: an inlet that follows its producer's clock.

use tutti_buffers::{ChannelLayout, Float, MaxBlock, Wave};
use tutti_dsp::{FillController, LoopBandwidth, VariableRate, VariableResampler};
use tutti_graph::{InletRing, TapReader};
use tutti_graph_node::{Cx, IntoNode, Io, Node, NodeParts, Prepare, SampleRates, Shape, Status};
use tutti_rt::{Counter, CounterWriter, Gauge, GaugeWord, GaugeWriter, counter, gauge};
use tutti_units::{Latency, Losses, SampleRate, Samples, Tail};

/// The frames a ring holds, as a gauge reads them. `Samples` itself is no `GaugeWord`:
/// `tutti-units` cannot name the trait, and an impl in `tutti-rt` overlaps its blanket impl
/// over every `Unit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fill(Samples);

impl GaugeWord for Fill {
    fn to_bits(self) -> u64 {
        self.0.get() as u64
    }
    fn from_bits(bits: u64) -> Self {
        Self(Samples::new(usize::try_from(bits).unwrap_or(usize::MAX)))
    }
}

/// The readings of an [`InletFollowNode`] once inserted. Clones share the cells.
///
/// All three are measurements the node writes once per block, so reading them from any
/// thread is wait-free.
#[derive(Clone, Debug)]
pub struct InletFollowControls {
    ratio: Gauge<VariableRate>,
    fill: Gauge<Fill>,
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
        self.fill.get().0
    }

    /// The input frames the node had to pad with silence because the ring ran dry:
    /// cumulative, never reset on read.
    #[must_use]
    pub fn underruns(&self) -> Losses {
        self.underruns.get()
    }
}

/// What an [`InletFollowNode`] is made from: its ring, the fill to hold and, optionally,
/// how fast the ratio follows the fill.
///
/// The width is the ring's, fixed when the ring was opened.
#[derive(Debug)]
pub struct InletFollowConfig<F: Float> {
    ring: InletRing<F>,
    target: Samples,
    bandwidth: LoopBandwidth,
}

impl<F: Float> InletFollowConfig<F> {
    /// A node over `ring` holding `target` frames in it, at the default [`LoopBandwidth`].
    #[must_use]
    pub fn new(ring: InletRing<F>, target: Samples) -> Self {
        Self {
            ring,
            target,
            bandwidth: LoopBandwidth::DEFAULT,
        }
    }

    /// The loop bandwidth: how fast the ratio follows the fill.
    #[must_use]
    pub fn bandwidth(self, bandwidth: LoopBandwidth) -> Self {
        Self { bandwidth, ..self }
    }

    /// The frames a ring of `layout` must hold for a node holding `target` frames and
    /// prepared for blocks of `max_block`: the fill it holds, the input a block reads at the fastest ratio
    /// ([`VariableRate::MAX`]) and the resampler's [`LATENCY`](VariableResampler::LATENCY).
    /// A ring shallower than this cannot hold the fill beside a block's read.
    #[must_use]
    pub fn ring_need(layout: ChannelLayout, target: Samples, max_block: MaxBlock) -> Samples {
        let resampler = VariableResampler::<F>::new(layout);
        target + block_input(&resampler, max_block) + VariableResampler::<F>::LATENCY
    }
}

/// The input frames a block of `max_block` reads at the fastest ratio.
fn block_input<F: Float>(resampler: &VariableResampler<F>, max_block: MaxBlock) -> Samples {
    resampler.input_needed(max_block.samples(), VariableRate::MAX)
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
/// Made on the control side from an [`InletFollowConfig`] (`InletFollowNode::from`);
/// `process` allocates and locks nothing. Not `Clone`, and inserted **unforkable**, as the
/// plain inlet is: the ring has one consumer.
///
/// A frame the resampler did not consume is carried to the next block only if it came from
/// the ring; padding is never carried, so it never counts as fill.
#[derive(Debug)]
pub struct InletFollowNode<F: Float> {
    reader: TapReader<F>,
    rate: SampleRate,
    controller: FillController,
    resampler: VariableResampler<F>,
    /// The input a block reads: the frames carried from the block before, then what the
    /// ring gave. Sized in `prepare`.
    scratch: Wave<F>,
    /// The ring frames at the front of `scratch` the last block did not consume.
    carry: usize,
    readings: InletFollowControls,
    ratio: GaugeWriter<VariableRate>,
    fill: GaugeWriter<Fill>,
    underruns: CounterWriter<Losses>,
}

impl<F: Float> From<InletFollowConfig<F>> for InletFollowNode<F> {
    fn from(config: InletFollowConfig<F>) -> Self {
        let InletFollowConfig {
            ring,
            target,
            bandwidth,
        } = config;
        let rate = ring.rate();
        let layout = ring.layout();
        let (ratio, ratio_reading) = gauge(VariableRate::UNITY);
        let (fill, fill_reading) = gauge(Fill(Samples::ZERO));
        let (underruns, underrun_reading) = counter::<Losses>();
        Self {
            reader: ring.into_reader(),
            rate,
            controller: FillController::new(target, rate).bandwidth(bandwidth),
            resampler: VariableResampler::new(layout),
            scratch: Wave::new(usize::from(layout.count()), rate),
            carry: 0,
            readings: InletFollowControls {
                ratio: ratio_reading,
                fill: fill_reading,
                underruns: underrun_reading,
            },
            ratio,
            fill,
            underruns,
        }
    }
}

impl<F: Float> InletFollowNode<F> {
    fn publish(&mut self, ratio: VariableRate, fill: Samples) {
        self.ratio.set(ratio);
        self.fill.set(Fill(fill));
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
        let frames = block_input(&self.resampler, prepare.max_block()) + Samples::new(2);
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
        let fill = self.reader.available() + Samples::new(self.carry);
        // Nothing is popped unless the block can be written: a popped frame is gone.
        let Ok(mut out) = outputs.planes_mut() else {
            outputs.iter_mut().for_each(|plane| plane.fill(F::ZERO));
            self.publish(VariableRate::UNITY, fill);
            return Status::Modified;
        };
        if out.channels() != width {
            out.silence();
            self.publish(VariableRate::UNITY, fill);
            return Status::Modified;
        }
        let block = out.frames();
        let ratio = self.controller.observe(fill, block);
        self.publish(ratio, fill);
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
        let Ok(consumed) = self.resampler.process(
            input.slice(Samples::ZERO..Samples::new(need)),
            out.reborrow(),
            ratio,
        ) else {
            // Nothing was read or written: the ring frames wait for the next block.
            out.silence();
            self.carry = filled;
            return Status::Modified;
        };
        let consumed = consumed.get();
        // The ring frames not consumed are offered again first next block; padding is not.
        let kept = filled.saturating_sub(consumed);
        for channel in 0..width {
            self.scratch
                .channel_mut(channel)
                .samples_mut()
                .copy_within(consumed..consumed + kept, 0);
        }
        self.carry = kept;
        let padded = consumed.saturating_sub(filled);
        if padded > 0 {
            self.underruns.add(Losses::lost(padded as u64));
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

/// As the node it makes.
impl<F: Float> IntoNode<F> for InletFollowConfig<F> {
    type Controls = InletFollowControls;

    fn into_parts(self) -> NodeParts<InletFollowControls, F> {
        InletFollowNode::from(self).into_parts()
    }
}
