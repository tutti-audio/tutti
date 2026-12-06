//! A plain node declared as `ForkByClone`: the node is its own config, kept
//! while the declaration is equal and rebuilt when it is not.

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_nodes::testing::Const;
use tutti_session::{NodeDecl, PatchError, Session};
use tutti_units::SampleRate;

fn session() -> Session {
    Session::builder()
        .sample_rate(SampleRate::SR_48K)
        .build()
        .expect("builds")
}

/// **A `ForkByClone` declaration equal to the last is kept; another is rebuilt.**
/// The comparison is the nodes' `PartialEq` between the two declarations.
#[test]
fn an_equal_plain_node_is_kept_across_patches_and_another_is_rebuilt() {
    let mut s = session();
    s.patch(NodeDecl::new("c", ForkByClone(Const::mono(1.0))))
        .expect("patches");
    let again = s
        .patch(NodeDecl::new("c", ForkByClone(Const::mono(1.0))))
        .expect("patches");
    let twice = s
        .patch(NodeDecl::new("c", ForkByClone(Const::mono(1.0))))
        .expect("patches");
    assert!(again.rebuilt.is_empty() && twice.rebuilt.is_empty());

    let changed = s
        .patch(NodeDecl::new("c", ForkByClone(Const::mono(2.0))))
        .expect("patches");
    assert_eq!(changed.rebuilt, ["c"], "another value is another structure");
}

/// A node whose `PartialEq` has a NaN field.
#[derive(Clone)]
struct Nan(f32);

impl PartialEq for Nan {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Node for Nan {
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

/// **A declaration that is not equal to itself is refused by key**, at the call:
/// it would be rebuilt by every patch. One that is equal is accepted.
#[test]
fn a_declaration_unequal_to_itself_is_refused_by_name() {
    let mut s = session();
    assert_eq!(
        s.patch(NodeDecl::new("nan", ForkByClone(Nan(f32::NAN))))
            .map(drop),
        Err(PatchError::UnequalToItself("nan"))
    );
    assert!(
        matches!(
            s.key::<ForkByClone<Nan>>(&"nan"),
            Err(tutti_session::KeyError::Undeclared("nan"))
        ),
        "the refused key is not in the session"
    );
    s.patch(NodeDecl::new("nan", ForkByClone(Nan(1.0))))
        .expect("equal to itself");
}
