//! Sound that goes back to an earlier point.

use tutti_graph::{ChannelMap, Samples};

use crate::key::{Key, NodeId};
use crate::patch::{
    BuiltNode, NoControls, NodeContext, Patch, PlanError, PlannedNode, RunningNode,
};
use crate::sample::SessionSample;

/// How a [`feedback`] loop is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct FeedbackConfig {
    /// The channels of the sound in the loop.
    pub channels: ChannelMap,
    /// How long the sound takes to come back, or `None` for the shortest time: the longest
    /// [block](crate::SessionBuilder::max_block) of the session.
    ///
    /// A round takes longer if a node in the circle has latency, or one whose sound is mixed into
    /// the circle: its latency is added.
    pub delay: Option<Samples>,
}

impl FeedbackConfig {
    /// Creates the configuration of a loop with the shortest delay.
    #[must_use]
    pub const fn new(channels: ChannelMap) -> Self {
        Self {
            channels,
            delay: None,
        }
    }

    /// Sets how long the sound takes to come back.
    ///
    /// A patch is refused if this is shorter than the longest
    /// [block](crate::SessionBuilder::max_block) of the session.
    #[must_use]
    pub const fn delay(mut self, delay: Samples) -> Self {
        self.delay = Some(delay);
        self
    }
}

/// Makes a patch with one node that lets sound go in a circle.
///
/// Its one audio output plays what its one audio input got a [delay](FeedbackConfig::delay) ago.
/// Wires can form a circle through this node. Any other circle is refused with
/// [`PatchError::Circle`](crate::PatchError::Circle).
///
/// Turn the sound down somewhere in the circle, as the example does. If it comes back as loud as it
/// was, it never ends, and louder it grows without a limit.
///
/// Another `config` makes a new loop, which starts silent.
///
/// For a plain echo, a delay such as those of `tutti-nodes-delay` is simpler, as it has its
/// feedback inside.
///
/// # Errors
///
/// The patch is refused with [`PatchError::Prepare`](crate::PatchError::Prepare) if the delay is
/// shorter than the longest block.
///
/// # Examples
///
/// An echo that gets darker each time, because its repeats go through a filter:
///
/// ```
/// use tutti_nodes_filter::{Response, Svf, SvfControls};
/// use tutti_nodes_gain::{Gain, GainControls};
/// # use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
/// use tutti_session::tutti_graph::{ChannelMap, Samples};
/// use tutti_session::{FeedbackConfig, Key, NoControls, Session, Speakers, feedback, node, wire};
/// # use tutti_units::{Amplitude, Db, Hz, Q};
///
/// # const TONE: Key<OscillatorControls> = Key::new(1);
/// const ECHO: Key<NoControls> = Key::new(2);
/// const DARKER: Key<SvfControls> = Key::new(3);
/// const QUIETER: Key<GainControls> = Key::new(4);
///
/// # let (session, _offline) = Session::builder().offline()?;
/// # let tone = node(TONE, OscillatorWave::Sine, |wave| {
/// #     Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
/// # });
/// let mono = ChannelMap::MONO;
/// session.patch((
///     tone,
///     // A quarter of a second.
///     feedback(ECHO, FeedbackConfig::new(mono).delay(Samples::new(12_000))),
///     node(DARKER, mono, |channels| {
///         Svf::new(*channels, Response::LowPass, Hz::new(2_000.0), Q::BUTTERWORTH)
///     }),
///     node(QUIETER, mono, |channels| Gain::new(*channels, Db::new(-6.0))),
///     [wire(TONE, Speakers), wire(TONE, ECHO)],
///     // The circle.
///     [wire(ECHO, DARKER), wire(DARKER, QUIETER), wire(QUIETER, ECHO)],
///     wire(QUIETER, Speakers),
/// ))?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn feedback<Id: NodeId, F: SessionSample>(
    key: Key<NoControls, Id>,
    config: FeedbackConfig,
) -> Patch<Id, F> {
    let plan = |config: &FeedbackConfig, _: Option<RunningNode<'_>>, context: &NodeContext| {
        let shortest_delay = context.config.max_block().samples();
        let delay = config.delay.unwrap_or(shortest_delay);
        let ends = tutti_nodes_feedback::feedback(config.channels, delay);
        let (send, back) = ends.map_err(PlanError::Feedback)?;
        let built = BuiltNode::with_two_parts(send, back, NoControls);
        Ok(PlannedNode::New(built))
    };
    Patch::with_node(key.id().clone(), config, plan)
}
