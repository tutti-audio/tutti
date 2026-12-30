//! What a patch does with the values that run: a node that is built again shares them with the one
//! before it, and a patch stores its values once the graph is sent.
//!
//! The test with a second thread holds the patch after it has handled the old node, with a
//! processor whose drop waits, so the order of the two threads is always the same. That a patch
//! stores nothing before it has sent is tested inside the crate.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Duration;

use tutti_param::{Param, bank};
use tutti_rt_lock::Mutex;
use tutti_session::tutti_graph::{Declaration, Io, Node, PrepareContext, PrepareError, Processor};
use tutti_session::{
    IntoPatch, Key, NoControls, NodeValues, Patch, PatchError, SavedValue, Session, Speakers,
    Uncompared, Values, node, wire,
};
use tutti_units::Gain;

use crate::TestSample;
use crate::support::{Level, SPEAKERS, TestId, level, render_value, session};

/// How long a thread waits for the other before the test has failed.
const LIMIT: Duration = Duration::from_secs(30);

/// A value for the `level` of the node `level(id)`.
fn saved_level(id: u32, value: f64) -> Values<TestId> {
    let values: NodeValues = [("level".to_owned(), SavedValue::Number(value))]
        .into_iter()
        .collect();
    [(*level(id).id(), values)].into_iter().collect()
}

fn load(session: &Session<TestId, TestSample>, id: u32) -> f64 {
    let controls = session.controls(level(id)).unwrap();
    controls.now().level.load().get()
}

/// The `level` of the node `level(id)`, as a handle that stays when the node goes.
fn handle(session: &Session<TestId, TestSample>, id: u32) -> Param<Gain> {
    session.controls(level(id)).unwrap().now().level.clone()
}

/// The node `level(id)`, built again whenever `settings` changes.
fn built(id: u32, settings: char) -> Patch<TestId, TestSample> {
    node(level(id), settings, |_| Level::new(2.0))
}

/// The same node, built with a parameter of the app's as its level.
fn built_with(id: u32, settings: char, apps: &Param<Gain>) -> Patch<TestId, TestSample> {
    let settings = (settings, Uncompared(apps.clone()));
    node(level(id), settings, |(_, apps)| {
        Level::with_level(apps.0.clone())
    })
}

/// A node that turns a knob while the patch builds it.
fn turning(id: u32, settings: char, knob: &Param<Gain>, to: f64) -> Patch<TestId, TestSample> {
    let settings = (settings, Uncompared((knob.clone(), to)));
    node(level(id), settings, |(_, turn)| {
        let (knob, to) = &turn.0;
        knob.store(Gain::new(*to));
        Level::new(2.0)
    })
}

#[test]
fn a_handle_from_before_a_rebuild_still_sets_the_node() {
    let (session, mut offline) = session();
    let patch = |settings| (built(1, settings), wire(level(1), Speakers));
    session.patch(patch('a')).unwrap();
    let before = handle(&session, 1);
    before.store(Gain::new(5.0));
    session.patch(patch('b')).unwrap();
    assert_eq!(load(&session, 1), 5.0);
    before.store(Gain::new(7.0));
    assert_eq!(load(&session, 1), 7.0);
    assert_eq!(render_value(&mut offline), 7.0);
    // And through another rebuild.
    session.patch(patch('c')).unwrap();
    before.store(Gain::new(8.0));
    assert_eq!(render_value(&mut offline), 8.0);
}

#[test]
fn a_knob_turned_while_a_patch_runs_keeps_the_users_value() {
    let (session, mut offline) = session();
    session
        .patch((built(1, 'a'), wire(level(1), Speakers)))
        .unwrap();
    // A node that is kept: another node turns its knob while it is built.
    let knob = handle(&session, 1);
    let other = turning(2, 'a', &knob, 7.0);
    let patch = (built(1, 'a'), other, wire(level(1), Speakers));
    session.patch((patch, saved_level(1, 3.0))).unwrap();
    assert_eq!(load(&session, 1), 7.0);
    assert_eq!(render_value(&mut offline), 7.0);

    // A node that is built again: its knob is turned while it is built.
    let knob = handle(&session, 1);
    let again = turning(1, 'b', &knob, 9.0);
    let patch = (again, wire(level(1), Speakers));
    session.patch((patch, saved_level(1, 3.0))).unwrap();
    assert_eq!(load(&session, 1), 9.0);
    assert_eq!(render_value(&mut offline), 9.0);

    // With no one turning it, the value of the patch counts.
    let patch = (built(1, 'c'), wire(level(1), Speakers));
    session.patch((patch, saved_level(1, 3.0))).unwrap();
    assert_eq!(render_value(&mut offline), 3.0);
}

