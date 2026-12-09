//! A plugin's saved state and its restore over a fake plugin: what the plugin
//! was sent, the note a landed restore leaves for the next update, and what a
//! call in this process is bounded by.

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{ForkByClone, Node, NodeKey};
use tutti_node_contract::Direct;
use tutti_nodes::testing::Const;
use tutti_plugin_host::{PluginControls, PluginHandle};
use tutti_plugin_types::fake::{Call, FakePlugin};
use tutti_plugin_types::{PluginRef, PluginTail, StateUse};
use tutti_units::{SampleRate, Samples};

use super::{Served, host, host_served, load_fake_node};

use crate::plugin::PluginSignal;
use crate::{AnyPlugin, Key, OtherPeer, PeerState, Saved, Session, Target};

/// A fake plugin loaded in process for `s`: its handle, its knobs and the node
/// that renders it.
fn handle(s: &Session) -> (PluginHandle, FakePlugin, Direct<dyn Node>) {
    handle_declaring(s, &[])
}

/// [`handle`], the plugin declaring `parameters` (id, read-only) before it is
/// opened.
fn handle_declaring(
    s: &Session,
    parameters: &[(tutti_units::ParamId, bool)],
) -> (PluginHandle, FakePlugin, Direct<dyn Node>) {
    let (fake, loaded) = FakePlugin::new();
    fake.declare(parameters);
    let (handle, unit) = load_fake_node(s, &loaded);
    (handle, fake, unit)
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
    let (s, key, fake, _unit) = hosted_rendering();
    (s, key, fake)
}

/// [`hosted`], and the node that renders the plugin.
fn hosted_rendering() -> (Session, Key<AnyPlugin>, FakePlugin, Direct<dyn Node>) {
    hosted_declaring(&[])
}

/// [`hosted_rendering`] over a plugin that declares `parameters`.
fn hosted_declaring(
    parameters: &[(tutti_units::ParamId, bool)],
) -> (Session, Key<AnyPlugin>, FakePlugin, Direct<dyn Node>) {
    let mut s = session();
    let (handle, fake, unit) = handle_declaring(&s, parameters);
    let node = s.graph.add(ForkByClone(Const::mono(0.0)));
    let key = host(&mut s, node, handle, plugin());
    s.commit();
    (s, key, fake, unit)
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
) -> Result<crate::PluginCall<(), tutti_plugin_types::StateError>, OtherPeer> {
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
        assert_eq!(
            tutti_fixtures::block_on_between(restoring, || s
                .plugins
                .run_main_work(Some(tutti_fixtures::main_thread()))),
            Ok(())
        );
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
    let saved =
        tutti_fixtures::block_on_between(s.saving(node.erase(), hosted, StateUse::Project), || {
            s.plugins.run_main_work(Some(tutti_fixtures::main_thread()))
        })
        .unwrap();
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
    let (replacement, fake, _unit) = handle(s);
    let (controls, _) =
        PluginControls::new(Samples::new(0), PluginTail::default(), SampleRate::SR_48K);
    let outgoing = s.graph.plugins.get_mut(&node.erase()).unwrap().replace(
        replacement,
        (*controls).clone(),
        plugin(),
        crate::plugin::Hosted::InProcess,
    );
    drop(outgoing);
    fake
}

/// **A note of a restore lands nowhere once its node was removed or its plugin
/// replaced**: the new plugin is not asked to read its parameters.
#[test]
fn a_note_of_a_removed_node_or_a_replaced_plugin_lands_nowhere() {
    let (mut s, node, _fake) = hosted();
    let restoring = restore(&s, node, saved_of(plugin(), vec![1])).unwrap();
    assert_eq!(
        tutti_fixtures::block_on_between(restoring, || s
            .plugins
            .run_main_work(Some(tutti_fixtures::main_thread()))),
        Ok(())
    );
    let _new = replace(&mut s, node);
    land(&mut s);
    assert_eq!(
        refreshes(&s, node),
        0,
        "the replaced plugin's note is dropped"
    );

    let restoring = restore(&s, node, saved_of(plugin(), vec![2])).unwrap();
    assert_eq!(
        tutti_fixtures::block_on_between(restoring, || s
            .plugins
            .run_main_work(Some(tutti_fixtures::main_thread()))),
        Ok(())
    );
    s.graph.remove(node).unwrap();
    land(&mut s);
    assert!(!s.graph.plugins.contains_key(&node.erase()));
}

