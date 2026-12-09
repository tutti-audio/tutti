//! The host's writes on their way to the plugin: when a flush takes them, when
//! one is asked for, and how a fork's save or a state or preset load holds
//! them back.

use super::tests::{bridge_without_a_lane, lane_state};
use super::*;
use crate::ControlReply;

/// **A flush takes the writes when the lane dequeues it, not when it is
/// asked for**: a write made after the request and before the lane reaches it
/// is the one sent. Taking at the request left a window in which a block
/// queued ahead could ship the newer value and the flush then overwrite it
/// with the older.
#[test]
fn a_flush_takes_the_writes_when_the_lane_dequeues_it() {
    let bridge = bridge_without_a_lane();
    let id = ParamId::new(1);
    bridge.declare_host_edits([id]);
    assert_eq!(bridge.write_parameter(id, Normalized::of(0.25)), Ok(()));
    let _answer = bridge.request_flush().expect("the queue has room");
    assert_eq!(bridge.write_parameter(id, Normalized::of(0.75)), Ok(()));
    let Some(AudioCommand::Params { .. }) = bridge.channels.pop_block() else {
        panic!("the flush is queued");
    };
    let (changes, _) = lane_state().flush_frame(&bridge.channels);
    let sent: Vec<f64> = changes
        .queues
        .iter()
        .flat_map(|q| q.points.iter().map(|p| p.value.get()))
        .collect();
    assert_eq!(sent, [0.75], "the newest write, taken when dequeued");
}

/// What a flush the lane takes now sends: the values by id.
fn flushed(bridge: &AudioBridge, lane: &mut dispatch::AudioState) -> Vec<(ParamId, f64)> {
    let Some(AudioCommand::Params { .. }) = bridge.channels.pop_block() else {
        panic!("a flush is queued");
    };
    let (changes, _) = lane.flush_frame(&bridge.channels);
    changes
        .queues
        .iter()
        .flat_map(|q| q.points.iter().map(|p| (q.param_id, p.value.get())))
        .collect()
}

/// **A fork's save holds every write made after it was asked for, and the
/// writes go out, newest each, once its request ends**: with the save
/// queued, writes (one a parameter the host wrote before, one it never
/// wrote) are drained by the lane and sent as nothing, are still pending
/// (nothing is applied), and the request's end owes them a flush that
/// sends them. A project save holds nothing.
#[test]
fn a_fork_save_holds_the_writes_made_after_it_until_its_request_ends() {
    let bridge = bridge_without_a_lane();
    let (a, b) = (ParamId::new(1), ParamId::new(2));
    bridge.declare_host_edits([a, b]);
    assert_eq!(bridge.write_parameter(a, Normalized::of(0.25)), Ok(()));
    let mut lane = lane_state();

    let _project = bridge.save_state(StateUse::Project);
    assert_eq!(
        flushed(&bridge, &mut lane),
        [(a, 0.25)],
        "a project save holds nothing"
    );
    drop(bridge.channels.pop_control());

    assert_eq!(bridge.write_parameter(a, Normalized::of(0.5)), Ok(()));
    let answer = bridge.save_state(StateUse::Duplicate);
    assert_eq!(bridge.write_parameter(a, Normalized::of(0.75)), Ok(()));
    assert_eq!(bridge.write_parameter(b, Normalized::of(0.125)), Ok(()));
    assert!(
        flushed(&bridge, &mut lane).is_empty(),
        "held: nothing is sent"
    );
    assert_eq!(
        bridge.pending_edits().len(),
        2,
        "a held write is never applied"
    );
    bridge.flush_idle_writes();
    assert!(
        flushed(&bridge, &mut lane).is_empty(),
        "a flush while held sends nothing"
    );

    // The request ends unanswered (its lane ended): the hold ends.
    drop(bridge.channels.pop_control());
    drop(answer);
    bridge.flush_idle_writes();
    assert_eq!(
        flushed(&bridge, &mut lane),
        [(a, 0.75), (b, 0.125)],
        "owed, newest each, sent after the hold"
    );
}

