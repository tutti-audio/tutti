//! The session's graph machinery no declaration reaches: a node's cells and
//! controls over the updates (a node with a `Publisher` cell reaches the graph
//! through `IntoNode`, which no declaration spells), and the compensation
//! published for main output channels fed by hand. These tests wire over the
//! `pub(crate)` graph.

use std::sync::Arc;

use tutti_buffers::{ChannelLayout, InterleavedMut, MaxBlock};
use tutti_graph::{
    Cx, Fade, ForkByClone, IntoNode, Io, Node, NodeParts, Prepare, Shape, Status, Unforkable,
};
use tutti_nodes::testing::Osc;
use tutti_units::{Hz, Latency, SampleRate, Samples};

use crate::graph::Split;
use crate::value::Redeclared;
use crate::{InputPort, MainOutput, OutputPort, Session};

const RATE: SampleRate = SampleRate::SR_48K;

/// An offline session `outputs` wide at 48 kHz.
fn session(outputs: usize) -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::clamped(outputs))
        .outputs(ChannelLayout::clamped(outputs))
        .sample_rate(RATE)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// `frames` frames of `s`, `layout` wide, in `block`-frame blocks.
fn pull(s: &mut Session, layout: ChannelLayout, frames: usize, block: usize) -> Vec<f32> {
    let width = usize::from(layout.count());
    let mut out = Vec::with_capacity(frames * width);
    let mut buf = vec![0.0f32; block * width];
    while out.len() < frames * width {
        s.render(&mut InterleavedMut::new(&mut buf, layout).unwrap());
        out.extend_from_slice(&buf);
    }
    out.truncate(frames * width);
    out
}

/// A source of zeros whose controls publish to it through a `Publisher`
/// cell, as a clip or a voice placement does: the node lends once per
/// block, and its parts hand the graph its cells to adopt.
struct Published {
    node: PublishedNode,
    controls: PublishedControls,
}

/// [`Published`]'s unit: the reader it lends through.
struct PublishedNode {
    reader: tutti_rt::Reader<u32>,
}

/// [`Published`]'s controls: its cell, and a token only the controls hold
/// (the unit holds none), so a test counts the clones alive (the test's,
/// the cells handed to the graph, which it adopts and lets go, and the graph's
/// own controls, kept for the node's life).
#[derive(Clone)]
struct PublishedControls {
    cell: tutti_rt::Publisher<u32>,
    token: Arc<()>,
}

/// The cell's adoption, as an engine node's controls have one.
impl tutti_rt::Adopt for PublishedControls {
    fn adopt(&self, collector: &mut tutti_rt::Collector) {
        self.cell.adopt(collector);
    }
}

impl Published {
    /// The node, and the test's own clone of its controls.
    fn new() -> (Self, PublishedControls) {
        let cell = tutti_rt::Publisher::new(0);
        let controls = PublishedControls {
            cell,
            token: Arc::new(()),
        };
        let node = Self {
            node: PublishedNode {
                reader: controls.cell.reader(),
            },
            controls: controls.clone(),
        };
        (node, controls)
    }
}

