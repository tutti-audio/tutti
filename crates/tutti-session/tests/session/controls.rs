//! The handles to controls that an app keeps.

use crate::TestSample;
use std::sync::Arc;

use crate::support::{Level, LevelControls, TestId, level, level_node, render_value, session};
use tutti_param::{Controls, ParamList};
use tutti_session::{IntoPatch, Key, Patch, Session, Speakers, Uncompared, node, wire};
use tutti_units::Gain;

fn play(value: f64) -> impl IntoPatch<TestId, TestSample> {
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
        handle.now().level.store(Gain::new(value));
        assert_eq!(render_value(&mut offline), value as f32);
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
    handle.now().level.store(Gain::new(5.0));
    session.patch(level_node(2, 1.0)).unwrap();
    session.patch(play(2.0)).unwrap();
    assert_eq!(
        render_value(&mut offline),
        2.0,
        "a new node has its own values"
    );
    handle.now().level.store(Gain::new(7.0));
    assert_eq!(render_value(&mut offline), 7.0);
}

#[test]
fn a_handle_waits_while_its_id_names_another_kind_of_node() {
    #[derive(Controls)]
    struct Other {
        level_controls: LevelControls,
    }
    let (session, mut offline) = session();
    session.patch(play(2.0)).unwrap();
    let handle = session.controls(level(1)).unwrap();

    let other: Key<Other, TestId> = Key::new(TestId::Level(1));
    let other_node = node(other, (), |()| {
        let (node, controls) = Level::new(3.0);
        (
            node,
            Other {
                level_controls: controls,
            },
        )
    });
    session.patch((other_node, wire(other, Speakers))).unwrap();
    handle.now().level.store(Gain::new(7.0));
    assert_eq!(render_value(&mut offline), 3.0);

    session.patch(play(2.0)).unwrap();
    handle.now().level.store(Gain::new(8.0));
    assert_eq!(render_value(&mut offline), 8.0);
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
    handle.now().level.store(Gain::new(7.0));
    assert_eq!(render_value(&mut offline), 7.0);
}

/// A handle that is kept while the user drags something costs no more and no more memory.
#[test]
fn old_controls_are_dropped() {
    // Not `Clone`, which controls need not be.
    struct Counted(#[expect(dead_code, reason = "it counts")] Arc<()>);
    impl Controls for Counted {
        fn list(&self, _: &mut ParamList) {}
    }
    const KEY: Key<Counted, TestId> = Key::new(TestId::Other(1));
    let count = Arc::new(());
    let (session, _offline) = session();
    let patch = |version: u32| {
        let settings = (version, Uncompared(Arc::clone(&count)));
        node(KEY, settings, |(_, count)| {
            (Level::new(1.0).0, Counted(Arc::clone(&count.0)))
        })
    };
    session.patch(patch(0)).unwrap();
    let one = Arc::strong_count(&count);
    let handle = session.controls(KEY).unwrap();
    for version in 1..100 {
        session.patch(patch(version)).unwrap();
    }
    assert_eq!(Arc::strong_count(&count), one);
    session.patch(Patch::new()).unwrap();
    assert_eq!(Arc::strong_count(&count), 2, "the last ones stay");
    drop(handle);
    assert_eq!(Arc::strong_count(&count), 1);
}

/// Sends when it is dropped, after it made a patch.
#[derive(Clone)]
struct PatchesOnDrop(Session<TestId, TestSample>, std::sync::mpsc::Sender<()>);

impl Drop for PatchesOnDrop {
    fn drop(&mut self) {
        self.0.patch(Patch::new()).unwrap();
        let _ = self.1.send(());
    }
}

impl Controls for PatchesOnDrop {
    fn list(&self, _: &mut ParamList) {}
}

/// The settings and the new controls of a patch are dropped with nothing locked, when it is refused
/// and when the node stays.
#[test]
fn what_a_patch_leaves_may_use_the_session_when_it_is_dropped() {
    const KEY: Key<PatchesOnDrop, TestId> = Key::new(TestId::Other(1));
    let (session, _offline) = session();
    let (sender, receiver) = std::sync::mpsc::channel();
    let uses = |session: &Session<TestId, TestSample>, sender: &std::sync::mpsc::Sender<()>| {
        let settings = Uncompared(PatchesOnDrop(session.clone(), sender.clone()));
        node(KEY, settings, |uses| (Level::new(1.0).0, uses.0.clone()))
    };
    let (total_sender, total_receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let twice = (uses(&session, &sender), uses(&session, &sender));
        assert!(session.patch(twice).is_err());
        let missing = (uses(&session, &sender), wire(KEY, level(9)));
        assert!(session.patch(missing).is_err());
        let no_output = (uses(&session, &sender), wire(KEY.output(5), Speakers));
        assert!(session.patch(no_output).is_err());
        session.patch(uses(&session, &sender)).unwrap();
        session.patch(uses(&session, &sender)).unwrap();
        drop(session);
        total_sender.send(receiver.try_iter().count()).unwrap();
    });
    let dropped = total_receiver.recv_timeout(std::time::Duration::from_secs(20));
    assert!(dropped.expect("a deadlock") > 0);
}

