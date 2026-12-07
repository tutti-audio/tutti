//! [`DepthKind`]: how deep a modulation route moves its target.

use tutti_rt::Param;
use tutti_units::Bipolar;

use super::error::SetRefusal;
use super::slot::{DepthKey, Slot, SlotId};
use super::slot_target::kind;

/// A route's depth: the [`Slot`] of its depth target, over the cell the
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

/// The depth of the route from a source into an end, a fraction of the
/// end's range (negative inverts), as
/// [`Session::depth_of`](crate::Session::depth_of) names it.
///
/// The route's lane reads the depth from a cell at every evaluation, so a
/// write lands at once: the lane's program is not republished, nothing is
/// recompiled, and no phase resets. A call that names a route no patch
/// declares (never declared, or left out of the last patch) fails with
/// `NoSuchTarget`.
#[derive(Clone, Copy, Debug)]
pub enum DepthKind {}

impl kind::Sealed for DepthKind {
    type Value = Bipolar;
    type Key = DepthKey;

    fn id(key: DepthKey) -> SlotId {
        SlotId::RouteDepth(key)
    }
}
