//! An `InletNode` holds a tap reader, whose drop is a debug panic on the
//! audio thread. Replacing or removing the node must retire it to the control
//! side (the executor hands the old unit back; `Editor::collect` drops it), as
//! a tap's lanes are.

use tutti_graph::{
    Editor, Fade, InletNode, InletRing, OutputPort, PortSource, TapReader,
    testing::{WireDeclared, declare_outputs},
};

use tutti_buffers::ChannelLayout;
use tutti_buffers::Interleaved;
use tutti_buffers::MaxBlock;
use tutti_graph_node::{NodeKey, Prepare, TransportPosition};
use tutti_units::{Beat, Bpm, SampleRate, Samples};

const KEY: NodeKey = NodeKey(7);

fn inlet() -> (InletNode, tutti_graph::TapWriter) {
    let (ring, writer) =
        InletRing::pair(ChannelLayout::STEREO, Samples::new(256), SampleRate::SR_48K);
    (InletNode::new(ring), writer)
}

fn render(exec: &mut tutti_graph::Executor, blocks: usize) {
    let t = TransportPosition::new(true, Bpm::of(120.0), Beat::new(0.0), None);
    for _ in 0..blocks {
        tutti_graph::testing::block_in(exec, 64, &[], 2, &t);
    }
}

fn outputs(ed: &mut Editor) {
    ed.wire_declared_outputs((0..2).map(|port| PortSource::Node(OutputPort::new(KEY, port))))
        .unwrap();
}

/// Replacing an inlet through a cut and through a crossfade, then removing
/// it, drops each ring on the control side: no block drops a tap reader, which
/// would panic in a debug build.
#[test]
fn replacing_and_removing_an_inlet_drops_it_on_the_control_side() {
    let (mut ed, mut exec) = Editor::new(Prepare::new(
        SampleRate::SR_48K,
        MaxBlock::of(Samples::new(64)),
    ));
    let (first, mut w1) = inlet();
    ed.insert(KEY, "inlet", first);
    outputs(&mut ed);
    ed.commit().expect("compiles");
    exec.apply_pending();
    w1.push_interleaved(Interleaved::new(&[0.5; 128], w1.layout()).unwrap())
        .expect("the reader is held");
    render(&mut exec, 2);
    ed.collect();

    // A cut, then a crossfade, each over a fresh ring.
    for fade in [Fade::new(Samples::new(0)), Fade::new(Samples::new(96))] {
        let (next, mut w) = inlet();
        ed.replace(KEY, next, fade).expect("replaces");
        ed.commit().expect("compiles");
        exec.apply_pending();
        w.push_interleaved(Interleaved::new(&[0.25; 128], w.layout()).unwrap())
            .expect("the reader is held");
        render(&mut exec, 4);
        ed.collect();
    }

    ed.remove(KEY);
    declare_outputs(&mut ed, tutti_buffers::ChannelLayout::clamped(2));
    ed.commit().expect("compiles");
    exec.apply_pending();
    render(&mut exec, 2);
    ed.collect();
}

/// A node that drops its tap reader inside `process`.
struct DropsInBlock(Option<TapReader>);

impl tutti_graph_node::Node for DropsInBlock {
    fn shape(&self) -> tutti_graph_node::Shape {
        tutti_graph_node::Shape::source_unassigned(ChannelLayout::STEREO)
    }
    fn process(
        &mut self,
        _cx: &tutti_graph_node::Cx<'_>,
        _io: tutti_graph_node::Io<'_>,
    ) -> tutti_graph_node::Status {
        self.0.take();
        tutti_graph_node::Status::Modified
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn reset(&mut self) {}
}

impl tutti_graph_node::IntoNode for DropsInBlock {
    type Controls = ();
    fn into_parts(self) -> tutti_graph_node::NodeParts<()> {
        tutti_graph_node::NodeParts::new(Box::new(self), (), None, None)
    }
}

/// The control: a reader dropped in a block does panic here (debug builds), so
/// the test above would see a drop on the audio thread.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "TapReader dropped on the audio thread")]
fn a_reader_dropped_in_a_block_panics() {
    let (reader, _writer) = TapReader::pair(2, Samples::new(8));
    let (mut ed, mut exec) = Editor::new(Prepare::new(
        SampleRate::SR_48K,
        MaxBlock::of(Samples::new(64)),
    ));
    ed.insert(KEY, "drops", DropsInBlock(Some(reader)));
    outputs(&mut ed);
    ed.commit().expect("compiles");
    exec.apply_pending();
    render(&mut exec, 1);
}
