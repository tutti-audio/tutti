//! The host's writes on their way to the plugin: when a flush takes them, when
//! one is asked for, and how a fork's save holds them back.

use super::tests::{bridge_without_a_lane, lane_state};
use super::*;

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
