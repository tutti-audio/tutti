//! A published value a config gives is a value of the running node: a patch
//! that declares another one writes it through the published target, which a
//! watcher sees, and a patch that declares the same one writes nothing.

use std::sync::Arc;
use tutti_session::Target;

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    Cx, HasPublished, HostValues, Initials, IntoNode, Io, Node, NodeConfig, NodeParts, ParamNode,
    ParamSet, Prepare, Shape, Status, declare_params, param_parts,
};
use tutti_midi_runtime::{ClipEvents, ClipEventsKind, TimedMidiEvent};
use tutti_rt::{Param, Publisher, Reader};
use tutti_session::{ChangedBy, NodeDecl, Session};
use tutti_ump::MidiChannel;
use tutti_units::{Beat, Hz, SampleRate, UnitAddr, UnitParam};

/// A source of how many events its published clip holds, on one channel.
pub struct Player {
    cutoff: Param<Hz>,
    events: Publisher<Arc<ClipEvents>>,
    reader: Reader<Arc<ClipEvents>>,
}

impl Player {
    fn over(cutoff: Param<Hz>, events: Publisher<Arc<ClipEvents>>) -> Self {
        let reader = events.reader();
        Self {
            cutoff,
            events,
            reader,
        }
    }
}

/// A clone shares the cutoff and the clip and reads it through a reader of its own.
impl Clone for Player {
    fn clone(&self) -> Self {
        Self::over(self.cutoff.clone(), self.events.clone())
    }
}

declare_params!([] Player, n { Cutoff => Hz = &n.cutoff } config [] PlayerConfig);

/// What makes a [`Player`]: its cutoff, its clip and a `seed` that is structure.
#[derive(Clone)]
pub struct PlayerConfig {
    cutoff: Hz,
    seed: u64,
    events: Arc<ClipEvents>,
}

impl PlayerConfig {
    pub fn new() -> Self {
        Self {
            cutoff: Hz::new(1_000.0),
            seed: 0,
            events: Arc::default(),
        }
    }

    pub fn cutoff(mut self, cutoff: Hz) -> Self {
        self.cutoff = cutoff;
        self
    }

    pub fn events(mut self, events: Arc<ClipEvents>) -> Self {
        self.events = events;
        self
    }

    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }
}

impl NodeConfig for PlayerConfig {
    type Node = Player;

    fn build(&self, _: &HostValues) -> Player {
        Player::over(
            Param::new(self.cutoff),
            Publisher::new(Arc::clone(&self.events)),
        )
    }

    fn same_structure(&self, other: &Self) -> bool {
        self.seed == other.seed
    }

    fn initials(&self) -> Initials {
        Initials::new()
            .param(UnitAddr::first(UnitParam::Cutoff), self.cutoff.get())
            .published::<ClipEventsKind>(Arc::clone(&self.events))
    }
}

impl HasPublished<ClipEventsKind> for Player {}

impl ParamNode for Player {
    fn param_set(&self) -> ParamSet {
        self.declared_set()
    }

    fn fork_fresh(&self) -> Self {
        let mut cutoff = self.cutoff.clone();
        cutoff.detach();
        Self::over(cutoff, Publisher::from_arc(self.events.current()))
    }
}

impl IntoNode for Player {
    type Controls = ParamSet;

    fn into_parts(self) -> NodeParts<ParamSet> {
        let events = Arc::new(self.events.clone());
        param_parts(self).published::<Player, ClipEventsKind>(events)
    }
}