/// **A fork save whose ask is dropped before the lane reaches it releases its
/// hold**: the build that awaited the answer is dropped, then the lane's queue
/// drops the request unanswered; the writes the hold kept reach the plugin.
#[test]
fn a_dropped_fork_ask_releases_the_held_writes() {
    let bridge = bridge_without_a_lane();
    let id = ParamId::new(1);
    bridge.declare_host_edits([id]);
    let mut lane = lane_state();
    let answer = bridge.save_state(StateUse::Duplicate);
    assert_eq!(bridge.write_parameter(id, Normalized::of(0.5)), Ok(()));
    drop(answer);
    drop(bridge.channels.pop_control());
    bridge.flush_idle_writes();
    assert_eq!(
        flushed(&bridge, &mut lane),
        [(id, 0.5)],
        "released with the dropped ask"
    );
}

/// **Overlapping fork saves hold until the last of them ends.**
#[test]
fn overlapping_fork_saves_hold_until_the_last_ends() {
    let bridge = bridge_without_a_lane();
    let id = ParamId::new(1);
    bridge.declare_host_edits([id]);
    let mut lane = lane_state();
    let (_first, _second) = (
        bridge.save_state(StateUse::Duplicate),
        bridge.save_state(StateUse::Duplicate),
    );
    assert_eq!(bridge.write_parameter(id, Normalized::of(0.5)), Ok(()));
    // The first request ends; the second is still out.
    drop(bridge.channels.pop_control());
    bridge.flush_idle_writes();
    assert!(flushed(&bridge, &mut lane).is_empty(), "held by the second");
    drop(bridge.channels.pop_control());
    bridge.flush_idle_writes();
    assert_eq!(flushed(&bridge, &mut lane), [(id, 0.5)]);
}

/// **A write no block follows asks one flush, which later writes ride**: the
/// device is stopped, so the tick (`flush_idle_writes`) queues a flush
/// ahead of any block; a second tick and a write made before the lane
/// dequeues it ask nothing more, and the one flush sends the newest value.
/// Once the lane has dequeued it, the next write asks again.
#[test]
fn a_write_no_block_follows_asks_one_flush_that_later_writes_ride() {
    let bridge = bridge_without_a_lane();
    let id = ParamId::new(1);
    bridge.declare_host_edits([id]);
    bridge.flush_idle_writes();
    assert!(bridge.channels.pop_block().is_none(), "nothing written");

    assert_eq!(bridge.write_parameter(id, Normalized::of(0.25)), Ok(()));
    bridge.flush_idle_writes();
    assert_eq!(bridge.write_parameter(id, Normalized::of(0.75)), Ok(()));
    bridge.flush_idle_writes();
    let Some(AudioCommand::Params { .. }) = bridge.channels.pop_block() else {
        panic!("the flush is queued");
    };
    assert!(
        bridge.channels.pop_block().is_none(),
        "a second write rode the queued flush"
    );
    let mut lane = lane_state();
    let (changes, _) = lane.flush_frame(&bridge.channels);
    let sent: Vec<f64> = changes
        .queues
        .iter()
        .flat_map(|q| q.points.iter().map(|p| p.value.get()))
        .collect();
    assert_eq!(sent, [0.75], "one flush, the newest value");

    assert_eq!(bridge.write_parameter(id, Normalized::of(0.5)), Ok(()));
    bridge.flush_idle_writes();
    assert!(
        matches!(
            bridge.channels.pop_block(),
            Some(AudioCommand::Params { .. })
        ),
        "the lane dequeued the flush, so a write asks again"
    );
}

/// **A write a block followed asks no flush**: while blocks run the write
/// rides the next block, as it always has, with no command-bus round trip.
#[test]
fn a_write_a_block_followed_asks_no_flush() {
    let bridge = bridge_without_a_lane();
    let id = ParamId::new(1);
    bridge.declare_host_edits([id]);
    assert_eq!(bridge.write_parameter(id, Normalized::of(0.25)), Ok(()));
    bridge.channels.note_pushed(1);
    bridge.flush_idle_writes();
    assert!(
        bridge.channels.pop_block().is_none(),
        "a block pushed after the write takes it"
    );
}

/// **A flush the full block queue refused is asked for again**: the writes
/// are still in their slots, so a later request sends them.
#[test]
fn a_flush_refused_on_a_full_queue_is_asked_for_again() {
    let bridge = bridge_without_a_lane();
    let id = ParamId::new(1);
    bridge.declare_host_edits([id]);
    assert_eq!(bridge.write_parameter(id, Normalized::of(0.5)), Ok(()));
    loop {
        let (_ask, done) = ask::ask::<bool>();
        if bridge
            .channels
            .try_push_block(AudioCommand::Params { done })
            .is_err()
        {
            break;
        }
    }
    assert!(bridge.request_flush().is_none(), "the queue is full");
    while bridge.channels.pop_block().is_some() {}
    assert!(
        bridge.request_flush().is_some(),
        "the writes still wait for a flush"
    );
}

