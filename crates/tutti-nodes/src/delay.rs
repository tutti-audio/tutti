//! The feedback delay, [`DelayNode`].
//!
//! [`DelayLine`](tutti_dsp::DelayLine) is the bare fractional-read ring;
//! [`DelayBank`] is the delay over buffers views (the loop, the routing, the ramps), and
//! this file holds the kernel that retargets it, the cells and how the graph reaches them. The
//! read is fractional: a delay whose time is modulated must interpolate between taps or it
//! steps audibly.

use tutti_buffers::MaxBlock;
use tutti_buffers::{Float, InputOutput};
use tutti_dsp::{
    BlockMismatch, COEFF_INTERVAL, DelayBank, DelayControls, DelayLayout, DelayRamps, DelaySignals,
    GAIN_RAMP, Lerp, MaxDelay,
};
use tutti_graph_node::{Cost, Shape};
use tutti_units::{Bpm, DelaySync, Feedback, SampleRate, Seconds, Tail};

#[cfg(doc)]
use tutti_buffers::ChannelTopology;
#[cfg(doc)]
use tutti_dsp::{ChannelTimes, FeedbackRouting, InterpolationMode};

use crate::kernel::{ControlSignals, Kernel, KernelNode};
use crate::tail_clock::frames_tail;

/// What a [`DelayNode`] is made from: the [`DelayLayout`] of its lines and the controls it
/// starts at.
///
/// The layout holds the bus, the longest delay, the interpolation, the routing, the
/// channel times and the notes, checked against each other where it is built
/// ([`DelayLayoutBuilder::build`](tutti_dsp::DelayLayoutBuilder::build)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DelayConfig {
    layout: DelayLayout,
    controls: DelayControls,
}

impl DelayConfig {
    /// A delay built to `layout`, at [`DelayControls::DEFAULT`].
    #[must_use]
    pub const fn new(layout: DelayLayout) -> Self {
        Self {
            layout,
            controls: DelayControls::DEFAULT,
        }
    }

    /// The controls the cells start at.
    #[must_use]
    pub const fn controls(mut self, controls: DelayControls) -> Self {
        self.controls = controls;
        self
    }
}

/// A feedback delay of any width: `N` audio inputs, `N` outputs, one delay line per
/// channel.
///
/// A [`KernelNode`] over [`DelayKernel`], the loop being [`DelayBank`]'s; this file holds the
/// cells and how the graph reaches them.
///
/// Made from a [`DelayConfig`] (`DelayNode::from`) over a [`DelayLayout`]: any width up to one
/// bus (16 channels), on a checked [`ChannelTopology`], with the [`MaxDelay`] and the
/// [`InterpolationMode`] of your own, and the layout's cross-feedback [`FeedbackRouting`] and
/// times of the channels past the first ([`ChannelTimes`]).
///
/// # The loop
///
/// Each channel recirculates its own delayed tap, scaled by the **feedback**, and, when
/// the layout has a routing, the taps of the other channels, scaled by the
/// **cross-feedback**. Width 2 defaults to the swap routing `[[0, 1], [1, 0]]` (a stereo
/// ping-pong) and every other width to none, where the cross-feedback is inert. The
/// feedback and cross-feedback are bounded as a **pair**
/// ([`Feedback::stable_pair`]), so the loop gain stays under [`Feedback::MAX_STABLE`]
/// whatever they, or the routing, say.
///
/// # Seconds or notes
///
/// The delay is timed in seconds or in notes, and a running delay switches between the two:
/// the node's `sync` param is the step it reads, once per block, [`DelaySync::Free`] or
/// [`DelaySync::Synced`]; `session.set(key.sync().to(DelaySync::Synced))` sets it. It is a
/// stepped param, the last port, and lands whole.
///
/// While synced, each channel is delayed by its [`NoteDuration`](tutti_music::NoteDuration) of
/// the layout ([`DelayLayoutBuilder::notes`](tutti_dsp::DelayLayoutBuilder::notes), a quarter
/// note each by default): the node reads the transport's tempo once per block
/// ([`Kernel::tempo`]) and the channel's time is the note's beats at that tempo
/// (`beats * 60 / bpm` seconds), clamped into the line. A tempo that moves moves the time
/// through the same ramp as a time control, and a stopped transport has its set tempo.
///
/// A switch moves each channel's time from where it is to the other source's, at no more than
/// [`DELAY_SLEW`](tutti_dsp::DELAY_SLEW) frames of delay per frame, and the lines keep what
/// they hold: the echoes in flight go on. The time control is not in use while synced and the
/// tempo is not while free; each is kept, so a switch back aims at the value it then has.
///
/// The output is the delayed signal alone (the wet signal). The blend with the dry input
/// is the graph's: `Editor::set_mix` mixes the output with the input, which this node
/// does not delay (it declares no latency: the echo is the effect, and PDC must not delay
/// the rest of the mix to line up with it).
///
/// # The controls
///
/// The ports are in this order: **time**, **feedback**, **cross-feedback**, **sync**.
///
/// - The **time** ([`DelayTime`](tutti_units::UnitParam::DelayTime), in seconds) is channel
///   0's, and clamped into `0..=max_delay`. The other channels follow it, or hold a time of
///   their own that is a construction constant ([`ChannelTimes`]).
///   A time the graph feeds drives **every** channel through one shared value, per frame
///   (the natural flanger control: the lines interpolate); a frame that is not finite falls
///   back to the time of the cell. A cell that moves ramps, at no more than
///   [`DELAY_SLEW`](tutti_dsp::DELAY_SLEW) frames of delay per frame: a moving delay is a
///   pitch bend, so it is its speed that is bounded, whatever the distance.
/// - The **feedback** is per frame too when driven, clamped into the stable range; a cell
///   that moves ramps over [`GAIN_RAMP`].
/// - The **cross-feedback** is a cell the stream's 16-frame grid reads, and ramps like the
///   feedback.
/// - The **sync** ([`Sync`](tutti_units::UnitParam::Sync)) is a stepped param, the step of
///   [`DelaySync`], read once per block.
///
/// # In a graph
///
/// A graph node ([`IntoNode`](tutti_graph_node::IntoNode)): inserted, its controls are a
/// [`ParamSet`](tutti_graph_node::ParamSet) over those four, and a fork of it starts from the
/// values last set through it. The graph prepares it at the device rate, which sizes the
/// lines (`ceil(max_delay * rate)` frames each), before its first block; a re-prepare
/// empties them.
///
/// # The tail
///
/// The declared tail is the ceiling: the line at the greatest stable feedback
/// ([`Feedback::MAX_STABLE`]), or [`Tail::Unbounded`] when that is past
/// [`MAX_NODE_TAIL`](tutti_graph_node::MAX_NODE_TAIL) (a line of more than about 87 ms), and
/// [`Tail::Unknown`] before the node is prepared. The node narrows it each block to what
/// rings at the controls in force: the first echo and the passes round the loop to fall to
/// the floor ([`TAIL_FLOOR`](tutti_dsp::TAIL_FLOOR)) at the loop gain `feedback +
/// cross-feedback`, each as long as the longest channel's delay, the larger over where a ramp
/// is, where it goes and the controls. A time, feedback or cross-feedback a signal drives is
/// asked at its longest (the longest line, the stable bound), the others as their cells hold
/// them. A synced delay rings for the longest the line holds, as the tempo moves without a
/// control moving. Once the input has been silent for that long the
/// node cuts the loop off and parks ([`KernelNode`]).
///
/// `F` is the float of the graph it runs in, and of the lines and the ramps; a line holds
/// `ceil(max_delay * rate)` frames of it, so an `f32` graph halves the memory of an `f64` one.
pub type DelayNode<F> = KernelNode<DelayKernel<F>>;

