use super::*;
use tutti_units::{Calls, Losses, Samples};
use vst3::ComRef;

/// A list of `queues` queues of `room` points each.
fn list(queues: usize, room: usize) -> ComWrapper<OutputParameterChangesImpl> {
    OutputParameterChangesImpl::with_queues(queues, room, tutti_fixtures::panic_tally())
}

fn window(start: usize, len: usize) -> Window {
    Window {
        start: Samples::new(start),
        len: Samples::new(len),
    }
}

/// The plugin's `addParameterData` for `id`: its queue and the index it was
/// filed under, or `None` for a null queue (the index left at -1).
fn plugin_queue(
    list: &ComWrapper<OutputParameterChangesImpl>,
    id: u32,
) -> (Option<ComRef<'_, IParamValueQueue>>, i32) {
    let ptr = list
        .as_com_ref::<IParameterChanges>()
        .expect("an IParameterChanges");
    tutti_fixtures::plugin_queue(ptr, id)
}

/// The plugin emits `(stamp, value)` for `id` through `addPoint`; the result
/// of the last call.
fn plugin_emits(
    list: &ComWrapper<OutputParameterChangesImpl>,
    id: u32,
    points: &[(i32, f64)],
) -> tresult {
    let (queue, _) = plugin_queue(list, id);
    let queue = queue.expect("a queue");
    let mut rc = kResultOk;
    for &(stamp, value) in points {
        let mut at = -1;
        // SAFETY: a COM call on a live object, with arguments valid for the call.
        rc = unsafe { queue.addPoint(stamp, value, &mut at) };
    }
    rc
}

/// What the plugin reads back from queue `index` with `getPoint`.
fn plugin_reads(list: &ComWrapper<OutputParameterChangesImpl>, index: i32) -> Vec<(i32, f64)> {
    let ptr = list
        .as_com_ref::<IParameterChanges>()
        .expect("an IParameterChanges");
    // SAFETY: a COM call on a live object, with arguments valid for the call.
    let queue = unsafe { ComRef::from_raw(ptr.getParameterData(index)) }.expect("a live queue");
    // SAFETY: COM calls on a live object, with arguments valid for the calls.
    unsafe {
        (0..queue.getPointCount())
            .map(|i| {
                let (mut stamp, mut value) = (0, 0.0);
                assert_eq!(queue.getPoint(i, &mut stamp, &mut value), kResultOk);
                (stamp, value)
            })
            .collect()
    }
}

/// Each queue of `out` as `(id, [(block frame, value)])`.
fn read(out: &ParameterChanges) -> Vec<(u32, Vec<(usize, f64)>)> {
    out.queues
        .iter()
        .map(|q| {
            let points = q.points.iter();
            let points = points.map(|p| (p.sample_offset.get() as usize, p.value.get()));
            (q.param_id.get(), points.collect())
        })
        .collect()
}

/// **A stamp outside the call is clamped into it, counted once, and never
/// lost**: in a call of 8 frames, a stamp of -1 lands on the first frame, and
/// 8 (`len`) and `i32::MAX` on the last; the in-call stamps 3 and `len - 1`
/// are exact. Every point is under `start + len`, each out-of-block stamp is
/// one `points_outside_block` and no `points_dropped`, and the parameter ends
/// the block on its last in-call value.
/// Spec: vst3.IParamValueQueue.addPoint
#[test]
fn a_stamp_outside_the_call_is_clamped_into_it_and_counted_once() {
    let changes = list(1, 16);
    let w = window(16, 8);
    let emitted = [
        (-1, 0.1),
        (3, 0.2),
        (7, 0.3),
        (8, 0.4),
        (i32::MAX, 0.5),
        (7, 0.6),
    ];
    plugin_emits(&changes, 9, &emitted);
    let mut out = ParameterChanges::reserved(1, 16);
    assert_eq!(changes.fill_changes(&mut out, w), OutputRead::Delivered);
    let points = read(&out);
    assert_eq!(
        points,
        [(
            9,
            vec![
                (16, 0.1),
                (19, 0.2),
                (23, 0.3),
                (23, 0.4),
                (23, 0.5),
                (23, 0.6)
            ]
        )]
    );
    assert!(points[0].1.iter().all(|&(frame, _)| frame < 16 + 8));
    assert_eq!(changes.points_outside_block(), Losses::late(3));
    assert_eq!(changes.points_dropped(), Losses::NONE);
    assert_eq!(
        plugin_reads(&changes, 0),
        emitted,
        "the plugin reads back what it wrote"
    );
}

