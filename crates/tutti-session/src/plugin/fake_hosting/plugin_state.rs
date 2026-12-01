//! A plugin's saved state and its restore over a fake plugin: what the plugin
//! was sent, the note a landed restore leaves for the next update, and what a
//! call in this process is bounded by.

use std::sync::Arc;

use tutti_buffers::ChannelLayout;
use tutti_fixtures::block_on;
use tutti_graph::{ForkByClone, NodeKey};
use tutti_nodes::testing::Const;
use tutti_plugin_host::{PluginControls, PluginHandle};
use tutti_plugin_types::fake::{Call, FakePlugin};
use tutti_plugin_types::{PluginRef, PluginTail, StateUse};
use tutti_units::{SampleRate, Samples};

use super::{Inert, host, host_served};

use crate::plugin::PluginSignal;
use crate::{AnyPlugin, Key, OtherPeer, PeerState, Saved, Session};

fn handle() -> (PluginHandle, FakePlugin) {
    let (fake, loaded) = FakePlugin::new();
    (handle_over(Inert::answering(loaded)), fake)
}

fn handle_over(backend: Inert) -> PluginHandle {
    PluginHandle::in_process(
        Arc::new(backend),
        tutti_plugin_types::PluginDescriptor::new("", tutti_plugin_types::PluginClass::Unknown),
        Default::default(),
        Default::default(),
    )
}

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .outputs(ChannelLayout::STEREO)
        .sample_rate(SampleRate::DEFAULT)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("an offline session builds")
}

fn plugin() -> PluginRef {
    PluginRef::file("fake.clap")
}

/// A session with a fake plugin hosted at a node.
fn hosted() -> (Session, Key<AnyPlugin>, FakePlugin) {
    let mut s = session();
    let (handle, fake) = handle();
    let node = s.graph().add(ForkByClone(Const::mono(0.0)));
    let key = host(&mut s, node, handle, plugin());
    s.commit();
    (s, key, fake)
}

/// How many refreshes of the parameter values wait at `node`.
fn refreshes(s: &Session, node: Key<AnyPlugin>) -> usize {
    let node: NodeKey = node.erase();
    let hosted = s.graph.plugins.get(&node).expect("hosted");
    let waiting = hosted.notices.lock();
    waiting
        .iter()
        .filter(|signal| matches!(signal, PluginSignal::Refresh(_)))
        .count()
}

/// A saved state of `plugin` with nothing pending.
fn saved_of(plugin: PluginRef, bytes: Vec<u8>) -> Saved {
    Saved::new(PeerState::of_plugin(plugin, bytes))
}

/// The restore of `saved` into the plugin at `node`.
fn restore(
    s: &Session,
    node: Key<AnyPlugin>,
    saved: Saved,
) -> Result<crate::RestoreState, OtherPeer> {
    let hosted = s.graph.plugins.get(&node.erase()).expect("hosted");
    s.restoring(node.erase(), hosted, saved)
}

/// Lands what the plugin loops sent: the notes of restores that took.
fn land(s: &mut Session) {
    s.land_arrivals(&mut Vec::new());
}

/// **A save and a restore carry the bytes both ways, and restores landed
/// before an update queue one read of the parameters.** The bytes of a state
/// restored are the bytes the plugin is sent, a save reads what the plugin then
/// holds, and nothing is queued until the update lands the note.
#[test]
fn a_restored_state_reaches_the_plugin_and_lands_one_read() {
    let (mut s, node, fake) = hosted();
    let state = saved_of(plugin(), vec![1, 2, 3, 4, 5]);

    for _ in 0..2 {
        let restoring = restore(&s, node, state.clone()).unwrap();
        assert_eq!(block_on(restoring), Ok(()));
    }
    assert!(fake.calls().contains(&Call::LoadState(5)));
    assert_eq!(
        refreshes(&s, node),
        0,
        "nothing is queued before the update"
    );
    land(&mut s);
    assert_eq!(refreshes(&s, node), 1, "two notes, one read");

    let hosted = s.graph.plugins.get(&node.erase()).unwrap();
    let saved = block_on(s.saving(hosted, StateUse::Project)).unwrap();
    assert_eq!(saved.state().bytes(), state.state().bytes());
}

/// **A state of another plugin is refused at the call and nothing is sent.**
#[test]
fn a_state_of_another_plugin_sends_nothing() {
    let (s, node, fake) = hosted();
    let foreign = saved_of(PluginRef::file("other.clap"), vec![9]);
    assert!(restore(&s, node, foreign).is_err());
    assert!(!fake.calls().iter().any(|c| matches!(c, Call::LoadState(_))));
}

/// Replaces the plugin at `node` with a new fake, as a crash recovery or a swap
/// does: the record takes another handle, so the outgoing instance is not the
/// node's.
fn replace(s: &mut Session, node: Key<AnyPlugin>) -> FakePlugin {
    let (replacement, fake) = handle();
    let (controls, _) =
        PluginControls::new(Samples::new(0), PluginTail::default(), SampleRate::SR_48K);
    let outgoing = s
        .graph
        .plugins
        .get_mut(&node.erase())
        .unwrap()
        .replace_hosted(replacement, (*controls).clone(), plugin());
    drop(outgoing);
    fake
}