/// **A call on a plugin in this process is due at the state timeout after the
/// call is made, measured from the clock at the call and not from the phase
/// clock's last reading, and a plugin in a server has no deadline here** (the
/// bridge's is its own).
#[test]
fn a_calls_limit_is_measured_from_the_call_not_from_the_last_phase_reading() {
    let (mut s, node, fake) = hosted();
    let state = s.graph.plugins.get(&node.erase()).unwrap().timeouts().state;
    s.plugins.now = tutti_platform::Instant::now()
        .checked_sub(state * 2)
        .expect("the clock holds an instant before the limit");

    let before = tutti_platform::Instant::now();
    let hosted = s.graph.plugins.get(&node.erase()).unwrap();
    let save = s.saving(node.erase(), hosted, StateUse::Project);
    let due = save
        .call
        .race
        .limit
        .as_ref()
        .expect("in process")
        .at
        .instant()
        .expect("a limit the clock holds");
    assert!(due >= before + state, "the limit starts at the call");
    drop(save);

    fake.with_state(vec![3]);
    let saved = save_and_await(&s, node, StateUse::Project).expect("a healthy plugin answers");
    assert_eq!(saved.state().bytes(), [3]);
    let restored = restore(&s, node, saved_of(plugin(), vec![4])).unwrap();
    tutti_fixtures::block_on_between(restored, || {
        s.plugins.run_main_work(Some(tutti_fixtures::main_thread()))
    })
    .expect("a healthy plugin restores");

    let mut s = session();
    let served = Served::new();
    let node = s.graph.add(ForkByClone(Const::mono(0.0)));
    let key = host_served(&mut s, node, served.handle.clone(), plugin());
    let hosted = s.graph.plugins.get(&key.erase()).unwrap();
    assert!(
        s.saving(key.erase(), hosted, StateUse::Project)
            .call
            .race
            .limit
            .is_none()
    );
}

/// **A replayed write is a write like any other: one the plugin refuses as
/// undeclared (a rescan dropped the parameter between the save and the restore)
/// raises `ParamUndeclared` once.** The fake declares no parameter, so the
/// write of id 7 is refused by name.
#[test]
fn a_replayed_write_the_plugin_refuses_as_undeclared_is_told_once() {
    let (mut s, key, _fake) = hosted();
    let id = tutti_units::ParamId::new(7);
    let saved = Saved::with_pending(
        PeerState::of_plugin(plugin(), vec![1]),
        vec![(id, tutti_units::Normalized::of(0.5))],
    );
    assert_eq!(
        tutti_fixtures::block_on_between(restore(&s, key, saved).unwrap(), || s
            .plugins
            .run_main_work(Some(tutti_fixtures::main_thread()))),
        Ok(())
    );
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

/// **A restore whose future was dropped at once still has its follow-up when
/// the plugin's answer arrives**: the call was sent, so the plugin loaded the
/// state, and the session sends the state's pending writes (the plugin holds
/// their exact values), whatever became of the future. The follow-up is the
/// plugin inbox's, run by the update that finds the answer.
#[test]
fn a_dropped_restore_still_sends_its_pending_writes() {
    let id = tutti_units::ParamId::new(7);
    let (mut s, key, fake, mut unit) = hosted_declaring(&[(id, false)]);
    let value = tutti_units::Normalized::of(0.625);
    let saved = Saved::with_pending(PeerState::of_plugin(plugin(), vec![1]), vec![(id, value)]);
    drop(restore(&s, key, saved).unwrap());
    // The follow-up task has the plugin's answer; the update lands it.
    super::await_tasks(&s);
    let _ = super::update_raw(&mut s, None);
    unit.block();
    let took: Vec<_> = fake
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::BlockParam(got, v) => Some((got, v)),
            _ => None,
        })
        .collect();
    assert_eq!(took, [(id, value)], "the pending write, exactly");
}