kernel_config!(DelayConfig => DelayNode<F> where [F: Float + Lerp],
    set(_): DelaySet = DelaySet);

impl<F: Float + Lerp> From<DelayConfig> for DelayNode<F> {
    /// The lines are sized at the rate [`Node::prepare`](tutti_graph_node::Node::prepare) hands it,
    /// which is what makes `max_delay` hold at whatever rate the graph runs at. Allocates.
    fn from(config: DelayConfig) -> Self {
        Self::with_kernel(
            DelayKernel::new(config.layout),
            config.kernel_set(),
            config.controls,
        )
    }
}

/// The delay's controls: the time and the feedback, which are read per frame when the
/// graph drives them, the cross-feedback, and the sync, a stepped param.
///
/// The ports are in this order: time, feedback, cross-feedback, sync.
#[derive(Clone, Copy, Debug)]
pub struct DelaySet;

control_set! {
    DelaySet(s): DelayControls = DelayControls::DEFAULT;
    live: (all);
    DelayTime => Seconds = time { fast, longest = MaxDelay::CAP.get() },
    Feedback => Feedback = feedback { fast, longest = Feedback::MAX_STABLE.get() },
    CrossFeedback => Feedback = cross_feedback { whole, longest = Feedback::MAX_STABLE.get() },
    // A stepped param, and a synced delay is the longest the line holds (step 1).
    Sync => DelaySync = sync { whole, longest = 1.0 };

    fn defaults(&self) -> DelayControls {
        DelayControls::DEFAULT
    }
}

impl DelaySet {
    /// The control signal of the time, in seconds: the first [`fast`](crate::ControlRead::Fast) row.
    const TIME_SIGNAL: usize = 0;
    /// The control signal of the feedback: the second fast row. The cross-feedback is not a control signal: it
    /// is read on the stream grid.
    const FEEDBACK_SIGNAL: usize = 1;
}

/// The feedback delay as a [`Kernel`]: a [`DelayBank`] sized at the prepared rate and the
/// ramps of the delay and the feedbacks it reads.
///
/// The time and the feedback are read per frame when the graph drives them
/// ([`ControlSignals`]); a cell that moves lands whole on the stream grid and ramps here.
/// The tail is the ceiling of [`DelayBank::tail`] and what [`DelayBank::tail_of`] narrows it
/// to at the controls ([`Kernel::tail`], [`Kernel::tail_of`]).
#[derive(Clone, Debug)]
pub struct DelayKernel<F: Float> {
    layout: DelayLayout,
    /// The lines, sized when the rate is known: `None` until [`prepare`](Kernel::prepare).
    bank: Option<DelayBank<F>>,
    ramps: DelayRamps<F>,
    /// The tempo of the block in hand: `None` until a block tells it.
    tempo: Option<Bpm>,
    /// The controls the ramps were last aimed at.
    controls: DelayControls,
}

impl<F: Float + Lerp> DelayKernel<F> {
    /// A delay built to `layout`. It has no lines until `prepare` gives it a rate.
    fn new(layout: DelayLayout) -> Self {
        Self {
            layout,
            bank: None,
            ramps: DelayRamps::new(0),
            tempo: None,
            controls: DelayControls::DEFAULT,
        }
    }
}

impl<F: Float + Lerp> Kernel for DelayKernel<F> {
    type Float = F;
    type Set = DelaySet;

    /// A cell that moves reaches the render within 16 frames, wherever the blocks fall.
    const GRID: usize = COEFF_INTERVAL;

    fn shape(&self) -> Shape {
        let input = self.layout.input();
        Shape::through(input).cost(Cost::Moderate)
    }

    /// Sizes a line per channel at `rate` (`ceil(max_delay * rate)` frames: a re-prepare
    /// empties them, the delays in frames having been the old rate's) and the feedback
    /// ramps from [`GAIN_RAMP`] at it, the conversion saturating: a prepare must not panic.
    fn prepare(&mut self, rate: SampleRate, _: MaxBlock) {
        let steps = u32::try_from(GAIN_RAMP.to_samples_ceil(rate).get()).unwrap_or(u32::MAX);
        self.bank = Some(DelayBank::new(&self.layout, rate));
        self.ramps = DelayRamps::new(steps);
        self.tempo = None;
    }