impl Node for PublishedNode {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let _block = self.reader.lend();
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

impl IntoNode for Published {
    type Controls = PublishedControls;
    fn into_parts(self) -> NodeParts<PublishedControls> {
        let NodeParts { node, fork, .. } = IntoNode::into_parts(Unforkable(self.node));
        NodeParts::new(
            node,
            self.controls.clone(),
            fork,
            Some(Box::new(self.controls)),
        )
    }
}

/// Publishes into `controls`' cell while a borrow on it (a block in
/// progress) is held, then lets the borrow go: what is left is one retired
/// value nothing pins, which only a scan frees.
fn replace_under_a_held_borrow(controls: &PublishedControls) {
    let mut block = controls.cell.reader();
    let _held = block.lend();
    controls.cell.publish(Arc::new(1));
}

/// **The graph adopts each node's cells where the node enters, and the update's
/// tick frees what they retired**: a value its cell retired while a block held
/// it is freed by the next update, for a node `add`ed and for the node a
/// replace put in its place. The graph keeps only the node's controls, and a
/// cell stays adopted after its node leaves, freed while any handle holds it,
/// until the last handle goes.
#[test]
fn the_update_frees_what_each_nodes_adopted_cells_retired() {
    let mut s = session(1);
    // An update sends the edits, a block applies them and hands the units
    // they replaced back, and the next update collects those.
    let land = |s: &mut Session| {
        let _ = s.update();
        s.render(&mut InterleavedMut::one_frame(&mut [0.0f32]).unwrap());
        let _ = s.update();
    };
    let (published, first) = Published::new();
    let node = s.graph.add(published);
    s.graph
        .set_sources(MainOutput::channel(0), [OutputPort::new(node, 0)])
        .unwrap()
        .unfaded();
    let _ = s.update();
    assert_eq!(
        Arc::strong_count(&first.token),
        2,
        "the graph keeps the node's controls, and lets its cells go"
    );

    replace_under_a_held_borrow(&first);
    assert_eq!(first.cell.retired_len(), 1, "retired, not yet scanned");
    let _ = s.update();
    assert_eq!(first.cell.retired_len(), 0, "the update freed it");

    let (incoming, second) = Published::new();
    s.graph
        .replace_split(
            node.into(),
            Split::of(incoming),
            Some(Fade::new(Samples::new(0))),
            &Redeclared::default(),
        )
        .expect("the node is in the graph");
    assert_eq!(
        Arc::strong_count(&first.token),
        2,
        "the outgoing node's controls wait for its unit"
    );
    assert_eq!(
        Arc::strong_count(&second.token),
        2,
        "the incoming one's kept"
    );
    land(&mut s);
    assert_eq!(
        Arc::strong_count(&first.token),
        1,
        "the update collected the outgoing unit and dropped its controls"
    );
    replace_under_a_held_borrow(&second);
    let _ = s.update();
    assert_eq!(second.cell.retired_len(), 0, "the incoming node's is freed");
    replace_under_a_held_borrow(&first);
    let _ = s.update();
    assert_eq!(
        first.cell.retired_len(),
        0,
        "a replaced node's cell stays adopted while a handle holds it"
    );

    let (published, third) = Published::new();
    let other = s.graph.add(published);
    let _ = s.update();
    s.remove(other).unwrap();
    assert_eq!(
        Arc::strong_count(&third.token),
        2,
        "the removal's controls wait for its unit"
    );
    replace_under_a_held_borrow(&third);
    land(&mut s);
    assert_eq!(
        Arc::strong_count(&third.token),
        1,
        "the update collected the removed unit and dropped its controls"
    );
    assert_eq!(
        third.cell.retired_len(),
        0,
        "a removed node's cell is freed while a handle holds it"
    );
}

/// **A removed node's controls live until its output has faded out**: the
/// node renders through its declicked removal, so what its controls hold (a
/// voice's stream) is dropped only by the update that collects its unit,
/// while `handle` and every key read answer `None` from the removal on.
#[test]
fn a_removed_nodes_controls_live_until_its_fade_out_ends() {
    let mut s = Session::builder()
        .sample_rate(RATE)
        .build()
        .expect("builds");
    let (published, controls) = Published::new();
    let node = s.graph.add(published);
    s.graph
        .set_sources(MainOutput::channel(0), [OutputPort::new(node, 0)])
        .unwrap()
        .unfaded();
    let _ = s.update();
    let _ = pull(&mut s, ChannelLayout::STEREO, 64, 64);
    s.remove(node).unwrap();
    let _ = s.update();
    assert_eq!(
        Arc::strong_count(&controls.token),
        2,
        "the node still renders its fade-out, so the graph holds its controls"
    );
    // The declick spans 256 frames; render past it, then let the updates
    // drop the node and collect its unit.
    let _ = pull(&mut s, ChannelLayout::STEREO, 1_024, 64);
    for _ in 0..3 {
        let _ = s.update();
        let _ = pull(&mut s, ChannelLayout::STEREO, 64, 64);
    }
    assert_eq!(
        Arc::strong_count(&controls.token),
        1,
        "the collected unit took the controls with it"
    );
}

/// A pure delay of `N` frames that declares `N` frames of latency: what a
/// lookahead is to PDC, with an exact figure.
#[derive(Clone)]
struct Late<const N: usize> {
    ring: Vec<f32>,
    at: usize,
}

impl<const N: usize> Late<N> {
    fn new() -> Self {
        Self {
            ring: vec![0.0; N],
            at: 0,
        }
    }
}

impl<const N: usize> Node for Late<N> {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO).latency(Latency::new(Samples::new(N)))
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let (i, mut o) = io.split();
        for (y, &x) in o.get(0).iter_mut().zip(i.get(0)) {
            *y = self.ring[self.at];
            self.ring[self.at] = x;
            self.at = (self.at + 1) % N;
        }
        Status::Modified
    }
    fn reset(&mut self) {
        self.ring.fill(0.0);
        self.at = 0;
    }
}

