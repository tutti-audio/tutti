//! A node for the modulation suite: [`Pulse`], a stereo level on a span of
//! executor frames.

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{Cx, Io, Node, Prepare, Shape, Status};

/// `level` on executor frames `[from, to)`, else 0, on both channels.
#[derive(Clone)]
pub(crate) struct Pulse {
    pub from: u64,
    pub to: u64,
    pub level: f32,
}

impl Node for Pulse {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::STEREO)
    }

    fn prepare(&mut self, _: &Prepare) {}

    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let base = cx.env.frame.get();
        for c in 0..2 {
            for (i, x) in io.output(c).iter_mut().enumerate() {
                let f = base + i as u64;
                *x = if (self.from..self.to).contains(&f) {
                    self.level
                } else {
                    0.0
                };
            }
        }
        Status::Modified
    }

    fn reset(&mut self) {}
}
