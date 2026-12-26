//! The handles to controls that an app keeps.

use std::sync::Arc;

use crate::support::{Level, LevelControls, Part, heard, level, level_node, session};
use tutti_param::{Controls, ParamList};
use tutti_session::{IntoPatch, Key, Patch, Speakers, node, wire};
use tutti_units::Gain;

fn play(value: f64) -> impl IntoPatch<Part> {
    (level_node(1, value), wire(level(1), Speakers))
}

#[test]
fn a_handle_follows_a_node_that_is_built_again() {
    let (session, mut offline) = session();
    session.patch(play(2.0)).unwrap();
    let first = session.controls(level(1)).unwrap();
    session.patch(play(3.0)).unwrap();
    let second = session.controls(level(1)).unwrap();
    let copy = first.clone();
    session.patch(play(4.0)).unwrap();
    for (value, handle) in [(7.0, first), (8.0, second), (9.0, copy)] {
        handle.level.store(Gain::new(value));
        assert_eq!(heard(&mut offline), value as f32);
    }
}

/// An undo puts a node back that the app still has a knob for.
#[test]
fn a_handle_follows_a_node_that_comes_back() {
    let (session, mut offline) = session();
    session.patch(play(2.0)).unwrap();
    let handle = session.controls(level(1)).unwrap();
    session.patch(Patch::new()).unwrap();
    // The app sets what nobody hears, and another patch passes.
    handle.level.store(Gain::new(5.0));
    session.patch(level_node(2, 1.0)).unwrap();
    session.patch(play(2.0)).unwrap();
    assert_eq!(heard(&mut offline), 2.0, "a new node has its own values");
    handle.level.store(Gain::new(7.0));
    assert_eq!(heard(&mut offline), 7.0);
}

#[test]
fn a_handle_waits_while_its_id_names_another_kind_of_node() {
    #[derive(Controls)]
    struct Other {
        inner: LevelControls,
    }
    let (session, mut offline) = session();
    session.patch(play(2.0)).unwrap();
    let handle = session.controls(level(1)).unwrap();

    let other: Key<Other, Part> = Key::new(Part::Level(1));
    let other_node = node(other, (), |()| {
        let (node, controls) = Level::new(3.0);
        (node, Other { inner: controls })
    });
    session.patch((other_node, wire(other, Speakers))).unwrap();
    handle.level.store(Gain::new(7.0));
    assert_eq!(heard(&mut offline), 3.0);

    session.patch(play(2.0)).unwrap();
    handle.level.store(Gain::new(8.0));
    assert_eq!(heard(&mut offline), 8.0);
}

#[test]
fn a_refused_patch_leaves_a_handle_where_it_is() {
    let (session, mut offline) = session();
    session.patch(play(2.0)).unwrap();
    let handle = session.controls(level(1)).unwrap();
    let bad = (
        level_node(1, 3.0),
        wire(level(1), level(1).param(|level| &level.trim)),
    );
    assert!(session.patch(bad).is_err());
    handle.level.store(Gain::new(7.0));
    assert_eq!(heard(&mut offline), 7.0);
}

/// The nodes of a session do not stay in memory because of what replaced them.
#[test]
fn old_controls_are_dropped_with_the_last_handle() {
    struct Counted(#[expect(dead_code, reason = "it counts")] Arc<()>);
    impl Controls for Counted {
        fn list(&self, _: &mut ParamList) {}
    }
    const KEY: Key<Counted, Part> = Key::new(Part::Other(1));
    let count = Arc::new(());
    let (session, _offline) = session();
    let patch = |version: u32, count: &Arc<()>| {
        let settings = (version, tutti_session::Uncompared(Arc::clone(count)));
        node(KEY, settings, |(_, count)| {
            (Level::new(1.0).0, Counted(Arc::clone(&count.0)))
        })
    };
    let kept = |count: &Arc<()>| Arc::strong_count(count) - 1;
    session.patch(patch(0, &count)).unwrap();
    let one = kept(&count);
    // Enough that dropping them one inside the other would overflow the stack.
    let handle = session.controls(KEY).unwrap();
    for version in 1..=20_000 {
        session.patch(patch(version, &count)).unwrap();
    }
    assert!(kept(&count) > 20_000);
    std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || drop(handle))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(kept(&count), one);
}
