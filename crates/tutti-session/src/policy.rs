//! [`Policy`]: a setting a session holds, and [`OutputPolicy`], where the mix
//! lands; and the output stage's targets ([`OutputTargets`], [`DimTargets`]),
//! the gain, mute and solo of each device output and the dim.
//!
//! The settings are targets of [`Session::set`] and [`Session::get`], named by
//! [`Session::policy`]; a write is checked when it is set, staged, and applied
//! by the next [`Session::update`] (in [`Phase::Commit`](crate::Phase::Commit),
//! before the commit), live, with no restart.

use std::sync::Arc;

use tutti_buffers::FoldLevels;
use tutti_buffers::{
    ChannelIndex, ChannelLayout, ChannelSet, ChannelTopology, Float, MAX_CHANNELS,
};
use tutti_engine::{GainCell, OutputControl, OutputMap, Routing, RoutingError};
use tutti_graph_node::LiveWriter;
use tutti_rt::Mutex;
use tutti_units::{Amplitude, GainRefused};

use crate::value::{
    Cell, DimEngagedKind, DimGainKind, OutputGainKind, OutputMuteKind, OutputSoloKind, SetRefusal,
    Slot, SlotCell, SlotId, SlotTarget, Target, ValueTable,
};
use crate::{Clock, Session};

/// A session setting, written and read as a target: `session.policy::<P>()`.
pub trait Policy: Clone + PartialEq + Send + Sync + 'static {
    /// The target of the setting.
    type Target: Target<Value = Self>;

    /// The setting's target.
    fn target() -> Self::Target;
}

/// Where the mix lands: the format the main output is heard in and the main output's channels to
/// the device's. Each device output's gain, mute and solo and the dim are targets
/// of their own ([`Session::output`], [`Session::dim`]).
///
/// The main output, a bounce and a tap are never changed by it: they read the main output.
/// What is heard is the device, and the heard tap
/// ([`Session::open_heard_tap`]).
///
/// The default routes the main output to the device by speaker, as a session with no
/// policy does.
///
/// ```
/// use tutti_engine::OutputMap;
/// use tutti_session::OutputPolicy;
/// use tutti_buffers::Bed;
///
/// // Hear a 5.1 mix as stereo, on outputs 3 and 4 of the interface.
/// let policy = OutputPolicy {
///     monitor: Some(Bed::Stereo.topology()),
///     map: OutputMap::channels([2, 3]).unwrap(),
///     ..OutputPolicy::default()
/// };
/// assert_eq!(policy.routing().monitor, Some(Bed::Stereo.topology()));
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OutputPolicy {
    /// The device channel each heard channel goes to; the identity (by
    /// speaker) by default.
    pub map: OutputMap,
    /// The format the main output is heard in (a 7.1.4 mix checked as 5.1, stereo or
    /// mono); `None` is the main output's own.
    pub monitor: Option<ChannelTopology>,
    /// The downmix levels of the fold into [`monitor`](Self::monitor), and of
    /// that fold alone: with no monitor the main output reaches the device by speaker
    /// at the default levels (BS.775), whatever these say.
    pub levels: FoldLevels,
}

impl OutputPolicy {
    /// The routing this policy asks of the engine's folds.
    #[must_use]
    pub fn routing(&self) -> Routing {
        Routing {
            monitor: self.monitor,
            map: self.map.clone(),
            levels: self.levels,
        }
    }
}

/// Why an [`OutputPolicy`] was refused when it was set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum OutputPolicyError {
    /// The routing has no place on the main output and the device: the monitor fold,
    /// the map's width or outputs.
    #[error(transparent)]
    Routing(#[from] RoutingError),
}

impl Policy for OutputPolicy {
    type Target = crate::SlotTarget<crate::OutputPolicyKind>;

    fn target() -> crate::SlotTarget<crate::OutputPolicyKind> {
        crate::SlotTarget::new(())
    }
}

