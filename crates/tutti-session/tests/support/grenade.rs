//! A node whose `prepare` panics above 90 kHz.

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{Cx, Io, Node, Prepare, Shape, Status};

/// A node that cannot run above 90 kHz: its `prepare` panics there, which
/// poisons the graph's editor.
#[derive(Clone, PartialEq)]
pub(crate) struct Grenade;

impl Node for Grenade {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, prepare: &Prepare) {
        assert!(prepare.sample_rate().get() < 90_000.0, "no such rate");
    }
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}
