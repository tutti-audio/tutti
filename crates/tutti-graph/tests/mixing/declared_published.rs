//! A hand-written node's published values: the parts a session reads carry each
//! cell under its kind, a write through one reaches the node's reader, and the
//! node's collector sweeps them (no reclaimer).

use std::sync::Arc;

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    Cx, HasPublished, IntoNode, Io, Node, NodeParts, Prepare, PublishedKind, Shape, Status,
};
use tutti_rt::Publisher;

/// A list of numbers the test node publishes.
#[derive(Clone, Debug, Default, PartialEq)]
struct Numbers(Vec<u32>);

/// The kinds of the two values: each one fixes the type it holds.
enum EventsKind {}
enum ChangesKind {}

impl PublishedKind for EventsKind {
    type Value = Numbers;
}

impl PublishedKind for ChangesKind {
    type Value = Numbers;
}

/// A node publishing two values, each through a cell it owns.
#[derive(Clone)]
pub struct Holder {
    events: Publisher<Numbers>,
    changes: Publisher<Numbers>,
}

impl HasPublished<EventsKind> for Holder {}
impl HasPublished<ChangesKind> for Holder {}

impl IntoNode for Holder {
    type Controls = ();

    fn into_parts(self) -> NodeParts<()> {
        let events = Arc::new(self.events.clone());
        let changes = Arc::new(self.changes.clone());
        NodeParts::new(Box::new(self), (), None, None)
            .published::<Holder, EventsKind>(events)
            .published::<Holder, ChangesKind>(changes)
    }
}

impl Node for Holder {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Modified
    }
    fn reset(&mut self) {}
}

fn holder() -> Holder {
    Holder {
        events: Publisher::new(Numbers::default()),
        changes: Publisher::new(Numbers(vec![7])),
    }
}

/// The parts carry each cell under its kind, and a write through the cell
/// the parts carry is what the node lends next.
#[test]
fn the_parts_carry_each_cell_under_its_kind_and_a_write_reaches_the_node() {
    let node = holder();
    let mut probe = node.events.reader();
    let parts = IntoNode::<f32>::into_parts(node);
    assert!(parts.published[0].cell::<EventsKind>().is_some());
    assert!(parts.published[0].cell::<ChangesKind>().is_none());
    assert!(parts.published[1].cell::<ChangesKind>().is_some());

    let cell = parts.published[0]
        .cell::<EventsKind>()
        .expect("the cell is held as the declared value");
    cell.replace(&Numbers(vec![9]));
    assert_eq!(*probe.lend(), Numbers(vec![9]));
}

/// Each published entry is a cell the node owns, adopted with it, and the parts hand no other cells: the
/// value a block held across a replacement is freed by the collector's tick
/// once the block is done.
#[test]
fn an_entry_frees_what_a_block_held_across_a_replacement() {
    let node = holder();
    let mut block = node.changes.reader();
    let parts = IntoNode::<f32>::into_parts(node);
    assert!(parts.cells.is_none(), "the entries are the cells");
    let mut collector = tutti_rt::Collector::new();
    assert_eq!(parts.adopted.len(), parts.published.len());
    for owned in &parts.adopted {
        owned.adopt(&mut collector);
    }
    let cell = parts.published[1]
        .cell::<ChangesKind>()
        .expect("the declared value");
    {
        let _held = block.lend();
        cell.replace(&Numbers(vec![3]));
        assert_eq!(
            collector.tick().total(),
            1,
            "the block still holds the first value"
        );
    }
    assert_eq!(collector.tick().total(), 0, "freed once the block is done");
}