/// The output device of `width` channels as the engine takes it: `stated` when
/// the host knows its wiring ([`Placement::Stated`](tutti_buffers::Placement::Stated)),
/// else the engine's order for the width
/// ([`Placement::Default`](tutti_buffers::Placement::Default)).
///
/// # Errors
///
/// [`BufferError::WidthMismatch`](tutti_buffers::BufferError::WidthMismatch)
/// (as a [`FoldError`](tutti_buffers::FoldError)) when `stated` is not `width`
/// channels wide.
pub(crate) fn device_placement(
    width: ChannelLayout,
    stated: Option<ChannelTopology>,
) -> Result<tutti_engine::OutputPlacement, tutti_buffers::FoldError> {
    match stated {
        Some(topology) if topology.width() != width => {
            Err(tutti_buffers::BufferError::WidthMismatch {
                src: topology.width(),
                dst: width,
            }
            .into())
        }
        Some(topology) => Ok(tutti_engine::OutputPlacement::stated(ChannelSet::from(
            topology,
        ))),
        None => Ok(tutti_engine::OutputPlacement::default_for(width)),
    }
}

/// What the device and the main output are, as the graph last placed them: what an
/// [`OutputPolicy`] is checked against. The graph publishes it at each
/// change; it is `None` with no engine.
#[derive(Clone, Debug)]
pub(crate) struct OutputFacts {
    /// The device's channels, as a fold places them.
    pub device: ChannelSet,
    /// The main output the next commit renders.
    pub main_output: ChannelTopology,
}

/// [`OutputFacts`] behind a lock the value lock does not cover: the graph
/// writes it, a policy write reads it.
pub(crate) type FactsCell = Arc<Mutex<Option<OutputFacts>>>;

/// The cell of the session's output policy, checking against `facts`.
pub(crate) fn output_cell(facts: FactsCell) -> Arc<Cell<OutputPolicy>> {
    Cell::new(OutputPolicy::default(), move |policy| {
        let facts = facts.lock();
        let facts = facts
            .as_ref()
            .expect("the engine published the output facts before the session was built");
        // A level that is not a gain is refused even where no monitor uses it.
        policy
            .levels
            .check()
            .map_err(RoutingError::Fold)
            .map_err(OutputPolicyError::from)?;
        // A check over the routing's shape against the main output and the device, not a
        // render: whether it has a place does not depend on the sample format.
        policy
            .routing()
            .fold::<f32>(&facts.main_output, &facts.device)
            .map_err(OutputPolicyError::from)?;
        Ok::<(), SetRefusal>(())
    })
}

/// The session's refusal for the engine's: each cause keeps its own variant.
/// A function, not a `From`: an app never holds the engine's cell, so its
/// refusal is no part of the session's public conversions.
fn gain_refusal(refused: GainRefused) -> SetRefusal {
    match refused {
        GainRefused::NotFinite => SetRefusal::NotFinite,
        GainRefused::OutOfRange => SetRefusal::OutOfRange,
    }
}

/// A cell of the output stage as a slot: the value the stage reads, checked
/// against the device's width where it names an output.
pub(crate) struct Level<C> {
    cell: C,
    /// The output the cell is of; `None` for the dim's.
    output: Option<ChannelIndex>,
    facts: FactsCell,
}

impl<C> Level<C> {
    /// Whether the device has the cell's output.
    fn placed(&self) -> Result<(), SetRefusal> {
        let Some(output) = self.output else {
            return Ok(());
        };
        let facts = self.facts.lock();
        let device = facts
            .as_ref()
            .expect("the engine published the output facts before the session was built")
            .device
            .width();
        match device.index(output.get()) {
            Some(_) => Ok(()),
            None => Err(SetRefusal::OutputPast { output, device }),
        }
    }
}

impl Slot<Amplitude> for Level<GainCell> {
    fn load(&self) -> Amplitude {
        self.cell.get()
    }

    fn check(&self, gain: &Amplitude) -> Result<(), SetRefusal> {
        GainCell::check(*gain).map_err(gain_refusal)?;
        self.placed()
    }

    fn store(&self, gain: &Amplitude) {
        self.cell.set(*gain).expect("`check` accepted the gain");
    }
}

impl Slot<bool> for Level<LiveWriter<bool>> {
    fn load(&self) -> bool {
        self.cell.get()
    }

    fn check(&self, _: &bool) -> Result<(), SetRefusal> {
        self.placed()
    }

    fn store(&self, on: &bool) {
        self.cell.set(*on);
    }
}

