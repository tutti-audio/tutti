//! The rig the node-mix and node-mode suites share: a constant `A` through a node
//! that halves it, so the active output is `A / 2`, a bypass is `A` (the node has
//! no latency, so its aligned input is its input), a mute is `+0.0` and a mix of one
//! half is `A / 2 * 0.5 + A * 0.5`, each exact in `f32`.

use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_nodes::testing::Const;
use tutti_session::{
    Declarations, Graph, Key, MainOutput, Mention, NodeDecl, Session, WireStart, Wires,
};

pub(crate) const A: f32 = 0.25;
const BLOCK: usize = 64;
/// More than `DECLICK` (240 frames at 48 kHz): a mode or mix set before these blocks has
/// finished its fade or ramp by the last one.
const SETTLE_BLOCKS: usize = 6;

/// A mono node in one of two stages. `Halve` is `out = in * 0.5`: its output
/// differs from its input, so the blend is audible. `Quarter` is one input and
/// two outputs `in * 0.25` that name no placement, so it has no pass
/// (`PassError::Unplaced`) and nothing may bypass or mix it: by index its input
/// would be heard on the left alone. The two are one type, so declaring the
/// other stage under the key swaps the node and keeps its mix and mode.
#[derive(Clone, PartialEq)]
pub(crate) enum Stage {
    Halve,
    Quarter,
}

impl Node for Stage {
    fn shape(&self) -> Shape {
        match self {
            Self::Halve => Shape::through_unassigned(ChannelLayout::MONO),
            Self::Quarter => Shape::buses(
                tutti_graph_node::Buses::unassigned(ChannelLayout::MONO),
                tutti_graph_node::Buses::unassigned(ChannelLayout::STEREO),
            ),
        }
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let (ins, mut outs) = io.split();
        let (width, scale) = match self {
            Self::Halve => (1, 0.5),
            Self::Quarter => (2, 0.25),
        };
        for c in 0..width {
            for (o, &x) in outs.get(c).iter_mut().zip(ins.get(0)) {
                *o = x * scale;
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// `Const(A) -> stage -> output 0`, `stage` declared under the key `"stage"`.
pub(crate) fn chain(
    stage: NodeDecl<&'static str, ForkByClone<Stage>>,
) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([NodeDecl::new("a", ForkByClone(Const::mono(A)))]);
    d.extend([stage]);
    d.extend([Mention::new("a").connect(Mention::new("stage")).unfaded()]);
    d.extend([Mention::new("stage").connect(MainOutput).unfaded()]);
    d
}

pub(crate) struct Rig {
    pub(crate) s: Session,
    pub(crate) halve: Key<ForkByClone<Stage>>,
}

/// `Const(A) -> Halve -> output 0`, committed once.
pub(crate) fn rig() -> Rig {
    let mut s = Session::builder().build().expect("builds");
    s.patch(chain(NodeDecl::new("stage", ForkByClone(Stage::Halve))))
        .expect("patches");
    let halve = s.key::<ForkByClone<Stage>>(&"stage").expect("declared");
    let _ = s.update();
    Rig { s, halve }
}

impl Rig {
    /// Runs `update` and enough blocks for a ramp to finish; returns the last
    /// block's channel 0.
    pub(crate) fn settled(&mut self) -> Vec<f32> {
        let _ = self.s.update();
        let mut block = vec![f32::NAN; BLOCK * 2];
        for _ in 0..SETTLE_BLOCKS {
            self.s
                .render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
        }
        block.iter().step_by(2).copied().collect()
    }
}

pub(crate) fn all_are(block: &[f32], want: f32) -> bool {
    block.iter().all(|x| x.to_bits() == want.to_bits())
}