    /// Keeps the block's tempo, and aims the times again when it moved: a synced delay's
    /// times move through their ramp, and a free one's targets are the same ones. It runs
    /// before the block's controls are read: on the first block after a prepare, a reset or
    /// a fork, the node's retarget and jump that follow override what this aims.
    fn tempo(&mut self, tempo: Bpm) {
        if self.tempo == Some(tempo) {
            return;
        }
        self.tempo = Some(tempo);
        if let Some(bank) = &self.bank {
            bank.retarget(&mut self.ramps, &self.controls, self.tempo);
        }
    }

    fn reset(&mut self) {
        if let Some(bank) = &mut self.bank {
            bank.reset();
        }
    }

    fn retarget(&mut self, controls: &DelayControls) {
        let Some(bank) = &self.bank else { return };
        bank.retarget(&mut self.ramps, controls, self.tempo);
        self.controls = *controls;
    }

    fn jump_to_target(&mut self) {
        self.ramps.jump_to_target();
    }

    fn render(
        &mut self,
        block: &mut InputOutput<'_, F>,
        signals: ControlSignals<'_, F>,
    ) -> Result<(), BlockMismatch> {
        let signals = DelaySignals {
            time: signals.get(DelaySet::TIME_SIGNAL),
            feedback: signals.get(DelaySet::FEEDBACK_SIGNAL),
        };
        match &mut self.bank {
            Some(bank) => bank.process(&mut self.ramps, signals, block),
            None => Ok(()),
        }
    }

    /// The bank's ceiling (the greatest stable feedback through the longest line), or
    /// [`Tail::Unbounded`] when that is past what a graph takes as a finite figure
    /// ([`MAX_NODE_TAIL`](tutti_graph_node::MAX_NODE_TAIL) at the prepared rate): the node still
    /// narrows it each block to what rings. Unknown until prepared.
    fn tail(&self) -> Tail {
        match &self.bank {
            None => Tail::Unknown,
            Some(bank) => match bank.tail() {
                Tail::Finite(n) => frames_tail(n.get() as u64, bank.rate()),
                other => other,
            },
        }
    }

    fn tail_of(&mut self, controls: &DelayControls) -> Tail {
        self.bank
            .as_ref()
            .map_or(Tail::Unknown, |bank| bank.tail_of(&self.ramps, controls))
    }
}

#[cfg(test)]
mod tests {
    use tutti_buffers::Planes;
    // The tests other than the `f64` ones pin the `f32` instantiation, the session's audio
    // format, so their tolerances are `f32`'s.
    use super::*;
    use tutti_buffers::ChannelLayout;
    use tutti_buffers::ChannelTopology;
    use tutti_dsp::{ChannelTimes, FeedbackRouting, MaxDelay};
    use tutti_graph_node::{Node, ParamNode};
    use tutti_node_contract::{assert_declared_tail, assert_param_fork, drive, prepared};
    use tutti_units::{Gain, Latency, Samples, Tail, UnitParam};

    /// A rate at which a time of `n / 1024` seconds is exactly `n` frames.
    const RATE: SampleRate = SampleRate::of(1_024.0);
    const MAX: MaxDelay = MaxDelay::of(Seconds::new(1.0));

    fn controls(time: f64, feedback: f64, cross: f64) -> DelayControls {
        DelayControls {
            sync: DelaySync::Free,
            time: Seconds::new(time),
            feedback: Feedback::new(feedback),
            cross_feedback: Feedback::new(cross),
        }
    }

    /// `n` frames, as the time a delay of that many frames is asked for by.
    fn frames(n: f64) -> f64 {
        n / RATE.get()
    }

    fn bus(width: u16) -> ChannelTopology {
        ChannelTopology::default_for(ChannelLayout::from(width)).expect("a test width is one bus")
    }

    /// `node` prepared at [`RATE`], over `inputs` (one `Vec` per channel) frame by frame,
    /// `params[k]` on param port `k` when `Some` (so a change lands whole on its frame).
    fn frames_of(
        mut node: DelayNode<f32>,
        inputs: &[Vec<f32>],
        params: &[Option<&[f32]>],
    ) -> Vec<Vec<f32>> {
        node = prepared(node, RATE, 1024);
        let n = inputs[0].len();
        let mut out = vec![Vec::with_capacity(n); inputs.len()];
        for i in 0..n {
            let ins: Vec<&[f32]> = inputs.iter().map(|c| &c[i..=i]).collect();
            let ps: Vec<Option<&[f32]>> = params.iter().map(|p| p.map(|v| &v[i..=i])).collect();
            for (o, v) in
                out.iter_mut()
                    .zip(drive(&mut node, RATE, Planes::new(&ins).unwrap(), &ps))
            {
                o.push(v[0]);
            }
        }
        out
    }

    /// An impulse of `len` frames on each of `width` channels where `hot`.
    fn impulses(width: usize, len: usize, hot: &[usize]) -> Vec<Vec<f32>> {
        (0..width)
            .map(|c| {
                let mut v = vec![0.0; len];
                if hot.contains(&c) {
                    v[0] = 1.0;
                }
                v
            })
            .collect()
    }

