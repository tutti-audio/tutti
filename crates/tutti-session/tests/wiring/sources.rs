//! The constant sources the main-output files feed a session with.

#![allow(dead_code, reason = "each file uses the sources it needs")]

use tutti_buffers::{ChannelTopology, MaxBlock};
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_nodes::testing::Const;
use tutti_session::{Clock, MainOutput, Mention, NodeDecl, Session, WireStart as _, Wires};
use tutti_units::{SampleRate, Samples};

/// The main output fed `values`, one per channel from channel 0, with no
/// fade: the frame is one node declared under `"feed"`.
pub(crate) fn feed<C: Clock<Float = f32>>(session: &mut Session<&'static str, C>, values: &[f32]) {
    session
        .patch((
            NodeDecl::new("feed", ForkByClone(Const::frame(values))),
            Mention::new("feed").connect(MainOutput).unfaded(),
        ))
        .expect("patches");
}

/// A stereo session at 48 kHz in `block`-frame blocks whose main output is
/// fed (0.25, 0.75), the plan installed.
pub(crate) fn fed_session(block: usize) -> Session {
    let mut s = Session::builder()
        .sample_rate(SampleRate::SR_48K)
        .max_block(MaxBlock::of(Samples::new(block)))
        .build()
        .expect("builds");
    feed(&mut s, &[0.25, 0.75]);
    let _ = s.update();
    s
}

/// Constant `values` on its output channels, declaring `out` as its bus.
#[derive(Clone, PartialEq)]
pub(crate) struct Src {
    pub(crate) values: Vec<f32>,
    pub(crate) out: ChannelTopology,
}

impl Node for Src {
    fn shape(&self) -> Shape {
        Shape::source(self.out)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for (c, &v) in self.values.iter().enumerate() {
            io.output(c)[0] = v;
        }
        Status::Constant
    }
    fn reset(&mut self) {}
}
