//! A node that records the MIDI an input's inlet emits, shared by the node suite's mock
//! session and the browser suite's real one.

use std::sync::{Arc, Mutex};

use tutti_graph_node::{Cx, EventKind, InEvents, Io, Node, Prepare, Shape, Status};
use tutti_ump::Ump;

/// What a connected input's inlet emits, on the frame of each.
#[derive(Clone, Default)]
pub(crate) struct Heard(pub(crate) Arc<Mutex<Vec<(u64, Ump)>>>);

#[derive(Clone)]
pub(crate) struct Hear(pub(crate) Heard, pub(crate) Vec<InEvents>);

impl Node for Hear {
    fn shape(&self) -> Shape {
        Shape::EMPTY.events(1, 0)
    }

    fn prepare(&mut self, _: &Prepare) {}

    fn process(&mut self, cx: &Cx<'_>, io: Io<'_>) -> Status {
        for &input in &self.1 {
            for event in io.events(input) {
                if let EventKind::Midi(ump) = event.kind {
                    (self.0)
                        .0
                        .lock()
                        .unwrap()
                        .push((cx.env.frame.get() + u64::from(event.offset.get()), ump));
                }
            }
        }
        Status::Silent
    }

    fn reset(&mut self) {}
}
