//! The four nodes that a clip can be: in memory or streamed, and with the pitch of the recording or
//! that of its speed.

use std::any::Any;
use std::sync::Arc;

use tutti_nodes_clip::{
    CheckedClipValue, CheckedStretchedClipValue, ClipError, ClipHandle, ClipValue, Streamed,
    StreamedClipHandle, StretchedClipHandle, StretchedClipValue, StretchedStreamedClipHandle,
};
use tutti_rt_lock::Mutex;
use tutti_rt_metrics::Counter;
use tutti_timeline::Locates;
use tutti_timeline::tutti_units::Losses;

use crate::patch::PlannedNode;

/// What sets the value of one kind of node.
pub(crate) trait ClipNodeHandle: Send + 'static {
    type Value;
    type CheckedValue: 'static;

    fn check(&self, value: Self::Value) -> Result<Self::CheckedValue, ClipError>;

    fn set_checked(&mut self, value: Self::CheckedValue);

    /// Returns the count of the places the song has gone to that the node is ready for.
    fn prepared(&self) -> Option<Locates>;

    /// Returns the counts of the frames that were silent although the clip had sound for them.
    fn loss_counters(&self) -> Vec<Counter<Losses>>;
}

macro_rules! impl_clip_node_handle {
    ($handle:ty, $value:ty, $checked:ty, [$($counter:ident),+]) => {
        impl ClipNodeHandle for $handle {
            type Value = $value;
            type CheckedValue = $checked;

            fn check(&self, value: $value) -> Result<$checked, ClipError> {
                self.check(value)
            }

            fn set_checked(&mut self, value: $checked) {
                self.set_checked(value);
            }

            fn prepared(&self) -> Option<Locates> {
                self.prepared()
            }

            fn loss_counters(&self) -> Vec<Counter<Losses>> {
                vec![$(self.readings.$counter.clone()),+]
            }
        }
    };
}

impl_clip_node_handle!(
    ClipHandle<f32>,
    ClipValue<f32>,
    CheckedClipValue<f32>,
    [out_of_range]
);
impl_clip_node_handle!(
    StretchedClipHandle<f32>,
    StretchedClipValue<f32>,
    CheckedStretchedClipValue<f32>,
    [out_of_range]
);
impl_clip_node_handle!(
    StreamedClipHandle<f32>,
    ClipValue<f32, Streamed>,
    CheckedClipValue<f32, Streamed>,
    [out_of_range, missing]
);
impl_clip_node_handle!(
    StretchedStreamedClipHandle<f32>,
    StretchedClipValue<f32, Streamed>,
    CheckedStretchedClipValue<f32, Streamed>,
    [out_of_range, missing]
);

/// The handle of a node of any kind, which can be downcast to its own type.
pub(crate) trait AnyClipHandle: Any + Send + Sync {
    fn prepared(&self) -> Option<Locates>;
}

impl<H: ClipNodeHandle> AnyClipHandle for Mutex<H> {
    fn prepared(&self) -> Option<Locates> {
        self.lock().prepared()
    }
}

/// Plans to give `value` to the running node of `handle`.
pub(crate) fn plan_change<H: ClipNodeHandle>(
    handle: Arc<Mutex<H>>,
    value: H::Value,
) -> Result<PlannedNode, ClipError> {
    let value = handle.lock().check(value)?;
    let change = move || handle.lock().set_checked(value);
    Ok(PlannedNode::Kept(Box::new(change)))
}