/// A stamp past the first of two windows never lands in the second.
#[test]
fn a_stamp_past_one_window_never_lands_in_the_next() {
    let changes = list(1, 4);
    plugin_emits(&changes, 1, &[(4, 0.5)]);
    let mut out = ParameterChanges::reserved(1, 4);
    assert_eq!(
        changes.fill_changes(&mut out, window(0, 4)),
        OutputRead::Delivered
    );
    assert_eq!(read(&out), [(1, vec![(3, 0.5)])]);
    assert_eq!(changes.clear(), Ok(()));
    plugin_emits(&changes, 1, &[(0, 0.6)]);
    assert_eq!(
        changes.fill_changes(&mut out, window(4, 4)),
        OutputRead::Delivered
    );
    assert_eq!(read(&out), [(1, vec![(3, 0.5), (4, 0.6)])]);
    assert_eq!(changes.points_outside_block(), Losses::late(1));
}

/// A window with no frame holds no point: each is counted and dropped.
#[test]
fn a_zero_length_window_counts_all_its_points() {
    let changes = list(2, 4);
    plugin_emits(&changes, 1, &[(0, 0.5), (3, 0.5)]);
    plugin_emits(&changes, 2, &[(-1, 0.5)]);
    let mut out = ParameterChanges::reserved(2, 4);
    assert_eq!(
        changes.fill_changes(&mut out, window(8, 0)),
        OutputRead::Delivered
    );
    assert!(out.is_empty());
    assert_eq!(changes.points_outside_block(), Losses::late(3));
    assert_eq!(changes.points_dropped(), Losses::NONE);
}

/// **A queue past its room keeps the plugin's latest point, counted**: a point
/// no earlier than the latest takes its place, an earlier one is dropped.
/// Spec: vst3.IParamValueQueue.addPoint
#[test]
fn a_queue_past_its_room_keeps_the_latest_point_counted() {
    let changes = list(1, 2);
    assert_no_alloc::assert_no_alloc(|| {
        assert_eq!(plugin_emits(&changes, 1, &[(1, 0.1), (5, 0.2)]), kResultOk);
        assert_eq!(changes.points_dropped(), Losses::NONE);
        assert_eq!(plugin_emits(&changes, 1, &[(5, 0.3)]), kResultOk);
    });
    assert_eq!(plugin_reads(&changes, 0), [(1, 0.1), (5, 0.3)]);
    assert_eq!(
        changes.points_dropped(),
        Losses::evicted(1),
        "an equal stamp replaces"
    );
    assert_eq!(plugin_emits(&changes, 1, &[(2, 0.4)]), kResultFalse);
    assert_eq!(plugin_reads(&changes, 0), [(1, 0.1), (5, 0.3)]);
    assert_eq!(
        changes.points_dropped(),
        Losses::evicted(2),
        "an earlier stamp is dropped"
    );
    assert_eq!(changes.points_outside_block(), Losses::late(0));
}

/// A queue a plugin thread is writing is a refused, counted read that leaves
/// `out` as it was; a list one is writing refuses the read and `clear`,
/// counted, and is left whole.
#[test]
fn a_held_queue_or_list_refuses_the_host_and_is_counted() {
    let changes = list(2, 4);
    plugin_emits(&changes, 1, &[(0, 0.5)]);
    plugin_emits(&changes, 2, &[(1, 0.5)]);
    let mut out = ParameterChanges::reserved(2, 4);
    {
        let _plugin_in_addpoint = changes.hold_queue(1);
        assert_eq!(
            changes.fill_changes(&mut out, window(0, 8)),
            OutputRead::Refused {
                busy: Calls::new(1)
            }
        );
        assert!(out.is_empty(), "queue 0 was read, and is taken back");
        assert_eq!(changes.busy(), Calls::new(1));
    }
    {
        let _plugin_in_addparameterdata = changes.hold_list();
        assert_eq!(
            changes.fill_changes(&mut out, window(0, 8)),
            OutputRead::Refused {
                busy: Calls::new(1)
            }
        );
        assert_eq!(changes.clear(), Err(Busy));
        assert_eq!(changes.busy(), Calls::new(3));
    }
    assert_eq!(
        changes.len(),
        2,
        "a refused clear leaves the list as it was"
    );
    assert_eq!(
        changes.fill_changes(&mut out, window(0, 8)),
        OutputRead::Delivered
    );
    assert_eq!(
        read(&out),
        [(1, vec![(0, 0.5)]), (2, vec![(1, 0.5)])],
        "the read after the hold delivers the points"
    );
    assert_eq!(changes.clear(), Ok(()));
    assert_eq!(
        changes.busy(),
        Calls::new(3),
        "released, nothing is counted again"
    );
    assert_eq!(changes.points_outside_block(), Losses::late(0));
}