/// **Writes either side of a queued flush end at the last**: W1, a flush
/// asked for, a block queued ahead, W2, then the lane dequeues both. What the
/// server is sent last for the parameter is W2.
#[test]
fn the_last_write_is_the_last_the_server_is_sent_whatever_is_queued() {
    let bridge = bridge_without_a_lane();
    let id = ParamId::new(1);
    bridge.declare_host_edits([id]);
    assert_eq!(bridge.write_parameter(id, Normalized::of(0.25)), Ok(()));
    let _answer = bridge.request_flush().expect("room");
    assert!(bridge.channels.push_block(AudioCommand::Params {
        done: ask::ask::<bool>().1
    }));
    assert_eq!(bridge.write_parameter(id, Normalized::of(0.75)), Ok(()));
    let mut last = None;
    let mut state = lane_state();
    while let Some(AudioCommand::Params { .. }) = bridge.channels.pop_block() {
        let (changes, _) = state.flush_frame(&bridge.channels);
        for point in changes.queues.iter().flat_map(|q| q.points.iter()) {
            last = Some(point.value.get());
        }
    }
    assert_eq!(last, Some(0.75));
}

/// Completes the oldest control request with `outcome`, as the lane's thread
/// does when it hears the server.
fn answer_next(bridge: &AudioBridge, outcome: Outcome) {
    let Some(channels::Sequenced {
        cmd: ControlCommand::Ask(asked),
        ..
    }) = bridge.channels.pop_control()
    else {
        panic!("an answered request is queued");
    };
    (asked.call.done)(outcome);
}

fn state_taken() -> Outcome {
    Ok(Received {
        reply: ControlReply::StateLoaded { error: None },
        object: Vec::new(),
    })
}

fn state_refused() -> Outcome {
    Ok(Received {
        reply: ControlReply::StateLoaded {
            error: Some(StateError::UnexpectedReply),
        },
        object: Vec::new(),
    })
}

fn preset_answer(result: std::result::Result<(), PresetError>) -> Outcome {
    Ok(Received {
        reply: ControlReply::PresetLoaded { result },
        object: Vec::new(),
    })
}

/// A host write of `value` to the one declared parameter.
fn write(bridge: &AudioBridge, value: f64) {
    assert_eq!(
        bridge.write_parameter(ParamId::new(1), Normalized::of(value)),
        Ok(())
    );
}

/// What the lane sends when it takes a flush the idle tick asked for.
fn sent_after_tick(bridge: &AudioBridge, lane: &mut dispatch::AudioState) -> Vec<(ParamId, f64)> {
    bridge.flush_idle_writes();
    if bridge.channels.pop_block().is_none() {
        return Vec::new();
    }
    let (changes, _) = lane.flush_frame(&bridge.channels);
    changes
        .queues
        .iter()
        .flat_map(|q| q.points.iter().map(|p| (q.param_id, p.value.get())))
        .collect()
}

/// **A write made after a restore call leaves in no block or flush before the
/// call's outcome, and the first one after it carries the write** (the control
/// and audio lanes are unordered, so the hold is what orders it after the
/// load): `begin` makes the call, `end` is the outcome.
fn a_write_after_a_restore_call_waits_for_its_outcome<T>(
    begin: impl FnOnce(&AudioBridge) -> T,
    end: impl FnOnce(&AudioBridge, T),
) {
    let bridge = bridge_without_a_lane();
    bridge.declare_host_edits([ParamId::new(1)]);
    let mut lane = lane_state();
    write(&bridge, 0.25);
    let call = begin(&bridge);
    write(&bridge, 0.75);
    assert!(
        sent_after_tick(&bridge, &mut lane).is_empty(),
        "held before the outcome"
    );
    end(&bridge, call);
    assert_eq!(
        sent_after_tick(&bridge, &mut lane),
        [(ParamId::new(1), 0.75)],
        "the held write, and not the one the load voided, goes after the outcome"
    );
}

type Sent<E> = std::result::Result<Answer<std::result::Result<(), E>>, E>;

fn load_call(bridge: &AudioBridge) -> Sent<StateError> {
    bridge.load_state(&[1, 2, 3], StateUse::Project)
}