/// **A replayed write the plugin did not answer for is owed, and sent again at
/// the next phase.** The restore's state holds a write of a parameter the
/// server lists; its table of the plugin's parameters is being read again when
/// the write is replayed, so the write is unanswered. Once the server answers it
/// is sent, and nothing is counted as refused.
#[test]
fn a_replayed_write_the_plugin_did_not_answer_for_is_owed_and_sent_again() {
    let mut s = session();
    let served = Served::new();
    let node = s.graph.add(ForkByClone(Const::mono(0.0)));
    let key = host_served(&mut s, node, served.handle.clone(), plugin());
    let id = tutti_units::ParamId::new(tutti_plugin::testing::PARAMS[0]);
    let value = tutti_units::Normalized::of(0.5);
    let sent = || {
        let saved = tutti_fixtures::block_on(served.handle.save_state(StateUse::Project))
            .expect("the served plugin answers")
            .expect("the served plugin saves");
        saved
            .pending
            .into_iter()
            .filter(|(got, _)| *got == id)
            .collect::<Vec<_>>()
    };
    let saved = Saved::with_pending(PeerState::of_plugin(plugin(), vec![1]), vec![(id, value)]);
    assert_eq!(
        tutti_fixtures::block_on_between(restore(&s, key, saved).unwrap(), || s
            .plugins
            .run_main_work(Some(tutti_fixtures::main_thread()))),
        Ok(())
    );
    served.drop_link();
    let _ = super::update_raw(&mut s, None);
    assert!(sent().is_empty(), "no answer yet");
    served.restore_link();
    let _ = super::update_raw(&mut s, None);
    assert_eq!(sent(), [(id, value)]);
    assert_eq!(s.plugin_view(key).unwrap().losses().refused, 0);
}

/// A session with a served plugin at a node whose parameters are read, and
/// that parameter.
fn served_with_params() -> (Session, Key<AnyPlugin>, Served, tutti_units::ParamId) {
    let mut s = session();
    let served = Served::new();
    let node = s.graph.add(ForkByClone(Const::mono(0.0)));
    let key = host_served(&mut s, node, served.handle.clone(), plugin());
    s.commit();
    settle(&mut s);
    let id = tutti_units::ParamId::new(tutti_plugin::testing::PARAMS[0]);
    (s, key, served, id)
}

/// An update, the wait for the plugin's tasks, and an update that lands them.
fn settle(s: &mut Session) {
    let _ = super::update_raw(s, None);
    super::await_tasks(s);
    let _ = super::update_raw(s, None);
}

/// Writes 0.8 to `id` while the plugin gives no answer for it, which owes it,
/// then lets the plugin answer again, runs `act` before the session's next
/// update, and updates.
fn owed_across(
    s: &mut Session,
    key: Key<AnyPlugin>,
    served: &Served,
    id: tutti_units::ParamId,
    act: impl FnOnce(&mut Session),
) {
    served.drop_link();
    s.set(key.param(id).to(tutti_units::Normalized::of(0.8)))
        .unwrap();
    served.restore_link();
    act(s);
    // The second settle sends again what the read after a landing owed.
    settle(s);
    settle(s);
}

/// **A restore ends the epoch of the writes owed at the call** (state.load#1,
/// fund.wanted#6): a value the plugin did not answer for, written before the
/// restore, is the old state's and is never sent.
#[test]
fn a_restore_forgets_the_writes_owed_before_it() {
    let (mut s, key, served, id) = served_with_params();
    owed_across(&mut s, key, &served, id, |s| {
        let restoring = restore(s, key, saved_of(plugin(), vec![1])).unwrap();
        assert_eq!(tutti_fixtures::block_on(restoring), Ok(()));
        land(s);
    });
    assert_eq!(
        served.writes_received(id),
        0,
        "the old epoch's write is forgotten"
    );
}