/// Registers the output stage's cells in `table`, once, as the session is
/// built: a gain, mute and solo per output the engine can render, and the dim.
pub(crate) fn provide_levels<F: Float>(table: &ValueTable, control: &OutputControl<F>) {
    fn level<C: Clone>(
        cell: Option<&C>,
        output: Option<ChannelIndex>,
        facts: &FactsCell,
    ) -> Arc<Level<C>> {
        Arc::new(Level {
            cell: cell.expect("the engine has a cell for the output").clone(),
            output,
            facts: Arc::clone(facts),
        })
    }
    let facts = table.output_facts();
    for output in (0..MAX_CHANNELS).filter_map(ChannelIndex::new) {
        let at = Some(output);
        table.provide(
            SlotId::OutputGain(output),
            level(control.gain(output), at, &facts) as SlotCell<Amplitude>,
        );
        table.provide(
            SlotId::OutputMute(output),
            level(control.mute(output), at, &facts) as SlotCell<bool>,
        );
        table.provide(
            SlotId::OutputSolo(output),
            level(control.solo(output), at, &facts) as SlotCell<bool>,
        );
    }
    table.provide(
        SlotId::DimGain,
        level(Some(control.dim_gain()), None, &facts) as SlotCell<Amplitude>,
    );
    table.provide(
        SlotId::DimEngaged,
        level(Some(control.dim_engaged()), None, &facts) as SlotCell<bool>,
    );
}

/// The targets of one device output's strip: `session.output(channel)`.
///
/// A strip's writes land at the call, each on its own, and the callback reads
/// them once per block: a batch `session.set((..))` is accepted whole, but its
/// stores can be heard a block apart, inside the declick ramp. A strip is
/// not saved with the project: it is the setup of a place, as the
/// [`OutputPolicy`] is. A cell past a narrower new device keeps its value and
/// is not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputTargets(ChannelIndex);

impl OutputTargets {
    /// The output's gain.
    #[must_use]
    pub const fn gain(self) -> SlotTarget<OutputGainKind> {
        SlotTarget::new(self.0)
    }

    /// Whether the output is muted: silent, whatever else is set.
    #[must_use]
    pub const fn mute(self) -> SlotTarget<OutputMuteKind> {
        SlotTarget::new(self.0)
    }

    /// Whether the output is soloed: while any output of the device is, only
    /// the soloed ones are heard.
    #[must_use]
    pub const fn solo(self) -> SlotTarget<OutputSoloKind> {
        SlotTarget::new(self.0)
    }
}

/// The dim's targets: `session.dim()`. Landing as for [`OutputTargets`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DimTargets(());

impl DimTargets {
    /// The gain every heard output is scaled by while the dim is engaged.
    #[must_use]
    pub const fn gain(self) -> SlotTarget<DimGainKind> {
        SlotTarget::new(())
    }

    /// Whether the dim is engaged.
    #[must_use]
    pub const fn engaged(self) -> SlotTarget<DimEngagedKind> {
        SlotTarget::new(())
    }
}

impl<K: crate::AppKey, C: Clock> Session<K, C> {
    /// The targets of device output `channel`'s strip: its gain, mute and solo.
    /// A write is refused when the device has no such output.
    #[must_use]
    pub const fn output(&self, channel: ChannelIndex) -> OutputTargets {
        OutputTargets(channel)
    }

    /// The dim's targets: its gain and whether it is engaged.
    #[must_use]
    pub const fn dim(&self) -> DimTargets {
        DimTargets(())
    }

    /// The setting `P`, as a target: `session.set(session.policy::<OutputPolicy>().to(p))`.
    #[must_use]
    pub fn policy<P: Policy>(&self) -> P::Target {
        P::target()
    }

    /// Applies a staged policy to the engine, in [`Phase::Commit`](crate::Phase::Commit).
    pub(crate) fn apply_output_policy(
        &mut self,
        out: &mut Vec<crate::SessionEvent<tutti_graph_node::NodeKey>>,
    ) {
        let Some(policy) = self.output.policy.take_staged() else {
            return;
        };
        if let Some(control) = self.graph.output_control()
            && let Err(refused) = control.set_routing(policy.routing())
        {
            out.push(crate::SessionEvent::OutputRoutingRefused(refused));
        }
    }
}
