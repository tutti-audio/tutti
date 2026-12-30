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
    assert_eq!(apps.load().get(), 2.0, "a refused patch moves nothing");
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

/// Builds `level(1)` again with `again`, which cannot share its parameter, while the old handle
/// goes from 5 to `moved_to`. Returns what the node plays after.
fn rebuilt_without_sharing(
    again: Patch<TestId, TestSample>,
    moved_to: f64,
    values: Option<f64>,
) -> f32 {
    let (session, mut offline) = session();
    let wired = || wire(level(1), Speakers);
    session.patch((built(1, 'a'), wired())).unwrap();
    let knob = handle(&session, 1);
    knob.store(Gain::new(5.0));
    // Built after `level(1)`: the move comes between the copy and the send.
    let other = turning(2, 'a', &knob, moved_to);
    let patch = (again, other, wired());
    match values {
        Some(value) => session.patch((patch, saved_level(1, value))),
        None => session.patch(patch),
    }
    .unwrap();
    render_value(&mut offline)
}

fn in_a_new_bank() -> Patch<TestId, TestSample> {
    node(level(1), 'b', |_| {
        let (cells, _writes) = bank([2.0]);
        Level::with_level(cells.param::<Gain>(0).expect("there is one"))
    })
}

/// A parameter of the app's that another of its own follows.
fn followed() -> (Patch<TestId, TestSample>, Param<Gain>) {
    let apps = Param::new(Gain::new(2.0));
    let follower = Param::new(Gain::new(2.0));
    follower.share_with(&apps).unwrap();
    (built_with(1, 'b', &apps), follower)
}

/// A parameter of the app's that follows another of its own.
fn following() -> Patch<TestId, TestSample> {
    let root = Param::new(Gain::new(2.0));
    let apps = Param::new(Gain::new(2.0));
    apps.share_with(&root).unwrap();
    built_with(1, 'b', &apps)
}

#[test]
fn a_move_reaches_a_rebuilt_parameter_in_a_bank() {
    assert_eq!(rebuilt_without_sharing(in_a_new_bank(), 7.0, None), 7.0);
}

#[test]
fn a_move_reaches_a_rebuilt_parameter_that_others_follow() {
    let (again, follower) = followed();
    assert_eq!(rebuilt_without_sharing(again, 7.0, None), 7.0);
    assert_eq!(follower.load().get(), 7.0);
}

#[test]
fn a_move_reaches_a_rebuilt_parameter_that_follows_another() {
    assert_eq!(rebuilt_without_sharing(following(), 7.0, None), 7.0);
}

/// Where the parameter cannot share, the patch's value stays unless the old one has moved.
#[test]
fn a_patch_value_stays_in_a_parameter_that_cannot_share_unless_the_old_one_moved() {
    for (moved_to, played) in [(5.0, 3.0), (7.0, 7.0)] {
        for again in [in_a_new_bank(), followed().0, following()] {
            let value = rebuilt_without_sharing(again, moved_to, Some(3.0));
            assert_eq!(value, played, "moved to {moved_to}");
        }
    }
}

/// Builds `level(1)` and `level(2)`, moves the second to 6, and builds both again with one
/// parameter of the app's, which another follows if `is_followed`. Returns its value.
fn two_rebuilt_on_one_param(is_followed: bool, values: Option<u32>) -> f64 {
    let (session, _offline) = session();
    session.patch((built(1, 'a'), built(2, 'a'))).unwrap();
    handle(&session, 2).store(Gain::new(6.0));
    let apps = Param::new(Gain::new(2.0));
    let follower = Param::new(Gain::new(2.0));
    if is_followed {
        follower.share_with(&apps).unwrap();
    }
    let patch = (built_with(1, 'b', &apps), built_with(2, 'b', &apps));
    match values {
        Some(id) => session.patch((patch, saved_level(id, 9.0))),
        None => session.patch(patch),
    }
    .unwrap();
    apps.load().get()
}

#[test]
fn two_rebuilt_nodes_on_one_parameter_play_the_first_ones_value() {
    for is_followed in [false, true] {
        let value = two_rebuilt_on_one_param(is_followed, None);
        assert_eq!(value, 2.0, "followed: {is_followed}");
    }
}

#[test]
fn a_patch_value_for_either_of_two_rebuilt_nodes_on_one_parameter_stays() {
    for is_followed in [false, true] {
        for id in [1, 2] {
            let value = two_rebuilt_on_one_param(is_followed, Some(id));
            assert_eq!(value, 9.0, "followed: {is_followed}, the value for {id}");
        }
    }
}

#[test]
fn a_parameter_with_another_first_value_is_not_set_by_an_old_handle() {
    let (session, mut offline) = session();
    session
        .patch((built(1, 'a'), wire(level(1), Speakers)))
        .unwrap();
    let before = handle(&session, 1);
    before.store(Gain::new(7.0));
    let apps = Param::new(Gain::new(5.0));
    session
        .patch((built_with(1, 'b', &apps), wire(level(1), Speakers)))
        .unwrap();
    assert_eq!(render_value(&mut offline), 5.0);
    before.store(Gain::new(4.0));
    assert_eq!(apps.load().get(), 5.0);
    assert_eq!(render_value(&mut offline), 5.0);
}

/// Two ids of a patch have a value for one parameter: the one that comes first counts, also where it
/// is stored in a parameter that runs, and whatever the order of the values.
#[test]
fn of_two_values_for_one_parameter_the_first_ids_counts() {
    for (first, second) in [(1, 2), (2, 1)] {
        let (session, _offline) = session();
        let apps = Param::new(Gain::new(2.0));
        let both = |settings| {
            (
                built_with(1, settings, &apps),
                built_with(2, settings, &apps),
            )
        };
        let value = |id| saved_level(id, f64::from(id) * 10.0);
        // New nodes, then nodes that run.
        for settings in ['a', 'a', 'b'] {
            session
                .patch((both(settings), value(first), value(second)))
                .unwrap();
            assert_eq!(apps.load().get(), 10.0, "{settings}");
            apps.store(Gain::new(2.0));
        }
    }
}
