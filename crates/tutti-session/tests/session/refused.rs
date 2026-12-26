//! A patch that does not fit together is refused, and what sounded before goes on.

use crate::support::{Level, add, add_node, heard, level, level_node, session};
use tutti_session::tutti_graph::{
    ChannelMap, Declaration, EditError, Node, PrepareContext, PrepareError, Processor,
};
use tutti_session::{IntoPatch, Key, PatchError, Session, Speakers, node, wire};

/// Plays a 2 through an adder of 10, tries `patch`, and checks that the 12 goes on and that the
/// next patch works.
#[track_caller]
fn refuse(patch: impl IntoPatch<u32>) -> PatchError<u32> {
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
    let error = session.patch(patch).unwrap_err();
    assert_eq!(heard(&mut offline), 12.0);
    assert_eq!(session.controls(level(1)).unwrap().level.load().get(), 2.0);
    session.patch(good(3.0)).unwrap();
    assert_eq!(heard(&mut offline), 13.0);
    error
}

#[test]
fn a_key_used_twice() {
    let error = refuse((level_node(1, 5.0), level_node(1, 6.0)));
    assert!(matches!(error, PatchError::DuplicateKey(key) if key == level(1).any()));
}

#[test]
fn a_wire_to_a_node_that_the_patch_leaves_out() {
    // `add(1)` sounds now, but this patch removes it.
    let error = refuse((level_node(1, 5.0), wire(level(1), add(1))));
    assert_eq!(
        error.to_string(),
        "a wire names AddControls 1, which is not in the patch"
    );
}

#[test]
fn a_parameter_that_no_input_moves() {
    let trim = level(1).param(|node| &node.trim);
    let error = refuse((level_node(1, 5.0), level_node(2, 6.0), wire(level(2), trim)));
    assert_eq!(
        error.to_string(),
        r#"no input of LevelControls 1 moves its parameter "trim""#
    );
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
    assert_eq!(from, level(1).any());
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
    let broken = Key::new(9);
    let error = refuse((
        level_node(1, 5.0),
        node(broken, (), |()| (Broken, Level::new(0.0).1)),
    ));
    let PatchError::Prepare { key, source } = error else {
        panic!("{error}");
    };
    assert_eq!(key, broken.any());
    assert!(matches!(source, PrepareError::Failed(_)));
}