/// **A restore the client refused leaves the writes owed owed**: it never
/// reached the plugin, so the plugin still holds the values they were written
/// against and the next update sends them.
#[test]
fn a_restore_refused_at_the_call_leaves_the_writes_owed_owed() {
    let (mut s, key, served, id) = served_with_params();
    owed_across(&mut s, key, &served, id, |s| {
        let over = vec![0u8; tutti_plugin_types::MAX_STATE_BYTES + 1];
        let restoring = restore(s, key, saved_of(plugin(), over)).unwrap();
        assert!(matches!(
            tutti_fixtures::block_on(restoring),
            Err(crate::PeerError::Refused(
                tutti_plugin_types::StateError::TooLarge { .. }
            ))
        ));
        land(s);
    });
    assert_eq!(served.writes_received(id), 1, "sent once, after the update");
}

/// **A sent preset load ends the epoch at the call, as a sent restore does**
/// (fund.wanted#6): a value the plugin did not answer for, written before the
/// load, is the old preset's and is never sent; a write made after the call is
/// of the new epoch and is sent.
#[test]
fn a_sent_preset_load_ends_the_epoch_of_the_writes_owed_before_it() {
    let (mut s, key, served, id) = served_with_params();
    owed_across(&mut s, key, &served, id, |s| {
        let hosted = s.graph.plugins.get(&key.erase()).unwrap();
        let loading = s.loading_preset(
            key.erase(),
            hosted,
            &tutti_plugin_types::PresetId::Location("/x.preset".into()),
        );
        s.set(key.param(id).to(tutti_units::Normalized::of(0.3)))
            .unwrap();
        assert_eq!(tutti_fixtures::block_on(loading), Ok(()));
        land(s);
    });
    assert_eq!(
        served.writes_received(id),
        1,
        "only the write made after the call is sent"
    );
}

/// **A restore in flight when its node is removed answers `Released`, never
/// `Disconnected`, whichever of the two teardowns comes first**: the removal
/// (the record's gate ends before its plugin drops) or the plugin's link ending
/// with the restore held. The served plugin answers no state load until
/// released, so the restore stays in flight.
#[test]
fn a_restore_in_flight_when_the_node_is_removed_is_released_in_either_order() {
    for link_ends_first in [false, true] {
        let (release, held) = std::sync::mpsc::channel();
        let served = Served::over(tutti_plugin::testing::rig_control_held(held));
        let mut s = session();
        let node = s.graph.add(ForkByClone(Const::mono(0.0)));
        let key = host_served(&mut s, node, served.handle.clone(), plugin());
        s.commit();
        let asked = restore(&s, key, saved_of(plugin(), vec![1])).unwrap();
        if link_ends_first {
            drop(release);
            drop(served);
            s.remove(key.erase()).unwrap();
        } else {
            s.remove(key.erase()).unwrap();
            drop(release);
            drop(served);
        }
        assert_eq!(
            tutti_fixtures::block_on(asked),
            Err(crate::PeerError::Released),
            "the link ended first: {link_ends_first}"
        );
    }
}

/// Saves the plugin at `node` for `state_use` and awaits the answer.
fn save_and_await(
    s: &Session,
    node: Key<AnyPlugin>,
    state_use: StateUse,
) -> Result<Saved, crate::PeerError<tutti_plugin_types::StateError>> {
    let saving = {
        let hosted = s.graph.plugins.get(&node.erase()).expect("hosted");
        s.saving(node.erase(), hosted, state_use)
    };
    tutti_fixtures::block_on_between(saving, || {
        s.plugins.run_main_work(Some(tutti_fixtures::main_thread()))
    })
}