fn preset_call(bridge: &AudioBridge) -> Sent<PresetError> {
    bridge.load_preset(PresetId::Location("/x".into()))
}

fn load(bridge: &AudioBridge) -> Answer<std::result::Result<(), StateError>> {
    load_call(bridge).expect("the load is sent")
}

fn preset(bridge: &AudioBridge) -> Answer<std::result::Result<(), PresetError>> {
    preset_call(bridge).expect("the preset load is sent")
}

#[test]
fn a_state_load_holds_later_writes_until_its_reply_is_accepted() {
    a_write_after_a_restore_call_waits_for_its_outcome(load, |bridge, answer| {
        answer_next(bridge, state_taken());
        assert_eq!(futures_lite::future::block_on(answer), Some(Ok(())));
    });
}

#[test]
fn a_state_load_holds_later_writes_until_the_plugin_refuses_it() {
    a_write_after_a_restore_call_waits_for_its_outcome(load, |bridge, answer| {
        answer_next(bridge, state_refused());
        assert_eq!(
            futures_lite::future::block_on(answer),
            Some(Err(StateError::UnexpectedReply))
        );
    });
}

#[test]
fn a_state_load_holds_later_writes_until_its_reply_is_lost() {
    a_write_after_a_restore_call_waits_for_its_outcome(load, |bridge, answer| {
        answer_next(bridge, Err(Lost::Crashed));
        assert_eq!(
            futures_lite::future::block_on(answer),
            Some(Err(StateError::PluginCrashed))
        );
    });
}

#[test]
fn a_state_load_holds_later_writes_until_the_state_deadline_passes() {
    let after = Timeouts::default().state;
    a_write_after_a_restore_call_waits_for_its_outcome(load, |bridge, answer| {
        answer_next(bridge, Err(Lost::NoAnswer { after }));
        assert_eq!(
            futures_lite::future::block_on(answer),
            Some(Err(StateError::Stalled { after }))
        );
    });
}

#[test]
fn a_state_load_holds_later_writes_until_its_request_is_dropped() {
    a_write_after_a_restore_call_waits_for_its_outcome(load, |bridge, answer| {
        drop(bridge.channels.pop_control());
        assert_eq!(futures_lite::future::block_on(answer), None);
    });
}

#[test]
fn a_preset_load_holds_later_writes_until_its_reply_is_accepted() {
    a_write_after_a_restore_call_waits_for_its_outcome(preset, |bridge, answer| {
        answer_next(bridge, preset_answer(Ok(())));
        assert_eq!(futures_lite::future::block_on(answer), Some(Ok(())));
    });
}

#[test]
fn a_preset_load_holds_later_writes_until_the_plugin_refuses_it() {
    a_write_after_a_restore_call_waits_for_its_outcome(preset, |bridge, answer| {
        answer_next(bridge, preset_answer(Err(PresetError::Refused)));
        assert_eq!(
            futures_lite::future::block_on(answer),
            Some(Err(PresetError::Refused))
        );
    });
}

/// **A load the full control queue refused is the call's own error, holds
/// nothing once it returns and restores what it set aside**: the write made
/// before it is still pending and sent, so is the one made after.
#[test]
fn a_refused_load_ends_its_hold_at_the_call_and_restores_the_pending_writes() {
    for refused in [
        |bridge: &AudioBridge| {
            assert_eq!(load_call(bridge).err(), Some(StateError::Busy));
        },
        |bridge: &AudioBridge| {
            assert_eq!(preset_call(bridge).err(), Some(PresetError::Busy));
        },
    ] {
        let bridge = bridge_without_a_lane();
        bridge.declare_host_edits([ParamId::new(1), ParamId::new(2)]);
        let mut lane = lane_state();
        while bridge
            .channels
            .push_control(ControlCommand::tell(crate::CloseEditor))
            .is_ok()
        {}
        assert_eq!(
            bridge.write_parameter(ParamId::new(2), Normalized::of(0.25)),
            Ok(())
        );
        refused(&bridge);
        write(&bridge, 0.75);
        let mut sent = sent_after_tick(&bridge, &mut lane);
        sent.sort_by_key(|(id, _)| *id);
        assert_eq!(
            sent,
            [(ParamId::new(1), 0.75), (ParamId::new(2), 0.25)],
            "the write made before the refused load survives"
        );
    }
}