/// **A note of a restore lands nowhere once its node was removed or its plugin
/// replaced**: the new plugin is not asked to read its parameters.
#[test]
fn a_note_of_a_removed_node_or_a_replaced_plugin_lands_nowhere() {
    let (mut s, node, _fake) = hosted();
    let restoring = restore(&s, node, saved_of(plugin(), vec![1])).unwrap();
    assert_eq!(block_on(restoring), Ok(()));
    let _new = replace(&mut s, node);
    land(&mut s);
    assert_eq!(
        refreshes(&s, node),
        0,
        "the replaced plugin's note is dropped"
    );

    let restoring = restore(&s, node, saved_of(plugin(), vec![2])).unwrap();
    assert_eq!(block_on(restoring), Ok(()));
    s.graph().remove(node).unwrap();
    land(&mut s);
    assert!(!s.graph.plugins.contains_key(&node.erase()));
}

/// **A call on a plugin in this process is due at the state timeout after it
/// was asked, and a plugin in a server has no deadline here** (the bridge's
/// is its own): the instant is sampled around the call, so it is pinned
/// whatever the clock reads.
#[test]
fn a_call_in_process_is_due_at_the_state_timeout_after_it_was_asked() {
    let (s, node, _fake) = hosted();
    let hosted = s.graph.plugins.get(&node.erase()).unwrap();
    let state = hosted.timeouts().state;
    let before = tutti_platform::Instant::now();
    let save = s.saving(hosted, StateUse::Project);
    let after = tutti_platform::Instant::now();
    let due = save.call.race.deadline.as_ref().expect("in process").at;
    assert!(before + state <= due && due <= after + state, "{due:?}");

    let mut s = session();
    let node = s.graph().add(ForkByClone(Const::mono(0.0)));
    let key = host_served(&mut s, node, handle().0, plugin());
    let hosted = s.graph.plugins.get(&key.erase()).unwrap();
    assert!(
        s.saving(hosted, StateUse::Project)
            .call
            .race
            .deadline
            .is_none()
    );
}

/// A session whose fake plugin's backend answers parameter writes as `refuse`
/// says, with the backend's cells to read and move.
fn hosted_answering() -> (Session, Key<AnyPlugin>, Inert) {
    let mut s = session();
    let (_fake, loaded) = FakePlugin::new();
    let backend = Inert::answering(loaded);
    let cells = Inert {
        dropped_on: Arc::clone(&backend.dropped_on),
        refuse: Arc::clone(&backend.refuse),
        sent: Arc::clone(&backend.sent),
        plugin: None,
        route: Default::default(),
    };
    let node = s.graph().add(ForkByClone(Const::mono(0.0)));
    let key = host(&mut s, node, handle_over(backend), plugin());
    s.commit();
    (s, key, cells)
}

/// **A replayed write is a write like any other: one the plugin refuses as
/// undeclared (a rescan dropped the parameter between the save and the restore)
/// raises `ParamUndeclared` once.**
#[test]
fn a_replayed_write_the_plugin_refuses_as_undeclared_is_told_once() {
    use std::sync::atomic::Ordering::SeqCst;
    let (mut s, key, cells) = hosted_answering();
    let id = tutti_units::ParamId::new(7);
    cells.refuse.store(Inert::UNDECLARED, SeqCst);
    let saved = Saved::with_pending(
        PeerState::of_plugin(plugin(), vec![1]),
        vec![(id, tutti_units::Normalized::of(0.5))],
    );
    assert_eq!(block_on(restore(&s, key, saved).unwrap()), Ok(()));
    let mut told = 0;
    for _ in 0..3 {
        told += super::update_raw(&mut s, None)
            .into_iter()
            .filter(|e| {
                matches!(e, crate::SessionEvent::Plugin(p)
                    if matches!(p.change, crate::PluginChange::ParamUndeclared { id: got } if got == id))
            })
            .count();
    }
    assert_eq!(told, 1);
}

/// **A replayed write the plugin did not answer for is owed and sent again at
/// the next phase**, once.
#[test]
fn a_replayed_write_the_plugin_did_not_answer_for_is_owed_and_sent_again() {
    use std::sync::atomic::Ordering::SeqCst;
    let (mut s, key, cells) = hosted_answering();
    let id = tutti_units::ParamId::new(7);
    let value = tutti_units::Normalized::of(0.5);
    cells.refuse.store(Inert::UNANSWERED, SeqCst);
    let saved = Saved::with_pending(PeerState::of_plugin(plugin(), vec![1]), vec![(id, value)]);
    assert_eq!(block_on(restore(&s, key, saved).unwrap()), Ok(()));
    let _ = s.update();
    assert!(cells.sent.lock().is_empty(), "no answer yet");
    cells.refuse.store(Inert::TAKES, SeqCst);
    let _ = s.update();
    assert_eq!(*cells.sent.lock(), [(id, value)]);
    let _ = s.update();
    assert_eq!(cells.sent.lock().len(), 1, "owed once");
}

/// **A restore whose future was dropped at once still has its follow-up when
/// the plugin's answer arrives**: the call was sent, so the plugin loaded the
/// state, and the session sends the state's pending writes (the plugin holds
/// their exact values), whatever became of the future. The follow-up is the
/// plugin inbox's, run by the update that finds the answer.
#[test]
fn a_dropped_restore_still_sends_its_pending_writes() {
    use std::sync::atomic::Ordering::SeqCst;
    let (mut s, key, cells) = hosted_answering();
    let id = tutti_units::ParamId::new(7);
    let value = tutti_units::Normalized::of(0.625);
    cells.refuse.store(Inert::TAKES, SeqCst);
    let saved = Saved::with_pending(PeerState::of_plugin(plugin(), vec![1]), vec![(id, value)]);
    drop(restore(&s, key, saved).unwrap());
    // The follow-up task has the plugin's answer; the update lands it.
    super::await_tasks(&s);
    let _ = s.update();
    assert_eq!(
        *cells.sent.lock(),
        [(id, value)],
        "the pending write, exactly"
    );
}