/// The bytes of the plugin's last good state, and when it was taken.
fn last_good(s: &Session, node: Key<AnyPlugin>) -> Option<(Vec<u8>, tutti_platform::Instant)> {
    let view = s.plugin_view(node).expect("hosted");
    view.state()
        .last_good()
        .map(|good| (good.saved.state().bytes().to_vec(), good.taken))
}

/// **An app's project save that resolved `Ok` becomes the plugin's last good
/// state, taken at the phase clock when the save was asked** (state.last#1).
#[test]
fn a_project_save_answered_ok_becomes_the_last_good_state() {
    let (mut s, node, fake) = hosted();
    fake.with_state(vec![7, 7]);
    assert_eq!(last_good(&s, node), None);
    let saved = save_and_await(&s, node, StateUse::Project).unwrap();
    land(&mut s);
    let (bytes, taken) = last_good(&s, node).expect("the save fed the capture");
    assert_eq!(bytes, saved.state().bytes());
    assert_eq!(bytes, vec![7, 7]);
    assert_eq!(
        taken, s.plugins.now,
        "dated with the phase clock at its ask"
    );
}

/// Asks a Project save of the plugin at `node`, sent now.
fn ask_save(s: &Session, node: Key<AnyPlugin>) -> crate::SaveState {
    let hosted = s.graph.plugins.get(&node.erase()).expect("hosted");
    s.saving(node.erase(), hosted, StateUse::Project)
}

/// **A slow periodic capture asked before an app's save never replaces it**,
/// whatever order the answers land in (state.last#1).
#[test]
fn a_periodic_capture_asked_before_a_save_does_not_replace_it() {
    let (mut s, node, fake) = hosted();
    fake.with_state(vec![9]);
    let hosted = s.graph.plugins.get(&node.erase()).expect("hosted");
    let (token, periodic) = (
        std::sync::Arc::clone(&hosted.snapshot_token),
        hosted.ask(s.plugins.now),
    );
    let saving = ask_save(&s, node);
    let saved = tutti_fixtures::block_on_between(saving, || {
        s.plugins.run_main_work(Some(tutti_fixtures::main_thread()))
    })
    .unwrap();
    land(&mut s);
    assert!(!s.land_snapshot(
        node.erase(),
        &token,
        periodic,
        Ok(tutti_plugin_types::PluginState::new(vec![1])),
    ));
    let (bytes, _) = last_good(&s, node).expect("held");
    assert_eq!(bytes, saved.state().bytes());
    assert_eq!(bytes, vec![9]);
}

/// **Two saves answered out of their ask order leave the later ask's state**
/// (state.last#1).
#[test]
fn two_saves_answered_out_of_order_leave_the_later_ask() {
    let (mut s, node, fake) = hosted();
    fake.with_state(vec![1]);
    let first = ask_save(&s, node);
    fake.with_state(vec![2]);
    let second = ask_save(&s, node);
    let run = || s.plugins.run_main_work(Some(tutti_fixtures::main_thread()));
    tutti_fixtures::block_on_between(second, run).unwrap();
    tutti_fixtures::block_on_between(first, run).unwrap();
    land(&mut s);
    let (bytes, _) = last_good(&s, node).expect("held");
    assert_eq!(bytes, vec![2]);
}

/// **A save dropped before it resolves, and a duplicate save that resolved,
/// change nothing** (state.save#3, state.last#1).
#[test]
fn a_dropped_save_and_a_duplicate_save_leave_the_last_good_state_alone() {
    let (mut s, node, fake) = hosted();
    fake.with_state(vec![1]);
    let dropped = {
        let hosted = s.graph.plugins.get(&node.erase()).expect("hosted");
        s.saving(node.erase(), hosted, StateUse::Project)
    };
    drop(dropped);
    s.plugins.run_main_work(Some(tutti_fixtures::main_thread()));
    land(&mut s);
    assert_eq!(last_good(&s, node), None, "a dropped save");

    save_and_await(&s, node, StateUse::Duplicate).unwrap();
    land(&mut s);
    assert_eq!(last_good(&s, node), None, "a duplicate save");
}

