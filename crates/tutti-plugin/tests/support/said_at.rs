//! The transport a block said for a timeline frame, for the tests that
//! compare what a plugin was told with the graph's own `Env`.

use tutti_graph_node::{Env, TransportPosition};
use tutti_units::Frame;

/// What the blocks in `seen` said for timeline frame `f`: `Env::transport_at`
/// in the block that held it, or, for a frame before the first block, the
/// first block's transport, unmoved (`TransportHistory`'s rule).
pub(crate) fn said_at<T>(seen: &[(Env, T)], f: Option<u64>) -> TransportPosition {
    let Some(f) = f else {
        return seen[0].0.transport;
    };
    let (env, _) = seen
        .iter()
        .find(|(e, _)| e.offset_of(Frame::new(f)).is_some())
        .expect("a block held the frame");
    env.transport_at(env.offset_of(Frame::new(f)).expect("inside"))
}
