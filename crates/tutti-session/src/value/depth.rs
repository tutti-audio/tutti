//! [`DepthTarget`]: how deep a modulation route moves its target.

use tutti_rt::Param;
use tutti_units::Bipolar;

use super::error::SetRefusal;
use super::slot::{DepthKey, Slot, SlotCell, SlotId, keyed_slot_target};
use super::state::Params;
use super::target::{Modulatable, ScalarTarget, Target, TargetId, sealed, target_builders};

/// A route's depth: the [`Slot`] of its [`DepthTarget`], over the cell the
/// route's lane reads.
pub(crate) struct DepthSlot(pub(crate) Param<Bipolar>);

impl Slot<Bipolar> for DepthSlot {
    fn load(&self) -> Bipolar {
        self.0.load()
    }

    fn check(&self, _: &Bipolar) -> Result<(), SetRefusal> {
        Ok(())
    }

    fn store(&self, value: &Bipolar) {
        self.0.store(*value);
    }
}

keyed_slot_target!(
    /// The depth of the route from a source into an end, a fraction of the
    /// end's range (negative inverts), as
    /// [`Session::depth_of`](crate::Session::depth_of) names it.
    ///
    /// The route's lane reads the depth from a cell at every evaluation, so a
    /// write lands at once: the lane's program is not republished, nothing is
    /// recompiled, and no phase resets. A call that names a route no patch
    /// declares (never declared, or left out of the last patch) fails with
    /// `NoSuchTarget`.
    DepthTarget,
    Bipolar,
    DepthKey,
    RouteDepth
);

impl Modulatable for DepthTarget {}
impl ScalarTarget for DepthTarget {
    type Unit = Bipolar;
}