/// **An ask earlier in the order never replaces a later one, whatever order the
/// answers land in** (state.last#1).
#[test]
fn an_older_save_answer_does_not_replace_a_newer_capture() {
    let (mut s, node, _fake) = hosted();
    let key = node.erase();
    let gate = s.graph.plugins.get(&key).unwrap().gate.clone();
    let hosted = s.graph.plugins.get(&key).unwrap();
    let t0 = s.plugins.now;
    let second = std::time::Duration::from_secs(1);
    let (older, newer, latest) = (
        hosted.ask(t0),
        hosted.ask(t0 + second),
        hosted.ask(t0 + 2 * second),
    );
    s.land_saved(key, &gate, saved_of(plugin(), vec![2]), newer);
    s.land_saved(key, &gate, saved_of(plugin(), vec![1]), older);
    assert_eq!(last_good(&s, node), Some((vec![2], newer.at)));
    s.land_saved(key, &gate, saved_of(plugin(), vec![3]), latest);
    assert_eq!(last_good(&s, node), Some((vec![3], latest.at)));
}

/// **A save answered by the plugin before a replacement lands nowhere.**
#[test]
fn a_save_of_a_replaced_plugin_lands_nowhere() {
    let (mut s, node, _fake) = hosted();
    save_and_await(&s, node, StateUse::Project).unwrap();
    let _new = replace(&mut s, node);
    land(&mut s);
    assert_eq!(last_good(&s, node), None);
}

/// **A save asked before a restore that landed never becomes the last good
/// state, whatever order the answers land in; with no capture held before, there
/// is none** (state.last#1): the restore replaced what the save read.
#[test]
fn a_save_asked_before_a_landed_restore_leaves_no_last_good_state() {
    let (mut s, node, fake) = hosted();
    fake.with_state(vec![1]);
    let before_restore = ask_save(&s, node);
    let restored = restore(&s, node, saved_of(plugin(), vec![2])).unwrap();
    tutti_fixtures::block_on_between(restored, || {
        s.plugins.run_main_work(Some(tutti_fixtures::main_thread()))
    })
    .unwrap();
    land(&mut s);
    tutti_fixtures::block_on_between(before_restore, || {
        s.plugins.run_main_work(Some(tutti_fixtures::main_thread()))
    })
    .unwrap();
    land(&mut s);
    assert_eq!(last_good(&s, node), None);
}

/// **A save answer landing before the restore it was asked ahead of is dropped
/// when the restore lands** (state.last#1).
#[test]
fn a_save_landed_before_a_later_asked_restore_is_dropped_when_it_lands() {
    let (mut s, node, _fake) = hosted();
    let key = node.erase();
    let gate = s.graph.plugins.get(&key).unwrap().gate.clone();
    let hosted = s.graph.plugins.get(&key).unwrap();
    let t0 = s.plugins.now;
    let (save, load) = (hosted.ask(t0), hosted.ask(t0));
    s.land_saved(key, &gate, saved_of(plugin(), vec![1]), save);
    assert_eq!(last_good(&s, node), Some((vec![1], save.at)));
    s.land_loaded(key, &gate, &[], None, load);
    assert_eq!(last_good(&s, node), None);
}

/// **A snapshot withheld from a reload carries its age on the session's phase
/// clock, from the ask to the withholding** (state.last#1).
#[test]
fn a_withheld_snapshot_is_aged_on_the_phase_clock() {
    let (mut s, node, fake) = hosted();
    fake.with_state(vec![5]);
    let t0 = s.plugins.now;
    save_and_await(&s, node, StateUse::Project).unwrap();
    land(&mut s);
    assert_eq!(last_good(&s, node).map(|(_, taken)| taken), Some(t0));
    let ninety = std::time::Duration::from_secs(90);
    s.graph
        .plugins
        .get_mut(&node.erase())
        .unwrap()
        .withhold_snapshot(t0 + ninety);
    assert_eq!(
        s.graph.plugins[&node.erase()].reload.withheld_age,
        Some(ninety)
    );
}
