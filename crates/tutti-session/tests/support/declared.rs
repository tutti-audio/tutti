//! A plain node declared under a key and wired to the main output: the one
//! way the area binaries put a source into a session's mix.

#![allow(dead_code, reason = "each area binary uses the helpers it needs")]

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{ForkByClone, Node, NodeKey};
use tutti_nodes::testing::Through;
use tutti_session::{
    Clock, Graph, IntoPatch, MainOutput, Mention, NodeDecl, Session, WireStart, Wires,
};

/// `node` declared under `key` and wired to the main output over the declick:
/// the node's key.
pub(crate) fn to_main<C, N>(
    session: &mut Session<&'static str, C>,
    key: &'static str,
    node: N,
) -> NodeKey
where
    C: Clock,
    N: Node<C::Float> + Clone + PartialEq + Send + 'static,
{
    session
        .patch((
            NodeDecl::new(key, ForkByClone(node)),
            Mention::new(key).connect(MainOutput),
        ))
        .expect("patches");
    node_key::<C, N>(session, key)
}

/// `node` declared under `key` and wired to the main output with no fade: the
/// node's key.
pub(crate) fn to_main_hard<C, N>(
    session: &mut Session<&'static str, C>,
    key: &'static str,
    node: N,
) -> NodeKey
where
    C: Clock,
    N: Node<C::Float> + Clone + PartialEq + Send + 'static,
{
    session
        .patch((
            NodeDecl::new(key, ForkByClone(node)),
            Mention::new(key).connect(MainOutput).unfaded(),
        ))
        .expect("patches");
    node_key::<C, N>(session, key)
}

/// The key of the plain node `N` declared under `key`.
pub(crate) fn node_key<C, N>(session: &Session<&'static str, C>, key: &'static str) -> NodeKey
where
    C: Clock,
    N: Node<C::Float> + Clone + PartialEq + Send + 'static,
{
    session
        .key::<ForkByClone<N>>(&key)
        .expect("declared")
        .erase()
}

/// The declaration `node`, and a wire from it to the main output with no fade.
pub(crate) fn declare_hard<C: Clock, Cfg>(
    session: &mut Session<&'static str, C>,
    node: NodeDecl<&'static str, Cfg>,
) where
    NodeDecl<&'static str, Cfg>: IntoPatch<&'static str, Graph<C::Float>>,
{
    let wire = Mention::new(*node.key()).connect(MainOutput).unfaded();
    session.patch((node, wire)).expect("patches");
}

/// A stereo node `"ears"` of `left`'s and `right`'s first outputs on its two
/// channels, wired to the main output with no fade: the main output's channel 0
/// is `left` and its channel 1 is `right`.
pub(crate) fn left_right(
    left: &'static str,
    right: &'static str,
) -> impl IntoPatch<&'static str, Graph> {
    ears([Some(left), Some(right)])
}

/// [`left_right`] with nothing on the right: the main output's channel 1 is silent.
pub(crate) fn left_only(left: &'static str) -> impl IntoPatch<&'static str, Graph> {
    ears([Some(left), None])
}

fn ears(sources: [Option<&'static str>; 2]) -> impl IntoPatch<&'static str, Graph> {
    let wires: Vec<_> = sources
        .into_iter()
        .enumerate()
        .filter_map(|(channel, source)| {
            Some(
                Mention::new(source?)
                    .output(0)
                    .connect(Mention::new("ears").input(channel))
                    .unfaded(),
            )
        })
        .collect();
    (
        NodeDecl::new("ears", ForkByClone(Through::new(ChannelLayout::STEREO))),
        wires,
        Mention::new("ears").connect(MainOutput).unfaded(),
    )
}