/// **`addParameterData` past the list's queues is null, counted, and leaves
/// the index alone**: two ids take the two queues (indices 0 and 1), the
/// first id asked again gets its own queue back, and a third id gets null.
/// Spec: vst3.IParameterChanges.addParameterData
#[test]
fn add_parameter_data_past_the_queues_is_null_counted() {
    let changes = list(2, 4);
    let got = assert_no_alloc::assert_no_alloc(|| {
        [7, 9, 7, 11].map(|id| {
            let (queue, index) = plugin_queue(&changes, id);
            (queue.is_some(), index)
        })
    });
    assert_eq!(got, [(true, 0), (true, 1), (true, 0), (false, -1)]);
    assert_eq!(changes.len(), 2);
    assert_eq!(changes.points_dropped(), Losses::refused(1));
}

/// **Each loss reads as its own kind, once**: an `addParameterData` past the
/// list's queues is refused, an `addPoint` past a queue's room is evicted, and
/// neither is counted under the other.
/// Spec: vst3.IParameterChanges.addParameterData, vst3.IParamValueQueue.addPoint
#[test]
fn a_refused_queue_and_an_evicted_point_read_as_their_own_kinds() {
    let changes = list(1, 1);
    assert_eq!(plugin_emits(&changes, 7, &[(1, 0.1)]), kResultOk);
    assert_eq!(changes.points_dropped(), Losses::NONE);
    assert_eq!(plugin_emits(&changes, 7, &[(0, 0.2)]), kResultFalse);
    assert_eq!(changes.points_dropped(), Losses::evicted(1));
    assert!(plugin_queue(&changes, 9).0.is_none());
    assert_eq!(
        changes.points_dropped(),
        Losses::evicted(1) + Losses::refused(1)
    );
}

/// **A pooled queue is reused block after block without allocating**: each
/// block's queue starts empty under the id the plugin asked for.
/// Spec: vst3.IParameterChanges.addParameterData
#[test]
fn a_pooled_queue_is_reused_without_allocating() {
    let changes = list(1, 4);
    let block = |id: u32| {
        assert_eq!(changes.clear(), Ok(()));
        let (queue, index) = plugin_queue(&changes, id);
        let queue = queue.expect("a queue");
        // SAFETY: COM calls on a live object, with arguments valid for the calls.
        unsafe {
            assert_eq!(queue.getPointCount(), 0);
            assert_eq!(queue.getParameterId(), id);
        }
        assert_eq!(index, 0);
        plugin_emits(&changes, id, &[(0, 0.5)]);
    };
    block(1);
    assert_no_alloc::assert_no_alloc(|| (2..100).for_each(block));
    assert_eq!(plugin_reads(&changes, 0), [(0, 0.5)]);
}

/// **The drain into a reserved `ParameterChanges` does not allocate**, and
/// converts each stamp against the window.
#[test]
fn the_drain_into_a_reserved_set_does_not_allocate() {
    let changes = list(4, 4);
    for id in 0..4 {
        plugin_emits(&changes, id, &[(0, 0.25), (3, 0.5), (9, 0.75)]);
    }
    let mut out = ParameterChanges::reserved(4, 4);
    let first = out.point_storage();
    assert_no_alloc::assert_no_alloc(|| {
        assert_eq!(
            changes.fill_changes(&mut out, window(2, 4)),
            OutputRead::Delivered
        );
    });
    assert_eq!(out.point_storage(), first);
    assert_eq!(out.queues.len(), 4);
    assert_eq!(
        read(&out)[0],
        (0, vec![(2, 0.25), (5, 0.5), (5, 0.75)]),
        "the stamp 9 is clamped into the window"
    );
    assert_eq!(changes.points_outside_block(), Losses::late(4));
}