/// **A load that never leaves voids nothing and holds nothing**: a state over
/// the limit is refused at the call, so the write made before survives and is
/// sent, and so is one made after.
#[test]
fn a_state_over_the_limit_voids_and_holds_nothing() {
    let bridge = bridge_without_a_lane();
    bridge.declare_host_edits([ParamId::new(1)]);
    let mut lane = lane_state();
    write(&bridge, 0.25);
    let over = vec![0u8; tutti_plugin_types::MAX_STATE_BYTES + 1];
    assert!(matches!(
        bridge.load_state(&over, StateUse::Project),
        Err(StateError::TooLarge { .. })
    ));
    assert_eq!(bridge.pending_edits().len(), 1, "nothing was voided");
    write(&bridge, 0.5);
    assert_eq!(
        sent_after_tick(&bridge, &mut lane),
        [(ParamId::new(1), 0.5)],
        "nothing is held"
    );
}

/// **A write made before an accepted load is voided and never sent**: the
/// load replaced the value it was written against.
#[test]
fn a_write_made_before_a_load_is_voided_and_never_sent() {
    let bridge = bridge_without_a_lane();
    bridge.declare_host_edits([ParamId::new(1)]);
    let mut lane = lane_state();
    write(&bridge, 0.25);
    let answer = load(&bridge);
    answer_next(&bridge, state_taken());
    assert_eq!(futures_lite::future::block_on(answer), Some(Ok(())));
    assert!(
        bridge.pending_edits().is_empty(),
        "the stale write is not wanted"
    );
    assert!(sent_after_tick(&bridge, &mut lane).is_empty());
}

/// **A write made after the call and before the request is queued is held and
/// sent after the outcome**: the hold, the reset and the snapshot are one step
/// under the edit lock, so nothing made after it slips ahead of the load.
#[test]
fn a_write_between_the_restore_step_and_the_queue_is_held_and_sent_after_the_reply() {
    let bridge = bridge_without_a_lane();
    bridge.declare_host_edits([ParamId::new(1)]);
    let mut lane = lane_state();
    write(&bridge, 0.25);
    let (stale, hold) = bridge.begin_restore();
    assert_eq!(stale, [(ParamId::new(1), Normalized::of(0.25))]);
    write(&bridge, 0.75);
    assert!(
        sent_after_tick(&bridge, &mut lane).is_empty(),
        "held while the request is not yet queued"
    );
    drop(hold);
    assert_eq!(
        sent_after_tick(&bridge, &mut lane),
        [(ParamId::new(1), 0.75)],
        "after the hold ends, the write made after the step"
    );
}

/// **A write made between the reset and a refusal is kept: the put-back does
/// not overwrite a slot written since**, and restores each slot that was not.
#[test]
fn a_put_back_leaves_a_slot_written_since_the_reset_alone() {
    let bridge = bridge_without_a_lane();
    let (a, b) = (ParamId::new(1), ParamId::new(2));
    bridge.declare_host_edits([a, b]);
    let mut lane = lane_state();
    assert_eq!(bridge.write_parameter(a, Normalized::of(0.25)), Ok(()));
    assert_eq!(bridge.write_parameter(b, Normalized::of(0.125)), Ok(()));
    let (stale, hold) = bridge.begin_restore();
    assert_eq!(bridge.write_parameter(a, Normalized::of(0.75)), Ok(()));
    drop(hold);
    bridge.put_back(&stale);
    let mut sent = sent_after_tick(&bridge, &mut lane);
    sent.sort_by_key(|(id, _)| *id);
    assert_eq!(
        sent,
        [(a, 0.75), (b, 0.125)],
        "the newer write stays, the untouched slot is restored"
    );
}

/// **A load refused because the plugin is gone is the call's own error and
/// keeps the pending write**, as a refusal of the queue does.
#[test]
fn a_load_on_a_crashed_plugin_is_refused_at_the_call_and_voids_nothing() {
    let bridge = bridge_without_a_lane();
    bridge.declare_host_edits([ParamId::new(1)]);
    write(&bridge, 0.25);
    bridge.lifecycle.mark_crashed(PluginFailure::StreamClosed);
    // A crashed bridge refuses at the state check, before anything is set aside.
    assert_eq!(load_call(&bridge).err(), Some(StateError::PluginCrashed));
    assert_eq!(bridge.pending_edits().len(), 1, "nothing was voided");
}
