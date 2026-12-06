//! A source that steps params: the stimulus the declared-param tests drive their nodes with.

use tutti_graph_node::{Cx, Io, Node, OutEvents, ParamEvent, ParamSegment, Prepare, Shape, Status};
use tutti_units::{Samples, UnitAddr};

/// At the first frame of every block, steps each address in `to` to its value.
#[derive(Clone)]
pub struct Steps {
    pub to: Vec<(UnitAddr, f64)>,
}

impl Steps {
    const SHAPE: Shape = Shape::EMPTY
        .events(0, 1)
        .param_events()
        .event_capacity(tutti_graph::testing::cap_of(8));
    const OUT: OutEvents = Self::SHAPE.event_output(0).expect("declared");
}

impl Node for Steps {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let at = io.offset(0).expect("a block has a frame");
        for &(addr, v) in &self.to {
            let seg = ParamSegment::unit(addr, v, v, Samples::new(0));
            let _ = io
                .event_out(Self::OUT)
                .push_param(ParamEvent::segment(at, seg));
        }
        Status::Silent
    }
    fn reset(&mut self) {}
}