/// **`addParameterData` hands the plugin a live queue and the index it was
/// filed under**: a null pointer or a stale index is a plugin crash.
/// Spec: vst3.IParameterChanges.addParameterData
#[test]
fn add_parameter_data_hands_the_plugin_a_live_queue_and_its_index() {
    let changes = list(1, 4);
    let ptr = changes.as_com_ref::<IParameterChanges>().unwrap();
    // SAFETY: COM calls on a live object, with arguments valid for the calls.
    unsafe {
        assert_eq!(ptr.getParameterCount(), 0);
        assert!(ptr.getParameterData(0).is_null());
    }
    let (queue, index) = plugin_queue(&changes, 42);
    assert!(queue.is_some(), "the plugin gets a writable queue");
    assert_eq!(index, 0);
    // SAFETY: COM calls on a live object, with arguments valid for the calls.
    unsafe {
        assert_eq!(ptr.getParameterCount(), 1);
        assert!(!ptr.getParameterData(0).is_null());
        assert_eq!(queue.unwrap().getParameterId(), 42);
    }
}

/// A NaN or out-of-range value the plugin wrote is clamped into the unit
/// interval where it becomes the host's.
#[test]
fn a_value_outside_the_unit_interval_is_clamped_at_the_read() {
    let changes = list(1, 4);
    plugin_emits(&changes, 1, &[(0, 7.0), (1, f64::NAN), (2, -3.0)]);
    let mut out = ParameterChanges::reserved(1, 4);
    assert_eq!(
        changes.fill_changes(&mut out, window(0, 4)),
        OutputRead::Delivered
    );
    assert_eq!(read(&out), [(1, vec![(0, 1.0), (1, 0.0), (2, 0.0)])]);
}

/// **A refused read counts no out-of-window point**: queue 0 holds a stamp past
/// the window and queue 1 is held, so the read is refused and made again; the
/// point is counted once, by the read that is whole.
#[test]
fn a_refused_read_counts_no_point_outside_the_block() {
    let changes = list(2, 4);
    plugin_emits(&changes, 1, &[(9, 0.5)]);
    plugin_emits(&changes, 2, &[(1, 0.5)]);
    let mut out = ParameterChanges::reserved(2, 4);
    {
        let _plugin_in_addpoint = changes.hold_queue(1);
        assert_eq!(
            changes.fill_changes(&mut out, window(0, 8)),
            OutputRead::Refused {
                busy: Calls::new(1)
            }
        );
        assert_eq!(
            changes.fill_changes(&mut out, window(0, 8)),
            OutputRead::Refused {
                busy: Calls::new(1)
            }
        );
    }
    assert_eq!(changes.points_outside_block(), Losses::late(0));
    assert_eq!(
        changes.fill_changes(&mut out, window(0, 8)),
        OutputRead::Delivered
    );
    assert_eq!(changes.points_outside_block(), Losses::late(1));
}

/// **A call that meets a held queue is refused and counted, never filed as a
/// second queue or counted as an eviction**: `addParameterData` for an id
/// while a live queue is held is null and leaves the list's queues as they
/// were, and `addPoint` on the held queue is a refused point.
/// Spec: vst3.IParameterChanges.addParameterData, vst3.IParamValueQueue.addPoint
#[test]
fn a_call_that_meets_a_held_queue_is_refused_not_split_or_evicted() {
    let changes = list(2, 4);
    plugin_emits(&changes, 7, &[(0, 0.5)]);
    {
        let _plugin_in_addpoint = changes.hold_queue(0);
        let (queue, index) = plugin_queue(&changes, 7);
        assert_eq!((queue.is_some(), index), (false, -1));
        assert_eq!(changes.len(), 1, "no second queue for the held id");
        assert_eq!(changes.points_dropped(), Losses::refused(1));
    }
    let queue = plugin_queue(&changes, 7).0.expect("the queue, released");
    let held = {
        let _plugin_in_getpoint = changes.hold_queue(0);
        let mut at = -1;
        // SAFETY: a COM call on a live object, with arguments valid for the call.
        unsafe { queue.addPoint(1, 0.5, &mut at) }
    };
    assert_eq!(held, kResultFalse);
    assert_eq!(
        changes.points_dropped(),
        Losses::refused(2),
        "a point a held queue never took is refused, not evicted"
    );
    assert_eq!(plugin_reads(&changes, 0), [(0, 0.5)]);
}