    /// A fork starts from the values last set through the node's `ParamSet` and shares no
    /// cell with it, and the set has the four controls in the layout's order.
    #[test]
    fn a_fork_starts_from_the_authored_values_and_shares_nothing() {
        let node = DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                .controls(controls(0.05, 0.4, 0.2)),
        );
        assert_eq!(
            node.param_set().params().collect::<Vec<_>>(),
            [
                UnitParam::DelayTime,
                UnitParam::Feedback,
                UnitParam::CrossFeedback,
                UnitParam::Sync
            ]
        );
        assert_param_fork(node);
    }

    /// The node declares time, feedback, cross-feedback and sync as its params in that order,
    /// each with its control as the base, and never changes the arity: a delay is as wide as
    /// it was built, in and out. It declares no latency (musical delay is not processing
    /// delay) and a tail that is unknown, since a feedback loop rings as long as it says.
    #[test]
    fn the_shape_declares_the_four_controls_and_no_latency() {
        let d = DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                .controls(controls(0.01, 0.5, 0.25)),
        );
        let shape = d.shape();
        assert_eq!(
            shape.params.as_slice(),
            &[
                UnitParam::DelayTime,
                UnitParam::Feedback,
                UnitParam::CrossFeedback,
                UnitParam::Sync
            ][..]
        );
        assert_eq!(
            (shape.audio_in().count(), shape.audio_out().count()),
            (2, 2)
        );
        assert_eq!(shape.latency, Latency::new(Samples::new(0)));
        assert_eq!(
            d.param_base(0),
            Some(0.01),
            "the time's base is its control"
        );
        assert_eq!(d.param_base(1), Some(0.5));
        assert_eq!(d.param_base(2), Some(0.25));
        assert_eq!(d.param_base(3), Some(0.0), "the sync's base is its step");
        assert_eq!(d.param_base(4), None, "no fifth param");
        let wide = DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(bus(6), MAX)).controls(controls(0.01, 0.3, 0.0)),
        );
        assert_eq!(
            (
                wide.shape().audio_in().count(),
                wide.shape().audio_out().count()
            ),
            (6, 6)
        );
        let mono = DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(ChannelTopology::MONO, MAX))
                .controls(controls(0.01, 0.3, 0.0)),
        );
        assert_eq!(mono.shape().audio_in().count(), 1);
    }

    /// A zero delay without feedback passes the input through.
    #[test]
    fn a_zero_delay_passes_the_input_through() {
        let node = DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(ChannelTopology::MONO, MAX))
                .controls(controls(0.0, 0.0, 0.0)),
        );
        let out = frames_of(node, &[vec![0.5]], &[]);
        assert_eq!(out[0][0], 0.5);
    }

    /// The echo is heard at the delay, and the stereo channels have times of their own when
    /// the layout gives the right one (here 5 and 10 frames).
    #[test]
    fn the_stereo_channels_echo_at_their_own_times() {
        let layout = DelayLayout::builder(ChannelTopology::STEREO, MAX)
            .times(ChannelTimes::try_from(&[Seconds::new(frames(10.0))][..]).unwrap())
            .build()
            .unwrap();
        let node = DelayNode::<f32>::from(DelayConfig::new(layout).controls(controls(
            frames(5.0),
            0.0,
            0.0,
        )));
        let out = frames_of(node, &impulses(2, 12, &[0, 1]), &[]);
        let heard = |c: &[f32]| c.iter().position(|&s| s != 0.0);
        assert_eq!((heard(&out[0]), heard(&out[1])), (Some(5), Some(10)));
    }

    /// An impulse on the left only is picked up by the right through the default swap
    /// routing, and by neither when the cross-feedback is zero.
    #[test]
    fn the_stereo_cross_feedback_reaches_the_other_channel() {
        let x = impulses(2, 41, &[0]);
        let out = frames_of(
            DelayNode::<f32>::from(
                DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                    .controls(controls(frames(10.0), 0.0, 0.5)),
            ),
            &x,
            &[],
        );
        assert_eq!(
            out[1][20], 0.5,
            "the right hears the left's echo a period on, scaled"
        );
        let out = frames_of(
            DelayNode::<f32>::from(
                DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                    .controls(controls(frames(10.0), 0.0, 0.0)),
            ),
            &x,
            &[],
        );
        assert!(out[1].iter().all(|&s| s == 0.0));
    }

    /// A 6-channel delay: an impulse on channel 3 echoes only on channel 3, and the
    /// cross-feedback (which has nowhere to go with no routing) is inert.
    #[test]
    fn wide_delay_channels_are_independent_without_a_routing() {
        let node = DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(bus(6), MAX)).controls(controls(
                frames(10.0),
                0.0,
                0.9,
            )),
        );
        let out = frames_of(node, &impulses(6, 13, &[3]), &[]);
        for (c, ch) in out.iter().enumerate() {
            assert_eq!(ch.iter().any(|&s| s != 0.0), c == 3, "channel {c}");
        }
    }

    /// The time and feedback control signals are the time and feedback of each frame, **over the
    /// cells**: with the cells at zero, a control signal held at `D` frames and `g` is the echo train
    /// of the definition, `g^k` at `(k + 1) D`, and nothing between.
    #[test]
    fn fed_signals_are_the_time_and_feedback_over_the_cells() {
        let (d, g, len) = (16usize, 0.5f32, 16 * 8 + 3);
        let time = vec![frames(d as f64) as f32; len];
        let feedback = vec![g; len];
        let node = DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(ChannelTopology::MONO, MAX))
                .controls(controls(0.0, 0.0, 0.0)),
        );
        let out = frames_of(
            node,
            &impulses(1, len, &[0]),
            &[Some(&time), Some(&feedback)],
        );
        for (i, &y) in out[0].iter().enumerate() {
            let want = if i >= d && i % d == 0 {
                g.powi((i / d - 1) as i32)
            } else {
                0.0
            };
            assert!((y - want).abs() < 1e-6, "frame {i}: {y}, want {want}");
        }
    }

    /// A higher fed feedback is a longer and louder tail: the port drives the feedback.
    #[test]
    fn a_fed_feedback_drives_the_tail() {
        let run = |fb: f32| -> f32 {
            let node = DelayNode::<f32>::from(
                DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                    .controls(controls(frames(10.0), 0.0, 0.0)),
            );
            let signal = vec![fb; 200];
            let out = frames_of(node, &impulses(2, 200, &[0, 1]), &[None, Some(&signal)]);
            out[0][50..].iter().map(|s| s * s).sum()
        };
        let (low, high) = (run(0.1), run(0.9));
        assert!(high > low * 2.0, "low {low}, high {high}");
    }

    /// A ring routing spins an echo around a six-channel field: channel 0's impulse
    /// recirculates into channel 1's line and nowhere else on the first lap.
    #[test]
    fn a_ring_routing_feeds_each_channel_into_the_next() {
        let b = bus(6);
        let layout = DelayLayout::builder(b, MAX)
            .routing(FeedbackRouting::ring(b))
            .build()
            .unwrap();
        let node = DelayNode::<f32>::from(DelayConfig::new(layout).controls(controls(
            frames(10.0),
            0.0,
            0.8,
        )));
        let out = frames_of(node, &impulses(6, 26, &[0]), &[]);
        let energy: Vec<f32> = out
            .iter()
            .map(|c| c[1..].iter().map(|s| s * s).sum())
            .collect();
        assert!(energy[0] > 0.5 && energy[1] > 0.1, "{energy:?}");
        assert!(energy[2..].iter().all(|&e| e == 0.0), "{energy:?}");
    }

    /// Whatever the matrix says, a loop cannot run away: a dense routing is normalized to
    /// rows summing to 1, and the feedbacks are bounded as a pair.
    #[test]
    fn a_dense_routing_at_full_feedback_stays_bounded() {
        let b = bus(4);
        let layout = DelayLayout::builder(b, MaxDelay::of(Seconds::new(0.1)))
            .routing(
                FeedbackRouting::builder(b, &[Gain::UNITY; 16])
                    .normalized()
                    .build()
                    .unwrap(),
            )
            .build()
            .unwrap();
        let node =
            DelayNode::<f32>::from(DelayConfig::new(layout).controls(controls(0.002, 0.99, 0.99)));
        let out = frames_of(node, &impulses(4, 8_001, &[0, 1, 2, 3]), &[]);
        let peak = out
            .iter()
            .flat_map(|c| &c[1..])
            .fold(0.0f32, |p, s| p.max(s.abs()));
        assert!(
            peak.is_finite() && peak < 4.0,
            "the loop ran away: peak {peak}"
        );
    }

    /// A time past the longest the line holds reads as the longest, exactly: a cell at 5 s
    /// on a line of 100 ms at 44.1 kHz is heard at the line's 4410 frames.
    #[test]
    fn a_time_past_the_line_is_the_longest() {
        let rate = SampleRate::SR_44K1;
        let node = DelayNode::<f32>::from(
            DelayConfig::new(DelayLayout::new(
                ChannelTopology::MONO,
                MaxDelay::of(Seconds::new(0.1)),
            ))
            .controls(controls(5.0, 0.0, 0.0)),
        );
        let mut node = prepared(node, rate, 4_800);
        let x = impulses(1, 4_800, &[0]);
        let out = drive(&mut node, rate, Planes::new(&[&x[0]]).unwrap(), &[]);
        assert_eq!(out[0].iter().position(|&s| s != 0.0), Some(4_410));
    }

    /// A re-prepare empties the lines: the delays in frames were the old rate's, so the
    /// echoes still in flight are gone.
    #[test]
    fn a_re_prepare_empties_the_lines() {
        let mut node =
            prepared(
                DelayNode::<f32>::from(
                    DelayConfig::new(DelayLayout::new(ChannelTopology::MONO, MAX))
                        .controls(controls(frames(50.0), 0.9, 0.0)),
                ),
                RATE,
                64,
            );
        let x = impulses(1, 64, &[0]);
        drive(&mut node, RATE, Planes::new(&[&x[0]]).unwrap(), &[]);
        node = prepared(node, RATE, 64);
        let silence = [0.0f32; 64];
        let out = drive(&mut node, RATE, Planes::new(&[&silence]).unwrap(), &[]);
        assert!(out[0].iter().all(|&s| s == 0.0));
    }

    /// A control the graph drives and the kernel does not read per frame (the
    /// cross-feedback) is sampled on the stream's 16-frame grid, not at the block's last
    /// frame, so what is heard does not depend on how the stream is cut into blocks; and
    /// the control signal is heard, since the cell it overrides is zero.
    #[test]
    fn a_driven_slow_control_is_sampled_on_the_grid_whatever_the_blocks() {
        let len = 4_096;
        let signal: Vec<f32> = (0..len).map(|n| 0.5 * n as f32 / len as f32).collect();
        let x: Vec<f32> = (0..len)
            .map(|n| ((n * 7 + 3) % 100) as f32 / 50.0 - 1.0)
            .collect();
        let render = |block: usize, driven: bool| -> Vec<f32> {
            let mut node = prepared(
                DelayNode::<f32>::from(
                    DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                        .controls(controls(frames(100.0), 0.3, 0.0)),
                ),
                RATE,
                1_024,
            );
            let mut out = Vec::new();
            for (n, chunk) in x.chunks(block).enumerate() {
                let at = n * block;
                let l = &signal[at..at + chunk.len()];
                let params = [None, None, driven.then_some(l)];
                out.extend(
                    drive(
                        &mut node,
                        RATE,
                        Planes::new(&[chunk, chunk]).unwrap(),
                        &params,
                    )
                    .remove(0),
                );
            }
            out
        };
        let whole = render(1_024, true);
        assert_ne!(whole, render(1_024, false), "the signal is heard");
        for block in [1, 16, 64, 128] {
            assert_eq!(render(block, true), whole, "blocks of {block}");
        }
    }

    /// The control signal constants are the fast rows of the control set, in order: reordering its
    /// rows moves a control signal and fails here.
    #[test]
    fn the_signal_constants_are_the_fast_rows_of_the_control_set() {
        use crate::{ControlRead, ControlSet};
        use tutti_units::UnitAddr;
        let set = DelaySet;
        let fast: Vec<UnitAddr> = (0..set.addrs().len())
            .filter(|&k| set.control(k).read == ControlRead::Fast)
            .map(|k| set.addrs()[k])
            .collect();
        assert_eq!(fast.len(), 2);
        assert_eq!(
            fast[DelaySet::TIME_SIGNAL],
            UnitAddr::first(UnitParam::DelayTime)
        );
        assert_eq!(
            fast[DelaySet::FEEDBACK_SIGNAL],
            UnitAddr::first(UnitParam::Feedback)
        );
    }

    /// A reset empties the lines and restarts the grid: the same stream rendered after a
    /// reset, at a frame that is not a grid point, is the fresh node's bit for bit, with the
    /// feedback ringing and the cross-feedback ramp in flight.
    #[test]
    fn a_reset_node_renders_what_a_fresh_one_does() {
        let x: Vec<f32> = (0..400)
            .map(|n| ((n * 13 + 5) % 100) as f32 / 50.0 - 1.0)
            .collect();
        let make = || {
            prepared(
                DelayNode::<f32>::from(
                    DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                        .controls(controls(frames(20.0), 0.7, 0.4)),
                ),
                RATE,
                64,
            )
        };
        let blocks = |node: &mut DelayNode<f32>, from: usize| -> Vec<Vec<f32>> {
            let mut out = vec![Vec::new(), Vec::new()];
            for chunk in x[from..].chunks(37) {
                for (o, y) in out.iter_mut().zip(drive(
                    node,
                    RATE,
                    Planes::new(&[chunk, chunk]).unwrap(),
                    &[],
                )) {
                    o.extend(y);
                }
            }
            out
        };
        let mut used = make();
        blocks(&mut used, 100);
        used.reset();
        assert_eq!(blocks(&mut used, 0), blocks(&mut make(), 0));
    }

    /// A feedback written after a reset lands whole, as a fresh node's first design does: a
    /// one-frame delay of a constant `1` is `y[n] = x[n - 1] + f y[n - 1]`, so at feedback
    /// `0.5` from frame 0 it reads `0, 1, 1.5, 1.75, ...` (`2 - 2^(1 - n)` for `n >= 1`),
    /// where a ramp from 0 would not.
    #[test]
    fn a_feedback_written_after_a_reset_lands_whole() {
        let mut node =
            prepared(
                DelayNode::<f32>::from(
                    DelayConfig::new(DelayLayout::new(ChannelTopology::MONO, MAX))
                        .controls(controls(frames(1.0), 0.0, 0.0)),
                ),
                RATE,
                64,
            );
        let set = node.param_set();
        let x = vec![1.0f32; 32];
        drive(&mut node, RATE, Planes::new(&[&x]).unwrap(), &[]);
        node.reset();
        assert_eq!(set.set(UnitParam::Feedback, 0.5), Ok(()));
        let out = drive(&mut node, RATE, Planes::new(&[&x]).unwrap(), &[]).remove(0);
        assert_eq!(out[0], 0.0);
        for (n, &y) in out.iter().enumerate().skip(1) {
            let want = 2.0 - 2.0f64.powi(1 - n as i32);
            assert!((f64::from(y) - want).abs() < 1e-6, "frame {n}: {y}");
        }
    }

    /// A cell that moves **between** grid points starts at the next grid point: the
    /// cross-feedback written 13 frames past frame 1024 renders the same as the write at
    /// frame 1040, and differently from the write at 1056.
    #[test]
    fn a_move_between_grid_points_starts_at_the_next_one() {
        let len = 2_048;
        let x: Vec<f32> = (0..len)
            .map(|n| ((n * 13 + 5) % 100) as f32 / 50.0 - 1.0)
            .collect();
        let render = |at: usize| -> Vec<f32> {
            let node = DelayNode::<f32>::from(
                DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                    .controls(controls(frames(10.0), 0.3, 0.0)),
            );
            let set = node.param_set();
            let mut node = prepared(node, RATE, 2_048);
            let mut out = Vec::new();
            for (chunk, from) in [(&x[..at], 0), (&x[at..], at)] {
                if from == at {
                    assert_eq!(set.set(UnitParam::CrossFeedback, 0.6), Ok(()));
                }
                out.extend(
                    drive(&mut node, RATE, Planes::new(&[chunk, chunk]).unwrap(), &[]).remove(0),
                );
            }
            out
        };
        let at_the_point = render(1_040);
        assert_eq!(render(1_037), at_the_point);
        assert_ne!(render(1_056), at_the_point);
    }

    /// `node` over one block of `x` on every channel, and the tail it reports.
    fn reported(node: &mut DelayNode<f32>, x: &[f32], params: &[Option<&[f32]>]) -> Option<Tail> {
        use tutti_graph_node::{Env, PlayClock, TransportChanges, TransportPosition};
        use tutti_units::Frame;

        let env = Env {
            frame: Frame::new(0),
            sample_rate: RATE,
            block_len: Samples::new(x.len()),
            transport: TransportPosition::default(),
            changes: TransportChanges::NONE,
            play: PlayClock::ZERO,
        };
        tutti_node_contract::drive_input(node, &env, Planes::new(&[x, x]).unwrap(), params, &[])
            .reported_tail
    }

    /// The delay's ceiling is the line at the greatest stable feedback, past what a graph takes
    /// as a finite tail at this length of line, so it is unbounded; unprepared it is unknown.
    /// The node reports what rings at its controls (a stereo pair of 10 frames, feedback 0.5 and
    /// cross-feedback 0.3: loop gain 0.8, `ceil(ln 1e-3 / ln 0.8) = 31` trips, 32 periods of
    /// 12 frames), and the contract's honest-tail check passes at it.
    #[test]
    fn the_node_reports_the_loops_tail_under_an_unbounded_ceiling() {
        let live =
            DelayNode::<f32>::from(
                DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                    .controls(controls(frames(10.0), 0.5, 0.3)),
            );
        assert_eq!(live.shape().tail, Tail::Unknown, "until it is prepared");
        let mut node = prepared(live, RATE, 64);
        assert_eq!(node.shape().tail, Tail::Unbounded);
        let trips = (1e-3f64.ln() / 0.8f64.ln()).ceil() as usize;
        let want = (1 + trips) * (10 + 2);
        let Some(Tail::Finite(got)) = reported(&mut node, &click(64), &[]) else {
            panic!("a finite reported tail")
        };
        assert!(got.get().abs_diff(want) <= 1, "{got:?}, wanted {want}");
        assert_declared_tail(&mut node, RATE);
    }

    /// The node over a stereo pair at `controls`, prepared at [`RATE`].
    fn node_at(controls: DelayControls) -> DelayNode<f32> {
        prepared(
            DelayNode::<f32>::from(
                DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX)).controls(controls),
            ),
            RATE,
            64,
        )
    }

    /// A feedback a signal drives may take any value after the block, so the block reports what
    /// the loop rings at the stable bound (its stated longest feedback) with the other controls
    /// as the cells hold them, whatever the signal's value: the figure of the same node with that
    /// feedback in its cell, finite for a delay of 10 frames, and past the cell alone at no
    /// feedback, the one echo of a stereo pair of 10 frames (12 frames).
    #[test]
    fn a_driven_feedback_reports_the_figure_at_the_stable_bound() {
        let driven = vec![0.1f32; 64];
        let Some(Tail::Finite(at_bound)) = reported(
            &mut node_at(controls(frames(10.0), 0.99, 0.0)),
            &click(64),
            &[],
        ) else {
            panic!("a finite figure at the stable bound")
        };
        let mut node = node_at(controls(frames(10.0), 0.0, 0.0));
        assert_eq!(
            reported(&mut node, &click(64), &[None, Some(&driven)]),
            Some(Tail::Finite(at_bound))
        );
        let Some(Tail::Finite(cell)) = reported(
            &mut node_at(controls(frames(10.0), 0.0, 0.0)),
            &click(64),
            &[],
        ) else {
            panic!("a finite reported tail")
        };
        assert!(cell.get().abs_diff(12) <= 1, "the cell alone: {cell:?}");
        assert!(at_bound > cell);
    }

    /// The sync is the last row: a cell of 1 selects the second step, and a lane driving it
    /// reports the Synced tail (the longest line), never the Free one the cell holds.
    #[test]
    fn a_driven_sync_reports_the_synced_tail_and_the_row_is_last() {
        use crate::{ControlSet as _, Ring};
        let set = DelaySet;
        assert_eq!(set.addrs().len(), 4);
        assert_eq!(
            set.addrs()[3],
            tutti_units::UnitAddr::first(UnitParam::Sync)
        );
        let mut raw = [0.0; 4];
        set.flatten(&DelayControls::DEFAULT, &mut raw);
        raw[3] = 1.0;
        assert_eq!(set.assemble(&raw).sync, DelaySync::Synced);
        assert_eq!(set.control(3).ring, Ring::LongestAt(1.0));

        let tail = |controls: DelayControls, params: &[Option<&[f32]>]| {
            let Some(Tail::Finite(n)) = reported(&mut node_at(controls), &click(64), params) else {
                panic!("a finite figure at a feedback of 0.5")
            };
            n
        };
        let free = controls(frames(10.0), 0.5, 0.0);
        let synced = tail(
            DelayControls {
                sync: DelaySync::Synced,
                ..free
            },
            &[],
        );
        assert!(synced > tail(free, &[]));
        let lane = vec![0.0f32; 64];
        assert_eq!(tail(free, &[None, None, None, Some(&lane)]), synced);
    }

    /// A time a signal drives may take any value after the block, so the block reports what the
    /// loop rings at the longest line (the time's stated longest value, which the line clamps
    /// to its own length) with the feedback as the cell holds it: the figure of the same node
    /// with the longest time in its cell, finite at a feedback of 0.5, past the figure of the
    /// short time in the cell.
    #[test]
    fn a_driven_time_reports_the_figure_at_the_longest_line() {
        let driven = vec![frames(5.0) as f32; 64];
        let figure = |time: f64| {
            let Some(Tail::Finite(n)) =
                reported(&mut node_at(controls(time, 0.5, 0.0)), &click(64), &[])
            else {
                panic!("a finite figure at a feedback of 0.5")
            };
            n
        };
        let longest = figure(MaxDelay::CAP.get());
        let mut node = node_at(controls(frames(10.0), 0.5, 0.0));
        assert_eq!(
            reported(&mut node, &click(64), &[Some(&driven)]),
            Some(Tail::Finite(longest))
        );
        assert!(longest > figure(frames(10.0)));
    }

    /// The time, the feedback and the cross-feedback never ring shorter as they move to their
    /// stated longest values (the longest line and the stable bound), whatever the other two are.
    #[test]
    fn the_tail_is_longest_at_the_stated_time_and_feedbacks() {
        use tutti_buffers::MaxBlock;
        let set = DelaySet;
        let mut kernel = DelayKernel::<f64>::new(DelayLayout::new(ChannelTopology::STEREO, MAX));
        kernel.prepare(RATE, MaxBlock::of(Samples::new(64)));
        crate::test_support::assert_tail_longest_at_stated(
            &mut kernel,
            &set,
            &[
                (0.0, MaxDelay::CAP.get()),
                (0.0, 0.99),
                (0.0, 0.99),
                (0.0, 1.0),
            ],
        );
    }

    /// A feedback at the stable bound on half a second of delay rings past what a graph takes
    /// as a finite tail (688 trips of 0.5 s), so the node reports it unbounded and never parks.
    #[test]
    fn a_stable_bound_feedback_reports_an_unbounded_tail() {
        let mut node = prepared(
            DelayNode::<f32>::from(
                DelayConfig::new(DelayLayout::new(ChannelTopology::STEREO, MAX))
                    .controls(controls(frames(512.0), 0.99, 0.0)),
            ),
            RATE,
            64,
        );
        assert_eq!(reported(&mut node, &click(64), &[]), Some(Tail::Unbounded));
    }

    /// `node` over one block of `x` under a playing transport at `bpm`.
    fn block_at(node: &mut DelayNode<f32>, bpm: f64, playing: bool, x: &[f32]) -> Vec<f32> {
        use tutti_graph_node::{Env, PlayClock, TransportChanges, TransportPosition};
        use tutti_units::{Beat, Frame};

        let env = Env {
            frame: Frame::new(0),
            sample_rate: RATE,
            block_len: Samples::new(x.len()),
            transport: TransportPosition::new(playing, Bpm::of(bpm), Beat::new(0.0), None),
            changes: TransportChanges::NONE,
            play: PlayClock::ZERO,
        };
        tutti_node_contract::drive_input(node, &env, Planes::new(&[x]).unwrap(), &[], &[])
            .audio
            .remove(0)
    }

    /// An impulse on frame 0 of `len` frames.
    fn click(len: usize) -> Vec<f32> {
        let mut x = vec![0.0f32; len];
        x[0] = 1.0;
        x
    }

    /// A synced delay under a transport is delayed by its note at the transport's tempo, on the
    /// first block: `beats * 60 / bpm` seconds, which at 1024 frames a second is a whole number
    /// of frames here. A quarter at 120 bpm is 0.5 s (512 frames), a dotted quarter at 60 bpm
    /// 1.5 s (1536), and the same quarter under a stopped transport at 120 bpm is the same 512.
    #[test]
    fn a_synced_delay_echoes_at_its_notes_time_at_the_transports_tempo() {
        use tutti_dsp::NoteTimes;
        use tutti_music::{NoteDuration, NoteValue};

        let cases = [
            (NoteDuration::QUARTER, true, 120.0, 512),
            (
                NoteDuration::new(NoteValue::QUARTER).dotted(),
                true,
                60.0,
                1536,
            ),
            (NoteDuration::QUARTER, false, 120.0, 512),
        ];
        for (note, playing, bpm, echo) in cases {
            let layout =
                DelayLayout::builder(ChannelTopology::MONO, MaxDelay::of(Seconds::new(4.0)))
                    .notes(NoteTimes::all(note))
                    .build()
                    .unwrap();
            let config = DelayConfig::new(layout).controls(DelayControls {
                sync: DelaySync::Synced,
                ..DelayControls::DEFAULT
            });
            let mut node = prepared(DelayNode::<f32>::from(config), RATE, 2048);
            let y = block_at(&mut node, bpm, playing, &click(2048));
            for (i, &v) in y.iter().enumerate() {
                assert_eq!(v, f32::from(i == echo), "{note:?} at {bpm} bpm, frame {i}");
            }
        }
    }

    /// The step of `sync`, the value of the node's sync param.
    fn step(sync: DelaySync) -> f64 {
        f64::from(sync as u8)
    }

    /// The sync step is read by the running node: a delay at 0.25 s (256 frames) echoes there
    /// while free; after the step is written as synced its time moves to its quarter note at
    /// 120 bpm (512 frames) at 1/8 frame a frame, which takes 2048 frames, and an impulse after
    /// that echoes at 512. Stored back to free, it returns to the 256 the time control kept.
    #[test]
    fn a_running_delay_follows_its_sync_step_and_keeps_the_time_it_was_not_using() {
        let layout = DelayLayout::new(ChannelTopology::MONO, MaxDelay::of(Seconds::new(4.0)));
        let config = DelayConfig::new(layout).controls(controls(frames(256.0), 0.0, 0.0));
        let mut node = prepared(DelayNode::<f32>::from(config), RATE, 4096);
        let sync = tutti_graph_node::ParamNode::<f32>::param_set(&node);
        let echo_of = |node: &mut DelayNode<f32>| -> Vec<usize> {
            block_at(node, 120.0, true, &click(2048))
                .iter()
                .enumerate()
                .filter(|(_, v)| **v != 0.0)
                .map(|(i, _)| i)
                .collect()
        };
        assert_eq!(echo_of(&mut node), [256]);
        for (word, echo) in [(DelaySync::Synced, 512), (DelaySync::Free, 256)] {
            assert_eq!(sync.set(UnitParam::Sync, step(word)), Ok(()));
            // The move: 256 frames of delay at 1/8 a frame, with room.
            block_at(&mut node, 120.0, true, &[0.0; 4096]);
            assert_eq!(echo_of(&mut node), [echo], "after a switch to {word:?}");
        }
    }

    /// A fork holds a sync step of its own, at the value at the fork: a write on the node's
    /// param after the fork does not reach it, and a clone shares the node's.
    #[test]
    fn a_fork_holds_its_own_sync_step_and_a_clone_shares_it() {
        let layout = DelayLayout::new(ChannelTopology::MONO, MAX);
        let node = DelayNode::<f32>::from(DelayConfig::new(layout).controls(DelayControls {
            sync: DelaySync::Synced,
            ..DelayControls::DEFAULT
        }));
        let (fork, clone) = (node.fork_fresh(), node.clone());
        let read = |node: &DelayNode<f32>| node.param_set().get(UnitParam::Sync);
        assert_eq!(
            node.param_set().set(UnitParam::Sync, step(DelaySync::Free)),
            Ok(())
        );
        assert_eq!(read(&fork), Some(step(DelaySync::Synced)));
        assert_eq!(read(&clone), Some(step(DelaySync::Free)));
    }
}