/// Where a patch stops until the test lets it go on.
struct Pause {
    paused: Sender<()>,
    go_on: Receiver<()>,
}

/// A processor that pauses the patch that drops it, which the patch does once it has sent its
/// graph.
struct Pausing(Option<Pause>);

impl Node<TestSample> for Pausing {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        // An output, so that the node is part of what the renderer runs.
        declaration.audio_output(SPEAKERS);
        let processor = Pausing(self.0.take());
        Ok((declaration, Box::new(processor)))
    }
}

impl Processor<TestSample> for Pausing {
    fn process(&mut self, _: &mut Io<'_, '_, TestSample>) {}
}

impl Drop for Pausing {
    fn drop(&mut self) {
        // The node itself has nothing left to pause with.
        if let Some(pause) = self.0.take()
            && pause.paused.send(()).is_ok()
        {
            let _ = pause.go_on.recv_timeout(LIMIT);
        }
    }
}

/// Sends `patch`, which removes a node that pauses it once the graph is sent, and runs
/// `meanwhile` on another thread during the pause. `with` is what is there before.
fn patch_and_meanwhile<P>(
    session: &Session<TestId, TestSample>,
    with: P,
    patch: impl IntoPatch<TestId, TestSample>,
    meanwhile: impl FnOnce() + Send,
) where
    P: IntoPatch<TestId, TestSample>,
{
    const PAUSING: Key<NoControls, TestId> = Key::new(TestId::Other(9));
    let (paused, is_paused) = channel();
    let (let_go, go_on) = channel();
    let pause = Uncompared(Mutex::new(Some(Pause { paused, go_on })));
    let pausing = node(PAUSING, pause, |pause| {
        let pause = pause.0.lock().take();
        (Pausing(pause), NoControls)
    });
    // Sent, and not rendered, so that the next send replaces it and drops what it alone had.
    session.patch((with, pausing)).unwrap();
    thread::scope(|scope| {
        scope.spawn(move || {
            is_paused.recv_timeout(LIMIT).expect("the patch pauses");
            meanwhile();
            let_go.send(()).expect("the patch waits");
        });
        session.patch(patch).unwrap();
    });
}

#[test]
fn a_value_stored_while_a_node_is_built_again_is_not_lost() {
    let (session, mut offline) = session();
    let song = |settings| (built(1, settings), wire(level(1), Speakers));
    session.patch(song('a')).unwrap();
    assert_eq!(render_value(&mut offline), 2.0);
    let before = handle(&session, 1);
    patch_and_meanwhile(&session, song('a'), song('b'), move || {
        before.store(Gain::new(7.0));
    });
    assert_eq!(load(&session, 1), 7.0);
    assert_eq!(render_value(&mut offline), 7.0);
}

#[test]
fn a_rebuilt_node_given_a_parameter_of_the_apps_shares_it_with_the_old_one() {
    let (session, mut offline) = session();
    session
        .patch((built(1, 'a'), wire(level(1), Speakers)))
        .unwrap();
    let before = handle(&session, 1);
    before.store(Gain::new(7.0));
    let apps = Param::new(Gain::new(2.0));
    let again = (built_with(1, 'b', &apps), wire(level(1), Speakers));
    session.patch(again).unwrap();
    assert_eq!(apps.load().get(), 7.0, "it follows the old one");
    apps.store(Gain::new(3.0));
    assert_eq!(render_value(&mut offline), 3.0);
    before.store(Gain::new(4.0));
    assert_eq!(apps.load().get(), 4.0);
}