impl Node for Player {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let events = self.reader.lend();
        io.output(0).fill(events.len() as f32);
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

fn clip(notes: u8) -> Arc<ClipEvents> {
    Arc::new(
        (0..notes)
            .map(|n| {
                let on = tutti_fixtures::midi::note_on(MidiChannel::FIRST, 60 + n, 0xFFFF);
                TimedMidiEvent::new(Beat::new(f64::from(n)), on).unwrap()
            })
            .collect(),
    )
}

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// **A changed published initial is written to the running node and seen by a
/// watcher as an app change; an equal value, built afresh, changes nothing**:
/// the initials compare by content, not by the `Arc`.
#[test]
fn a_changed_published_initial_is_written_and_an_equal_one_is_not() {
    let mut s = session();
    s.patch(NodeDecl::new("p", PlayerConfig::new().events(clip(2))))
        .unwrap();
    let key = s.key::<PlayerConfig>(&"p").unwrap();
    let mut watcher = s.watch(key.events()).unwrap();
    assert!(watcher.changes().unwrap().is_none());

    s.patch(NodeDecl::new("p", PlayerConfig::new().events(clip(2))))
        .unwrap();
    assert!(
        watcher.changes().unwrap().is_none(),
        "an equal clip writes nothing"
    );

    s.patch(NodeDecl::new("p", PlayerConfig::new().events(clip(3))))
        .unwrap();
    let change = watcher
        .changes()
        .unwrap()
        .expect("the patch moved the clip");
    assert_eq!(change.by, ChangedBy::App);
    assert_eq!(change.value.len(), 3);
    assert_eq!(s.get(key.events()).unwrap().len(), 3);
}

/// A session with "p" declared at `first`, then patched to `second` (a values
/// change: the same structure), and the clip `app` set on it.
fn rewritten(first: u8, second: u8, app: u8) -> (Session, tutti_session::Key<Player>) {
    let mut s = session();
    s.patch(NodeDecl::new("p", PlayerConfig::new().events(clip(first))))
        .unwrap();
    s.patch(NodeDecl::new("p", PlayerConfig::new().events(clip(second))))
        .unwrap();
    let key = s.key::<PlayerConfig>(&"p").unwrap();
    s.set(key.events().to(clip(app))).unwrap();
    (s, key)
}

/// **A swap keeps a published value set since its declaration last changed, and
/// takes one the swap declares anew**: declared at one clip and patched to
/// another (a values change), the node is set to a third; a swap declaring the
/// second keeps the third, and a swap declaring a fourth takes it.
#[test]
fn a_swap_compares_against_the_declaration_the_last_patch_gave() {
    let (mut s, key) = rewritten(1, 2, 3);
    s.patch(NodeDecl::new(
        "p",
        PlayerConfig::new().events(clip(2)).seed(1),
    ))
    .unwrap();
    assert_eq!(
        s.get(key.events()).unwrap().len(),
        3,
        "the declaration held"
    );

    s.patch(NodeDecl::new(
        "p",
        PlayerConfig::new().events(clip(4)).seed(2),
    ))
    .unwrap();
    assert_eq!(
        s.get(key.events()).unwrap().len(),
        4,
        "the declaration moved"
    );
}

/// **A swap back to the first declaration takes it once a values patch moved
/// the declaration away**: declared at one clip, patched to another, a swap
/// declaring the first clip again reads the first.
#[test]
fn a_swap_back_to_the_first_declaration_takes_it() {
    let (mut s, key) = rewritten(1, 2, 3);
    s.patch(NodeDecl::new(
        "p",
        PlayerConfig::new().events(clip(1)).seed(1),
    ))
    .unwrap();
    assert_eq!(s.get(key.events()).unwrap().len(), 1);
}

/// **A patch that changes a param and a published value writes both as one
/// gesture**: the published write joins the params' batch.
#[test]
fn a_changed_param_and_published_value_are_one_gesture() {
    let mut s = session();
    s.patch(NodeDecl::new("p", PlayerConfig::new().events(clip(1))))
        .unwrap();
    let key = s.key::<PlayerConfig>(&"p").unwrap();
    let mut watcher = s.watch((key.cutoff(), key.events())).unwrap();

    s.patch(NodeDecl::new(
        "p",
        PlayerConfig::new().cutoff(Hz::new(300.0)).events(clip(3)),
    ))
    .unwrap();

    let (cutoff, events) = watcher.changes().unwrap();
    let (cutoff, events) = (cutoff.unwrap(), events.unwrap());
    assert_eq!(cutoff.value, Hz::new(300.0));
    assert_eq!(events.value.len(), 3);
    assert_eq!(cutoff.gesture.unwrap().id, events.gesture.unwrap().id);
}