/// Runs `code` on a thread, and ends the test if it waits for ever.
#[track_caller]
fn without_deadlock(code: impl FnOnce() + Send + 'static) {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        code();
        sender.send(()).unwrap();
    });
    let done = receiver.recv_timeout(std::time::Duration::from_secs(20));
    done.expect("a deadlock, or a panic");
}

/// The panic goes on to the caller of the patch, which can catch it.
#[test]
fn what_a_panic_leaves_may_use_the_session_when_it_is_dropped() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    struct PanicsInList(#[expect(dead_code, reason = "it is dropped")] PatchesOnDrop);
    impl Controls for PanicsInList {
        fn list(&self, _: &mut ParamList) {
            panic!("in `list`");
        }
    }
    struct PanicsInEq(PatchesOnDrop);
    impl PartialEq for PanicsInEq {
        fn eq(&self, _: &Self) -> bool {
            panic!("in `eq`");
        }
    }
    const KEY: Key<PatchesOnDrop, TestId> = Key::new(TestId::Other(1));
    const LATER: Key<PatchesOnDrop, TestId> = Key::new(TestId::Other(2));
    const LISTED: Key<PanicsInList, TestId> = Key::new(TestId::Other(3));
    const COMPARED: Key<PatchesOnDrop, TestId> = Key::new(TestId::Other(4));

    without_deadlock(|| {
        let (session, mut offline) = session();
        let (sender, receiver) = std::sync::mpsc::channel();
        let uses = || Uncompared(PatchesOnDrop(session.clone(), sender.clone()));
        let later = || node(LATER, uses(), |uses| (Level::new(1.0).0, uses.0.clone()));
        let panics = |patch: Patch<TestId, TestSample>| {
            let patched = catch_unwind(AssertUnwindSafe(|| session.patch(patch).is_ok()));
            assert!(patched.is_err(), "no panic");
            assert!(receiver.try_iter().count() > 0, "nothing is dropped");
        };
        let build = node(KEY, uses(), |_| -> (Level, PatchesOnDrop) {
            panic!("in `build`")
        });
        panics((build, later()).into_patch());
        let list = node(LISTED, uses(), |uses| {
            (Level::new(1.0).0, PanicsInList(uses.0.clone()))
        });
        panics((list, later()).into_patch());
        let compared = || {
            let settings = PanicsInEq(uses().0);
            node(COMPARED, settings, |uses| {
                (Level::new(1.0).0, uses.0.clone())
            })
        };
        session.patch(compared()).unwrap();
        panics((compared(), later()).into_patch());
        session.patch(play(2.0)).unwrap();
        assert_eq!(render_value(&mut offline), 2.0, "the session goes on");
    });
}

#[test]
fn what_a_function_of_a_wire_holds_may_use_the_session_when_it_is_dropped() {
    without_deadlock(|| {
        let (session, _offline) = session();
        let (sender, receiver) = std::sync::mpsc::channel();
        let modulated = |from| {
            let held = PatchesOnDrop(session.clone(), sender.clone());
            let level = level(1).param(move |level| {
                let _ = &held;
                &level.level
            });
            (level_node(1, 1.0), level_node(2, 1.0), wire(from, level))
        };
        session.patch(modulated(level(2))).unwrap();
        assert!(session.patch(modulated(level(9))).is_err());
        // A circle, which is found last.
        assert!(session.patch(modulated(level(1))).is_err());
        assert_eq!(receiver.try_iter().count(), 3);
    });
}

/// Dropped inside a patch, it must find nothing locked.
#[test]
fn old_controls_may_use_the_session_when_they_are_dropped() {
    struct Uses(Session<TestId, TestSample>);
    impl Controls for Uses {
        fn list(&self, _: &mut ParamList) {}
    }
    impl Drop for Uses {
        fn drop(&mut self) {
            let _ = self.0.values();
            let _ = self.0.transport().position();
            self.0.patch(level_node(2, 1.0)).unwrap();
        }
    }
    const KEY: Key<Uses, TestId> = Key::new(TestId::Other(1));
    let (session, _offline) = session();
    let uses = |session: &Session<TestId, TestSample>| {
        node(KEY, Uncompared(session.clone()), |session| {
            (Level::new(1.0).0, Uses(session.0.clone()))
        })
    };
    session.patch(uses(&session)).unwrap();
    let handle = session.controls(KEY).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        session.patch(Patch::new()).unwrap();
        // Only the handle has the old ones now, and gets others.
        session.patch(uses(&session)).unwrap();
        assert!(
            session.controls(level(2)).is_ok(),
            "the old ones are dropped"
        );
        session.patch(Patch::new()).unwrap();
        drop(handle);
        sender.send(session.controls(level(2)).is_ok()).unwrap();
    });
    let found = receiver.recv_timeout(std::time::Duration::from_secs(20));
    assert_eq!(found, Ok(true), "a deadlock");
}