#[test]
fn a_refused_patch_shares_nothing() {
    let (session, _offline) = session();
    session.patch(built(1, 'a')).unwrap();
    let before = handle(&session, 1);
    before.store(Gain::new(7.0));
    let apps = Param::new(Gain::new(2.0));
    let bad = wire(level(1).output(5), Speakers);
    let refused = session.patch((built_with(1, 'b', &apps), bad, saved_level(1, 9.0)));
    assert!(matches!(refused, Err(PatchError::MissingOutput { .. })));
    assert_eq!(before.load().get(), 7.0);
    apps.store(Gain::new(3.0));
    assert_eq!(before.load().get(), 7.0, "the app's follows nothing");
    before.store(Gain::new(4.0));
    assert_eq!(apps.load().get(), 3.0);
}

#[test]
fn two_new_nodes_given_one_parameter_play_the_first_ones_value() {
    let (session, _offline) = session();
    session.patch((built(1, 'a'), built(2, 'a'))).unwrap();
    handle(&session, 1).store(Gain::new(5.0));
    handle(&session, 2).store(Gain::new(6.0));
    let apps = Param::new(Gain::new(2.0));
    session
        .patch((built_with(1, 'b', &apps), built_with(2, 'b', &apps)))
        .unwrap();
    assert_eq!(apps.load().get(), 5.0);
    assert_eq!((load(&session, 1), load(&session, 2)), (5.0, 5.0));
}

/// After a rebuild, the app's parameter follows a cell that plays: a node that is given it later
/// must not write into it, also in a patch that is refused.
#[test]
fn a_parameter_that_follows_a_running_one_is_not_written() {
    let (session, _offline) = session();
    let apps = Param::new(Gain::new(2.0));
    session.patch((built(1, 'a'), built(3, 'a'))).unwrap();
    session
        .patch((built_with(1, 'b', &apps), built(3, 'a')))
        .unwrap();
    // Built once more without it: the node plays a handle of its own, on the cell that the app's
    // follows.
    session.patch((built(1, 'c'), built(3, 'a'))).unwrap();
    apps.store(Gain::new(7.0));
    handle(&session, 3).store(Gain::new(9.0));
    let both = || (built(1, 'c'), built_with(3, 'b', &apps));
    let bad = wire(level(1).output(5), Speakers);
    let refused = session.patch((both(), bad, saved_level(3, 8.0)));
    assert!(matches!(refused, Err(PatchError::MissingOutput { .. })));
    assert_eq!(load(&session, 1), 7.0);
    session.patch(both()).unwrap();
    assert_eq!((load(&session, 1), load(&session, 3)), (7.0, 7.0));
}

/// The parameter of a new node is not running while the patch is planned, and follows the old
/// node's cell after: the value of the patch for it is stored all the same.
#[test]
fn a_value_for_a_new_node_counts_where_its_parameter_comes_to_follow() {
    let (session, mut offline) = session();
    session
        .patch((built(1, 'a'), wire(level(1), Speakers)))
        .unwrap();
    let apps = Param::new(Gain::new(2.0));
    let patch = (
        built_with(1, 'b', &apps),
        built_with(3, 'a', &apps),
        wire(level(1), Speakers),
    );
    session.patch((patch, saved_level(3, 9.0))).unwrap();
    assert_eq!(render_value(&mut offline), 9.0);
}

/// A cell of a bank has no store that looks first, and gets the value of a patch all the same.
#[test]
fn a_value_is_stored_in_a_running_cell_of_a_bank() {
    let (session, mut offline) = session();
    let of_bank = || {
        node(level(1), (), |()| {
            let (cells, _writes) = bank([2.0]);
            Level::with_level(cells.param::<Gain>(0).expect("there is one"))
        })
    };
    let song = || (of_bank(), wire(level(1), Speakers));
    session.patch(song()).unwrap();
    session.patch((song(), saved_level(1, 5.0))).unwrap();
    assert_eq!(render_value(&mut offline), 5.0);
    // A value that the user sets while the patch runs stays, here too.
    let knob = handle(&session, 1);
    let other = turning(2, 'a', &knob, 7.0);
    session.patch((song(), other, saved_level(1, 3.0))).unwrap();
    assert_eq!(render_value(&mut offline), 7.0);
}
