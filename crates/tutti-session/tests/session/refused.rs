//! A patch that does not fit together is refused, and what sounded before goes on.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::support::{
    AddControls, Count, Level, LevelControls, NoControls, Part, add, add_node, heard, level,
    level_node, session,
};
use tutti_param::Param;
use tutti_session::tutti_graph::{
    ChannelMap, Declaration, EditError, Node, PrepareContext, PrepareError, Processor,
};
use tutti_session::{IntoPatch, Key, PatchError, Session, Speakers, node, wire};
use tutti_units::Gain;

const COUNT: Key<NoControls, Part> = Key::new(Part::Other(99));

/// Plays a 2 through an adder of 10, tries `patch`, and checks that the 12 goes on, that the graph
/// is as it was and that the next patch works. `patch` gets a node that must never run.
#[track_caller]
fn refuse(patch: impl IntoPatch<Part>) -> PatchError<Part> {
    let good = |value| {
        (
            (level_node(1, value), add_node(1, 10.0)),
            wire(level(1), add(1)),
            wire(add(1), Speakers),
        )
    };
    let (session, mut offline) = session();
    session.patch(good(2.0)).unwrap();
    assert_eq!(heard(&mut offline), 12.0);
    let runs = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&runs);
    let count = node(COUNT, (), move |()| (Count(counted), NoControls));
    let error = session.patch((count, patch.into_patch())).unwrap_err();
    assert_eq!(heard(&mut offline), 12.0);
    // The same patch again sends the graph as the refused one left it.
    session.patch(good(2.0)).unwrap();
    assert_eq!(heard(&mut offline), 12.0);
    assert_eq!(runs.load(Ordering::Relaxed), 0);
    assert_eq!(session.controls(level(1)).unwrap().level.load().get(), 2.0);
    session.patch(good(3.0)).unwrap();
    assert_eq!(heard(&mut offline), 13.0);
    error
}

#[test]
fn a_key_used_twice() {
    let error = refuse((level_node(1, 5.0), level_node(1, 6.0)));
    assert!(matches!(error, PatchError::DuplicateId(id) if id == *level(1).id()));
}

#[test]
fn a_wire_to_a_node_that_the_patch_leaves_out() {
    // `add(1)` sounds now, but this patch removes it.
    let error = refuse((level_node(1, 5.0), wire(level(1), add(1))));
    assert_eq!(
        error.to_string(),
        "a wire names Add(1), which is not in the patch"
    );
}

#[test]
fn a_parameter_that_no_input_moves() {
    let trim = level(1).param(|node| &node.trim);
    let error = refuse((level_node(1, 5.0), level_node(2, 6.0), wire(level(2), trim)));
    assert_eq!(
        error.to_string(),
        r#"no input of Level(1) moves its parameter "trim""#
    );
}

#[test]
fn a_wire_with_the_key_of_another_kind_of_node() {
    let wrong: Key<AddControls, Part> = Key::new(Part::Level(1));
    let amount = wrong.param(|node| &node.amount);
    let error = refuse((
        level_node(1, 5.0),
        level_node(2, 6.0),
        wire(level(2), amount),
    ));
    assert!(matches!(error, PatchError::WrongControls(Part::Level(1))));
    let error = refuse((level_node(1, 5.0), wire(wrong, Speakers)));
    assert!(matches!(error, PatchError::WrongControls(Part::Level(1))));
    let wrong: Key<LevelControls, Part> = Key::new(Part::Add(1));
    let wires = (wire(level(1), wrong), wire(add(1), Speakers));
    let error = refuse((level_node(1, 5.0), add_node(1, 1.0), wires));
    assert!(matches!(error, PatchError::WrongControls(Part::Add(1))));
}

#[test]
fn ports_that_the_node_does_not_have() {
    // The only input of a level moves its parameter, so it is not an input to wire by number.
    let error = refuse((level_node(1, 5.0), add_node(1, 1.0), wire(add(1), level(1))));
    assert!(matches!(error, PatchError::MissingInput { index: 0, .. }));
    let error = refuse((add_node(1, 1.0), wire(add(1), add(1).input(1))));
    assert!(matches!(error, PatchError::MissingInput { index: 1, .. }));
    let error = refuse((level_node(1, 5.0), wire(level(1).output(1), Speakers)));
    assert!(matches!(error, PatchError::MissingOutput { index: 1, .. }));
}

#[test]
fn a_circle() {
    let error = refuse((
        (level_node(1, 5.0), add_node(1, 1.0), add_node(2, 1.0)),
        (
            wire(level(1), add(1)),
            wire(add(1), add(2)),
            wire(add(2), add(1)),
        ),
        wire(add(2), Speakers),
    ));
    let PatchError::Connect { source, .. } = error else {
        panic!("{error}");
    };
    assert!(matches!(source, EditError::Cycle(_)));
}

#[test]
fn other_channels() {
    let (session, _offline) = Session::builder()
        .speakers(ChannelMap::STEREO)
        .offline()
        .unwrap();
    let error = session.patch((level_node(1, 5.0), wire(level(1), Speakers)));
    let Err(PatchError::Connect { from, source }) = error else {
        panic!("{error:?}");
    };
    assert_eq!(from, *level(1).id());
    assert!(matches!(source, EditError::ChannelMismatch { .. }));
}

struct Broken;

impl Node<f32> for Broken {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
        Err(PrepareError::Failed("no such file".into()))
    }
}

#[test]
fn a_node_that_cannot_be_prepared() {
    let broken = Key::new(Part::Other(9));
    let error = refuse((
        level_node(1, 5.0),
        node(broken, (), |()| (Broken, Level::new(0.0).1)),
    ));
    let PatchError::Prepare { id, source } = error else {
        panic!("{error}");
    };
    assert_eq!(id, *broken.id());
    assert!(matches!(source, PrepareError::Failed(_)));
}

/// A panic of the app in the middle of a patch leaves no node behind.
#[test]
fn a_panic_changes_nothing() {
    let runs = Arc::new(AtomicU32::new(0));
    let counted = || {
        let runs = Arc::clone(&runs);
        node(COUNT, (), move |()| (Count(runs), NoControls))
    };
    let in_build = node(level(7), (), |()| -> (Level, _) { panic!("in a build") });
    let no_param = level(1).param(|_| -> &Param<Gain> { panic!("in the choice of a parameter") });
    let in_param = (
        level_node(1, 1.0),
        level_node(2, 1.0),
        wire(level(2), no_param),
    );

    let (session, mut offline) = session();
    for patch in [in_build, in_param.into_patch()] {
        let patch = AssertUnwindSafe(|| session.patch((counted(), patch)));
        assert!(catch_unwind(patch).is_err());
        let next = (level_node(1, 1.0), wire(level(1), Speakers));
        session.patch(next).unwrap();
        assert_eq!(heard(&mut offline), 1.0);
        assert_eq!(runs.load(Ordering::Relaxed), 0);
    }
}

/// All nodes are kept here, so only the wires can go wrong.
#[test]
fn new_wires_beside_a_circle() {
    let error = refuse((
        (level_node(1, 2.0), add_node(1, 10.0)),
        (wire(level(1), Speakers), wire(level(1), add(1))),
        (wire(add(1), Speakers), wire(add(1), add(1))),
    ));
    assert!(matches!(error, PatchError::Connect { .. }));
}