/// **A latent node on one branch is compensated on the other, to the
/// sample**: a sine straight to output 0 and through a 37-frame delay that
/// declares its 37 frames to output 1. The dry branch is delayed by exactly
/// 37 frames, so the two outputs are the same samples, bit for bit, both
/// silent for the first 37 frames (the sine's first sample is `sin(0)`, so
/// the first sound is frame 38); the session publishes the figures before
/// the first block: a total of 37, and a pre-roll of 37 on the dry channel
/// (a source outside the graph seeks by it) and 0 on the latent one.
#[test]
fn a_latent_branch_is_compensated_on_the_other_to_the_sample() {
    const N: usize = 37;
    let mut s = Session::builder()
        .sample_rate(RATE)
        .max_block(MaxBlock::of(Samples::new(256)))
        .build()
        .expect("builds");
    let osc = s.graph.add(ForkByClone(Osc::sine(Hz::new(440.0))));
    let late = s.graph.add(ForkByClone(Late::<N>::new()));
    s.graph
        .set_sources(InputPort::new(late, 0), [OutputPort::new(osc, 0)])
        .unwrap()
        .unfaded();
    s.graph
        .set_sources(MainOutput::channel(0), [OutputPort::new(osc, 0)])
        .unwrap()
        .unfaded();
    s.graph
        .set_sources(MainOutput::channel(1), [OutputPort::new(late, 0)])
        .unwrap()
        .unfaded();
    let _ = s.update();
    assert_eq!(s.latency(), Samples::new(N), "the total is published");
    assert_eq!(
        s.compensation().to_vec().as_slice(),
        [Samples::new(N), Samples::new(0)],
        "the dry channel pre-rolls by the latent one's latency"
    );

    let out = pull(&mut s, ChannelLayout::STEREO, 4_096, 256);
    let (dry, wet): (Vec<f32>, Vec<f32>) =
        out.as_chunks::<2>().0.iter().map(|f| (f[0], f[1])).unzip();
    let first = |x: &[f32]| x.iter().position(|&v| v != 0.0);
    assert_eq!(first(&wet), Some(N + 1), "the latent branch starts late");
    assert_eq!(first(&dry), Some(N + 1), "the dry branch waits for it");
    assert!(
        dry.iter()
            .zip(&wet)
            .all(|(a, b)| a.to_bits() == b.to_bits()),
        "the same samples on both, to the bit"
    );
}

/// A cell value that says whether it was freed.
struct Freed(Arc<std::sync::atomic::AtomicBool>);

impl Drop for Freed {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A unit holding the one reader of a `Freed` cell, which on its drop lets the
/// reader go first and records whether that freed the cell.
struct Reading {
    reader: Option<tutti_rt::Reader<Freed>>,
    freed: Arc<std::sync::atomic::AtomicBool>,
    freed_by_reader: Arc<std::sync::atomic::AtomicBool>,
}

impl Node for Reading {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

impl Drop for Reading {
    fn drop(&mut self) {
        drop(self.reader.take());
        self.freed_by_reader.store(
            self.freed.load(std::sync::atomic::Ordering::SeqCst),
            std::sync::atomic::Ordering::SeqCst,
        );
    }
}

impl IntoNode for Reading {
    type Controls = ();
    fn into_parts(self) -> NodeParts<()> {
        let NodeParts { node, fork, .. } = IntoNode::into_parts(Unforkable(self));
        NodeParts::new(node, (), fork, None)
    }
}

/// **A session's collector outlives its engine's units**: the node holding a
/// cell's reader is dropped with the engine, then the graph's collector frees the
/// cell, so the reader let go last (on the audio thread's side of the teardown)
/// frees nothing. Pins the field order of `Session`: `running`, which owns the
/// engine, drops before `graph`, which owns the collector.
#[test]
fn a_cell_outlives_the_unit_that_reads_it_and_the_collector_frees_it() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let freed = Arc::new(AtomicBool::new(false));
    let freed_by_reader = Arc::new(AtomicBool::new(true));
    let mut s = session(1);
    let cell = tutti_rt::Publisher::new(Freed(Arc::clone(&freed)));
    let node = Reading {
        reader: Some(cell.reader()),
        freed: Arc::clone(&freed),
        freed_by_reader: Arc::clone(&freed_by_reader),
    };
    let key = s.graph.add(node);
    s.graph.adopt(&cell);
    s.graph
        .set_sources(MainOutput::channel(0), [OutputPort::new(key, 0)])
        .unwrap()
        .unfaded();
    let _ = s.update();
    drop(cell);
    assert!(
        !freed.load(Ordering::SeqCst),
        "the unit and the collector hold it"
    );
    drop(s);
    assert!(
        !freed_by_reader.load(Ordering::SeqCst),
        "the unit's reader was not the last owner"
    );
    assert!(freed.load(Ordering::SeqCst), "the collector freed it");
}
