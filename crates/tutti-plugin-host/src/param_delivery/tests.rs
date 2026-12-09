use super::*;
use tutti_units::ParamId;

fn op(id: u32) -> ParamId {
    ParamId::new(id)
}

/// **`GridBits` finds and removes marks as a list of bits does,
/// across words.** One queue of a 4096-frame room (seven words): 300
/// points marked in a pattern, then removals at the start, inside a
/// word, on each side of a word edge and at the end, each checked
/// against a `Vec<bool>` after `first`. The marks past `len` must stay
/// clear, which `first` relies on.
#[test]
fn grid_bits_find_and_remove_as_a_bit_list_does() {
    let room = ParameterQueue::chunk_room(4096);
    let mut g = GridBits::new(1, room);
    g.open(0);
    assert_eq!(g.of(0).len(), 7);
    let mut model: Vec<bool> = (0..300).map(|k| k % 5 == 3 || k % 64 == 0).collect();
    for (k, &m) in model.iter().enumerate() {
        g.set(0, k, m);
    }
    let check = |g: &GridBits, model: &[bool]| {
        for (k, &m) in model.iter().enumerate() {
            assert_eq!(g.of(0)[k / 64] >> (k % 64) & 1 == 1, m, "bit {k}");
        }
        for k in model.len()..g.of(0).len() * 64 {
            assert_eq!(g.of(0)[k / 64] >> (k % 64) & 1, 0, "bit {k} past len");
        }
        assert_eq!(g.first(0, model.len()), model.iter().position(|&m| m));
    };
    check(&g, &model);
    for k in [0, 1, 62, 63, 64, 65, 127, 128, 200, 250] {
        let k = k.min(model.len() - 1);
        g.remove(0, k, model.len());
        model.remove(k);
        check(&g, &model);
    }
    let len = model.len();
    g.remove(0, len - 1, len);
    model.pop();
    check(&g, &model);
    // Only marks at the end: `first` finds them past the first words.
    for (k, m) in model.iter_mut().enumerate() {
        *m = k >= 190;
        g.set(0, k, *m);
    }
    check(&g, &model);
}

fn delivery(n: u32) -> (ParamDelivery, Arc<DeliveryCounters>) {
    let counters = Arc::new(DeliveryCounters::default());
    (
        ParamDelivery::new((0..n).map(op), Arc::clone(&counters)),
        counters,
    )
}

/// `(address, [(offset, value)])` of the chunk being filled.
fn chunk(d: &ParamDelivery) -> Vec<(ParamId, Vec<(u32, f64)>)> {
    d.changes
        .queues
        .iter()
        .map(|q| {
            (
                q.param_id,
                q.points
                    .iter()
                    .map(|p| (p.sample_offset.get(), p.value.get()))
                    .collect(),
            )
        })
        .collect()
}

/// Hand the chunk off as the bridge does: swapped for an empty buffer of
/// the same room.
fn hand_off(d: &mut ParamDelivery, delivered: bool) -> ParameterChanges {
    let mut fresh = ParameterChanges::reserved_bridged(d.room(), d.points());
    if delivered {
        std::mem::swap(d.changes(), &mut fresh);
    }
    d.handed_off(delivered);
    fresh
}

/// **Every parameter can move in one chunk**: 200 parameters, a queue
/// each, none dropped, and nothing past the reserved room.
#[test]
fn two_hundred_parameters_fit_one_chunk() {
    let (mut d, counters) = delivery(200);
    let room = d.changes.capacity();
    d.begin();
    for id in 0..200 {
        assert!(d.point(op(id), at_frame(0), f64::from(id) / 400.0));
    }
    assert_eq!(chunk(&d).len(), 200);
    assert_eq!(d.changes.capacity(), room, "the chunk never grew");
    assert_eq!(counters.snapshot().points_dropped, 0);
}

/// **An unchanged value is not sent again.** A value sent with one chunk
/// is skipped in the next; a new value goes; a repeat inside a chunk is
/// skipped. Counted in `points_sent`.
#[test]
fn an_unchanged_value_is_not_sent_again() {
    let (mut d, counters) = delivery(4);
    d.begin();
    d.point(op(1), at_frame(0), 0.5);
    d.point(op(1), at_frame(8), 0.5);
    assert_eq!(chunk(&d), vec![(op(1), vec![(0, 0.5)])]);
    hand_off(&mut d, true);
    assert_eq!(counters.snapshot().points_sent, 1);

    d.begin();
    d.point(op(1), at_frame(0), 0.5);
    assert!(chunk(&d).is_empty(), "unchanged: nothing sent");
    d.point(op(1), at_frame(16), 0.25);
    assert_eq!(chunk(&d), vec![(op(1), vec![(16, 0.25)])]);
    hand_off(&mut d, true);
    assert_eq!(counters.snapshot().points_sent, 2);
}

/// **A value is delivered only when its chunk goes.** A chunk the bridge
/// could not take owes each parameter's latest value to the next chunk's
/// first frame, counted once; a value it did take is not owed.
#[test]
fn a_chunk_that_did_not_go_is_owed_to_the_next() {
    let (mut d, counters) = delivery(4);
    d.begin();
    d.point(op(2), at_frame(5), 0.125);
    d.point(op(2), at_frame(9), 0.375);
    hand_off(&mut d, false);
    assert_eq!(counters.snapshot().chunks_deferred, 1);
    assert_eq!(counters.snapshot().points_sent, 0);

    d.begin();
    assert_eq!(chunk(&d), vec![(op(2), vec![(0, 0.375)])]);
    // The host still sending 0.375 adds nothing: it is in the chunk.
    d.point(op(2), at_frame(4), 0.375);
    assert_eq!(chunk(&d), vec![(op(2), vec![(0, 0.375)])]);
    hand_off(&mut d, true);

    d.begin();
    d.point(op(2), at_frame(0), 0.375);
    assert!(chunk(&d).is_empty(), "delivered once, not again");
}

/// **The driven values are what the node's own sources set, never a host
/// write**: the newest of each parameter a source moved, a parameter whose
/// last word is a host write (the plugin ends on it) is left to the write's
/// own path, and a value the plugin already has is not in the chunk.
#[test]
fn the_driven_values_are_the_sources_and_not_a_host_write() {
    let (mut d, _) = delivery(4);
    d.begin();
    d.point(op(0), at_frame(0), 0.25);
    d.point(op(0), at_frame(8), 0.5);
    d.point(op(1), at_frame(2), 0.75);
    d.write(op(1), at_frame(4), 0.125, 0);
    d.write(op(2), at_frame(1), 0.875, 0);
    let driven: Vec<_> = d.driven().collect();
    assert_eq!(driven, [(op(0), 0.5)], "the source's newest, no host write");
    hand_off(&mut d, true);

    d.begin();
    d.point(op(0), at_frame(0), 0.5);
    assert_eq!(d.driven().count(), 0, "the plugin has 0.5 already");
}

/// **A host write after a source's point in a chunk does not undo the
/// record of that point**: the source's value is what the node delivered,
/// so the source holding it still at the next chunk sends nothing and the
/// write stands (a record left at the earlier value would resend it).
#[test]
fn a_write_mid_chunk_is_not_undone_by_a_held_source_at_the_next_chunk() {
    let (mut d, _) = delivery(4);
    d.begin();
    d.point(op(2), at_frame(0), 0.25);
    assert!(d.write(op(2), at_frame(10), 0.75, 0));
    assert_eq!(chunk(&d), vec![(op(2), vec![(0, 0.25), (10, 0.75)])]);
    hand_off(&mut d, true);

    d.begin();
    d.point(op(2), at_frame(0), 0.25);
    assert!(
        chunk(&d).is_empty(),
        "the held value was sent over the write"
    );
}

/// **A source moving back after a host write is delivered in its chunk**:
/// the node's value beneath the write is the baseline, not the last sent.
#[test]
fn a_source_returning_to_the_sent_value_after_a_write_is_delivered_in_its_chunk() {
    let (mut d, counters) = delivery(4);
    d.begin();
    d.point(op(2), at_frame(0), 0.25);
    hand_off(&mut d, true);

    d.begin();
    d.point(op(2), at_frame(0), 0.5);
    assert!(d.write(op(2), at_frame(4), 0.875, 0));
    d.point(op(2), at_frame(8), 0.25);
    assert_eq!(
        chunk(&d),
        vec![(op(2), vec![(0, 0.5), (4, 0.875), (8, 0.25)])]
    );
    assert_eq!(counters.snapshot().points_dropped, 0);
}

/// **A block ending a hold over a staged host write leaves the write
/// standing**: the base-only sum is the node's value the write already
/// follows, so it lands after nothing.
#[test]
fn ending_a_hold_over_a_host_write_leaves_the_write_standing() {
    let (mut d, counters) = delivery(4);
    d.begin();
    d.offset(op(1), at_frame(0), 0.25);
    d.keep_hold(op(1));
    d.begin();
    assert!(d.write(op(1), at_frame(4), 0.75, 0));
    d.end_holds(at_frame(8), |_| {});
    assert_eq!(chunk(&d), vec![(op(1), vec![(4, 0.75)])]);
    assert_eq!(counters.snapshot().points_dropped, 0);
}

/// **A steady source re-placing its chunk value after a host write does
/// not undo it**: the chunk ends on the write, the next sends nothing.
#[test]
fn a_steady_source_after_a_write_in_the_chunk_does_not_undo_it() {
    let (mut d, _) = delivery(4);
    d.begin();
    d.point(op(1), at_frame(0), 0.25);
    hand_off(&mut d, true);
    d.begin();
    d.point(op(1), at_frame(0), 0.5);
    assert!(d.write(op(1), at_frame(10), 0.875, 0));
    d.point(op(1), at_frame(32), 0.5);
    let ends = [(op(1), vec![(0, 0.5), (10, 0.875)])];
    assert_eq!(chunk(&d), ends, "the steady value undid the write");
    hand_off(&mut d, true);
    assert_eq!(d.slots[1].sent, Some(0.5));
    d.begin();
    d.point(op(1), at_frame(0), 0.5);
    assert!(chunk(&d).is_empty(), "the held value undid the write");
}

/// **A NaN point or base leaves the base where it was**; offsets still move it.
#[test]
fn a_nan_point_leaves_the_base_and_later_offsets_still_move_it() {
    let (mut d, _) = delivery(4);
    d.begin();
    d.point(op(0), at_frame(0), 0.25);
    d.point(op(0), at_frame(4), f64::NAN);
    d.grid_point(op(0), at_frame(8), f64::NAN);
    d.base_and_offset(op(0), at_frame(12), f64::NAN, 0.5, false);
    assert_eq!(chunk(&d), vec![(op(0), vec![(0, 0.25), (12, 0.75)])]);
}

/// **A write drained in an epoch a load has since ended is not sent**: it
/// sits in a chunk that has not gone, a state load makes the epoch current
/// move on, and the chunk goes without it. A write drained after the load
/// is sent.
#[test]
fn a_write_drained_before_a_load_is_not_sent_after_it() {
    let (mut d, _) = delivery(4);
    d.begin();
    assert!(d.write(op(2), at_frame(0), 0.75, 0));
    d.void_writes_before(1);
    assert!(
        chunk(&d).iter().all(|(_, points)| points.is_empty()),
        "the stale write was sent: {:?}",
        chunk(&d)
    );
    assert!(d.write(op(2), at_frame(5), 0.5, 1));
    d.void_writes_before(1);
    assert_eq!(
        chunk(&d),
        vec![(op(2), vec![(5, 0.5)])],
        "a write after the load goes"
    );
}

/// **A source's value under a voided write stays**: the chunk still carries
/// the point the node's own source put there.
#[test]
fn a_voided_write_leaves_the_sources_point_beneath_it() {
    let (mut d, _) = delivery(4);
    d.begin();
    d.point(op(2), at_frame(0), 0.25);
    assert!(d.write(op(2), at_frame(10), 0.75, 0));
    d.void_writes_before(1);
    assert_eq!(chunk(&d), vec![(op(2), vec![(0, 0.25)])]);
    hand_off(&mut d, true);
    d.begin();
    d.point(op(2), at_frame(0), 0.25);
    assert!(
        chunk(&d).is_empty(),
        "the source's value is what was delivered"
    );
}

/// **A write that took the place of the node's latest point in a full queue
/// does not make that point the node's delivery**: voiding the write removes
/// it, the plugin never got the point it replaced, so the source holding that
/// value at the next chunk still sends it.
#[test]
fn a_voided_write_that_replaced_a_point_in_a_full_queue_leaves_it_undelivered() {
    let (mut d, counters) = delivery(1);
    d.begin();
    let mut at = 0;
    let mut under = 0.0;
    while counters.snapshot().points_merged == 0 {
        under = 0.01 + f64::from(at) / 4096.0;
        d.point(op(2), at_frame(at), under);
        at += 1;
        assert!(at < 4096, "the queue never filled");
    }
    assert!(d.write(op(2), at_frame(at), 0.9, 0));
    d.void_writes_before(1);
    hand_off(&mut d, true);
    d.begin();
    d.point(op(2), at_frame(0), under);
    assert!(
        !chunk(&d).is_empty(),
        "the point the write replaced was recorded as delivered"
    );
}

/// **A write owed to the next chunk is voided too**: the chunk that held
/// it did not go, a load came, and the next chunk does not take it up.
#[test]
fn an_owed_write_is_voided_by_a_load() {
    let (mut d, _) = delivery(4);
    d.begin();
    assert!(d.write(op(2), at_frame(0), 0.75, 0));
    hand_off(&mut d, false);
    d.void_writes_before(1);
    d.begin();
    assert!(
        chunk(&d).iter().all(|(_, points)| points.is_empty()),
        "{:?}",
        chunk(&d)
    );
}

/// **`current` is the host's latest value in every state**: none before
/// a point, the chunk's latest while it is filled, that value while a
/// chunk that did not go owes it (between the hand-off and the next
/// `begin`, which no event walk sees, but a reader there must not get
/// the older delivered value), and it once handed over.
#[test]
fn current_is_the_latest_host_value_while_owed() {
    let (mut d, _) = delivery(4);
    d.begin();
    assert_eq!(d.current(op(2)), None);
    d.point(op(2), at_frame(5), 0.125);
    d.point(op(2), at_frame(9), 0.375);
    assert_eq!(d.current(op(2)), Some(0.375));
    hand_off(&mut d, false);
    assert_eq!(d.current(op(2)), Some(0.375), "owed");
    d.begin();
    hand_off(&mut d, true);
    assert_eq!(d.current(op(2)), Some(0.375), "handed over");
}

/// **The record is what the host last delivered to the instance**: a
/// reset and a re-prepare keep it, so a held value is not re-sent after
/// either; it is published for a fork, and a fork seeded with it sends
/// that value only once the host's value moves.
#[test]
fn the_record_survives_reset_and_reprepare_and_seeds_a_fork() {
    let (mut d, counters) = delivery(4);
    d.prepare(256);
    d.begin();
    d.point(op(1), at_frame(0), 0.5);
    hand_off(&mut d, true);

    d.abandon(); // a reset
    d.prepare(512); // a re-prepare
    d.begin();
    d.point(op(1), at_frame(0), 0.5);
    assert!(chunk(&d).is_empty(), "held: not re-sent");

    let delivered = counters.delivered();
    assert_eq!(delivered, vec![(op(1), 0.5)]);

    let (mut fork, _) = delivery(4);
    fork.seed(&delivered);
    fork.prepare(512);
    fork.begin();
    fork.point(op(1), at_frame(0), 0.5);
    assert!(
        chunk(&fork).is_empty(),
        "the fork holds what live delivered"
    );
    fork.point(op(1), at_frame(8), 0.25);
    assert_eq!(chunk(&fork), vec![(op(1), vec![(8, 0.25)])]);
}

/// **An address the list did not name is learned into a spare slot**;
/// past the spares it is refused and counted, never grown into.
#[test]
fn unknown_addresses_take_spare_slots_then_are_counted() {
    let (mut d, counters) = delivery(2);
    let room = d.slots.capacity();
    d.begin();
    for id in 1000..1000 + ParameterChanges::SPARE_QUEUES as u32 {
        assert!(d.point(op(id), at_frame(0), 0.5), "spare slot for {id}");
    }
    assert!(!d.point(op(5000), at_frame(0), 0.5));
    assert_eq!(d.slots.capacity(), room, "never grown");
    assert_eq!(counters.snapshot().points_dropped, 1);
    // A learned slot shifts the ones after it; the chunk's queues still
    // belong to their own parameters.
    hand_off(&mut d, true);
    d.begin();
    d.point(op(1), at_frame(0), 0.75);
    assert_eq!(chunk(&d), vec![(op(1), vec![(0, 0.75)])]);
}

/// Learning a slot below one already staged in the chunk keeps the
/// staged slot's queue its own.
///
/// **A closed list learns nothing**: an index the plugin did not declare is refused and
/// counted dropped, while a declared one goes.
#[test]
fn a_closed_list_refuses_an_undeclared_index() {
    let counters = Arc::new(DeliveryCounters::default());
    let mut d = ParamDelivery::closed((0..4).map(ParamId::new), Arc::clone(&counters));
    d.begin();
    assert!(!d.point(ParamId::new(4), at_frame(0), 0.5));
    assert!(!d.point(ParamId::new(200), at_frame(0), 0.5));
    assert!(d.point(ParamId::new(3), at_frame(0), 0.5));
    assert_eq!(chunk(&d), vec![(ParamId::new(3), vec![(0, 0.5)])]);
    assert_eq!(counters.snapshot().points_dropped, 2);
}

#[test]
fn learning_a_slot_keeps_staged_queues_in_place() {
    let counters = Arc::new(DeliveryCounters::default());
    let mut d = ParamDelivery::new([op(50)], counters);
    d.begin();
    d.point(op(50), at_frame(0), 0.25);
    d.point(op(10), at_frame(0), 0.625);
    hand_off(&mut d, true);
    d.begin();
    d.point(op(50), at_frame(0), 0.625);
    d.point(op(10), at_frame(0), 0.25);
    assert_eq!(
        chunk(&d),
        vec![(op(50), vec![(0, 0.625)]), (op(10), vec![(0, 0.25)])]
    );
}

/// **A parameter carries a point every 32 frames of its chunk, plus
/// corners, with nothing allocated**: prepared for a 2048-frame chunk,
/// each of 200 parameters takes 321 points (2048 / 32 + 1 + 256) in one
/// chunk,
/// chunk after chunk, inside the no-alloc gate. Past the budget the last
/// point is replaced, so the queue never grows and the chunk ends on the
/// latest value, and each replacement is counted.
#[test]
fn a_queue_carries_a_point_every_32_frames_of_its_chunk() {
    const CHUNK: usize = 2048;
    let budget = CHUNK / ParameterQueue::POINT_SPACING + 1 + ParameterQueue::CORNER_POINTS;
    let (mut d, counters) = delivery(200);
    assert_eq!(d.prepare(CHUNK), budget);
    let mut spare = ParameterChanges::reserved_bridged(d.room(), d.points());
    let chunk = |d: &mut ParamDelivery, spare: &mut ParameterChanges| {
        d.begin();
        for k in 0..budget {
            for id in 0..200 {
                // Exact eighths, distinct from point to point and
                // from the last chunk's last point (321 points: a cycle
                // of 8 would end each chunk where the next starts, and
                // changes-only would skip that point).
                let v = ((k + id as usize) % 7) as f64 / 8.0;
                d.point(op(id), at_frame((k * 30) as i32), v);
            }
        }
        let q = &d.changes.queues[0];
        assert_eq!(q.points.len(), budget);
        std::mem::swap(d.changes(), spare);
        d.handed_off(true);
        spare.clear();
    };
    chunk(&mut d, &mut spare);
    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..4 {
            chunk(&mut d, &mut spare);
        }
    });
    assert_eq!(counters.snapshot().points_merged, 0);

    // Past the budget: the last point replaced, counted.
    d.begin();
    for k in 0..budget + 3 {
        d.point(op(0), at_frame(k as i32), (k % 2) as f64 / 4.0 + 0.5);
    }
    let q = &d.changes.queues[0];
    assert_eq!(q.points.len(), budget);
    assert_eq!(
        q.points.last().map(|p| p.sample_offset.get()),
        Some((budget + 2) as u32)
    );
    assert_eq!(counters.snapshot().points_merged, 3);
}

/// **Past a queue's room, grid points go before corners**: a full queue drops a grid point offered to it, and a
/// corner evicts the queue's earliest grid point, each counted; only a
/// queue of corners has its last point replaced (merged).
#[test]
fn grid_points_are_dropped_before_corners() {
    let (mut d, counters) = delivery(1);
    let room = d.prepare(64);
    assert_eq!(room, 2 + 1 + 256);
    let grids = 100;
    // Alternating values, so changes-only keeps every point.
    let v = |k: usize| if k.is_multiple_of(2) { 0.25 } else { 0.75 };
    d.begin();
    for k in 0..room {
        if k < grids {
            d.grid_point(op(0), at_frame(k as i32), v(k));
        } else {
            d.point(op(0), at_frame(k as i32), v(k));
        }
    }
    let offsets = |d: &ParamDelivery| -> Vec<u32> {
        d.changes.queues[0]
            .points
            .iter()
            .map(|p| p.sample_offset.get())
            .collect()
    };
    assert_eq!(offsets(&d).len(), room);
    // A grid point at full: dropped.
    d.grid_point(op(0), at_frame(1000), v(room));
    assert_eq!(offsets(&d).len(), room);
    assert_eq!(offsets(&d).last(), Some(&(room as u32 - 1)));
    assert_eq!(counters.snapshot().grid_points_dropped, 1);
    // A corner at full: the earliest grid point (offset 0) goes.
    d.point(op(0), at_frame(2000), v(room));
    let o = offsets(&d);
    assert_eq!((o[0], o.last().copied()), (1, Some(2000)));
    assert_eq!(counters.snapshot().grid_points_dropped, 2);
    assert_eq!(counters.snapshot().points_merged, 0);
    // Every other grid point goes before a corner is merged.
    for k in 1..grids {
        d.point(op(0), at_frame(2000 + k as i32), v(room + k));
    }
    assert_eq!(counters.snapshot().grid_points_dropped, 1 + grids as u64);
    assert_eq!(offsets(&d)[0], grids as u32, "only corners left");
    d.point(op(0), at_frame(3000), v(room + grids));
    assert_eq!(counters.snapshot().points_merged, 1);
    assert_eq!(offsets(&d).len(), room);
}

/// **The chunk's point storage is the pool budget, not parameters ×
/// room**: a delivery for 2 000 parameters (and its 64 spare slots)
/// prepared for 512- and 4096-frame chunks holds
/// `ParameterChanges::point_budget` points (a floor of
/// `FLOOR_POINTS + 1` a slot and a shared pool of `POOLED_QUEUES`
/// blocks of `room + 1`, the extra point kept for the bridge's carried
/// value), under a third of a full carried room per slot. (Reworded with
/// `PointBuf`: the chunk was `point_budget`, under a quarter of `room`,
/// and the carried value grew a queue on the bridge thread.)
#[test]
fn the_chunk_holds_the_pool_budget_not_params_times_room() {
    let (mut d, _) = delivery(2_000);
    for chunk in [512usize, 4096] {
        let room = d.prepare(chunk);
        assert_eq!(room, points_for(chunk));
        let slots = 2_000 + ParameterChanges::SPARE_QUEUES;
        let budget = slots * (ParameterChanges::FLOOR_POINTS + 1)
            + ParameterChanges::POOLED_QUEUES * (room + 1);
        assert_eq!(ParameterChanges::point_budget(slots, room), budget);
        assert_eq!(d.changes.point_storage(), budget, "at {chunk}");
        assert!(3 * budget < slots * (room + 1), "at {chunk}");
    }
}

/// **Up to the pool budget every point goes, without allocating; past
/// it each point is merged into its parameter's last, counted.** 1 000
/// parameters prepared for a 1024-frame chunk (a room of 289): the first
/// `POOLED_QUEUES` carry their full room, every other one its floor (a
/// step and a second value), points for different parameters arriving
/// interleaved, chunk after chunk inside the no-alloc gate, with nothing
/// merged. Then one more parameter needs a third point with the pool
/// spent: it replaces that parameter's last point (the chunk ends on the
/// latest value), counted once.
#[test]
fn up_to_the_pool_budget_nothing_merges_and_past_it_merges_counted() {
    const PARAMS: u32 = 1_000;
    const CHUNK: usize = 1024;
    let (mut d, counters) = delivery(PARAMS);
    let room = d.prepare(CHUNK);
    let moving = ParameterChanges::POOLED_QUEUES as u32;
    let mut spare = ParameterChanges::reserved_bridged(d.room(), d.points());
    let chunk = |d: &mut ParamDelivery, spare: &mut ParameterChanges, phase: usize| {
        d.begin();
        for k in 0..room {
            for id in 0..PARAMS {
                if k >= ParameterChanges::FLOOR_POINTS && id >= moving {
                    continue;
                }
                // Distinct from point to point, and a chunk's first
                // from the last chunk's last (else it is unchanged and
                // not sent).
                let v = ((k + id as usize + 4 * phase) % 8) as f64 / 8.0;
                d.point(op(id), at_frame((k * 28) as i32), v);
            }
        }
        for (i, q) in d.changes.queues.iter().enumerate() {
            let want = if (i as u32) < moving {
                room
            } else {
                ParameterChanges::FLOOR_POINTS
            };
            assert_eq!(q.points.len(), want);
            assert!(
                q.points
                    .windows(2)
                    .all(|w| w[0].sample_offset.get() < w[1].sample_offset.get())
            );
        }
        std::mem::swap(d.changes(), spare);
        d.handed_off(true);
        spare.clear();
    };
    chunk(&mut d, &mut spare, 0);
    assert_no_alloc::assert_no_alloc(|| {
        for phase in 1..4 {
            chunk(&mut d, &mut spare, phase);
        }
    });
    assert_eq!(counters.snapshot().points_merged, 0);

    // The pool spent, one more parameter takes a third point.
    // Odd sixteenths: none was sent before, so every point goes.
    d.begin();
    for k in 0..3 {
        for id in 0..=moving {
            d.point(op(id), at_frame(k), (2 * k + 1) as f64 / 16.0);
        }
    }
    let last = d.changes.queue(op(moving)).expect("queued");
    assert_eq!(last.points.len(), ParameterChanges::FLOOR_POINTS);
    assert_eq!(last.points.last().map(|p| p.value.get()), Some(5.0 / 16.0));
    assert_eq!(last.points.last().map(|p| p.sample_offset.get()), Some(2));
    assert_eq!(counters.snapshot().points_merged, 1);
}

/// One chunk of [`more_lanes_than_the_pool`]'s shape for `lanes` lanes
/// of a delivery prepared for 512-frame chunks: in time order, frame by
/// frame and lane by lane, a grid point on every 32nd frame, a corner 7
/// frames after each, and a corner on the chunk's last frame (a lane's
/// shape: its grid, its breakpoints, its chunk edge). Each lane's
/// values step through sevenths of a cycle shifted by `phase`, so every
/// point is a change (from its predecessor and from the last chunk's
/// last). Writes each lane's latest value into `latest` (one a lane).
fn lane_chunk(d: &mut ParamDelivery, latest: &mut [f64], phase: usize) {
    let lanes = latest.len() as u32;
    let mut k = 0;
    d.begin();
    for f in 0..512i32 {
        let grid = f % 32 == 0;
        if !(grid || f % 32 == 7 || f == 511) {
            continue;
        }
        for id in 0..lanes {
            let v = ((k + id as usize + 3 * phase) % 7 + 1) as f64 / 8.0;
            if grid {
                d.grid_point(op(id), at_frame(f), v);
            } else {
                d.point(op(id), at_frame(f), v);
            }
            latest[id as usize] = v;
        }
        k += 1;
    }
}

/// **More moving lanes than the pool has blocks: each parameter still
/// ends the chunk on its latest value, grid points go before corners,
/// every drop is counted, and nothing allocates**, past the pool. 300 lanes of a 600-parameter plugin
/// move in one 512-frame chunk, each with 16 grid points, 16 corners and
/// the chunk's last frame (33 points, inside the room of 273). The
/// first 256 to need a third point take the pool's 256 blocks and keep
/// all 33. The other 44 stay at their floor (two points, the third kept
/// for the bridge's carried value): each drops the 15 grid points
/// offered to its full queue, its first corner past the floor evicts
/// its one grid point (frame 0), and its later corners, with no grid
/// point left to evict, keep the latest value in the latest point's
/// place: 16 grid drops and 15 merges a lane, and the queue ends
/// `[7, 511]`, a corner and the latest value. Chunk after chunk inside
/// the no-alloc gate, each handed off as the bridge does.
#[test]
fn more_lanes_than_the_pool_end_on_their_latest_values_counted() {
    const PARAMS: u32 = 600;
    const LANES: u32 = 300;
    let (mut d, counters) = delivery(PARAMS);
    let room = d.prepare(512);
    assert_eq!(room, 273);
    let pooled = ParameterChanges::POOLED_QUEUES;
    assert_eq!(
        ParameterChanges::point_layout(d.room(), room),
        (ParameterChanges::FLOOR_POINTS + 1, pooled),
        "the delivery is pooled"
    );
    let spent = LANES as usize - pooled;
    let mut spare = ParameterChanges::reserved_bridged(d.room(), d.points());
    let check = |d: &mut ParamDelivery, latest: &[f64]| {
        for (id, &v) in latest.iter().enumerate() {
            let q = &d.changes.queues[id];
            assert_eq!(q.param_id, op(id as u32));
            let last = q.points.last().expect("a point");
            assert_eq!(
                (last.sample_offset.get(), last.value.get()),
                (511, v),
                "lane {id} ends on its latest value"
            );
            let offsets: Vec<u32> = q.points.iter().map(|p| p.sample_offset.get()).collect();
            if id < pooled {
                assert_eq!(offsets.len(), 33, "lane {id} holds a block");
            } else {
                assert_eq!(offsets, [7, 511], "lane {id}: corners before grid points");
            }
        }
    };
    let mut latest = vec![0.0; LANES as usize];
    lane_chunk(&mut d, &mut latest, 0);
    check(&mut d, &latest);
    assert_eq!(counters.snapshot().grid_points_dropped, spent as u64 * 16);
    assert_eq!(counters.snapshot().points_merged, spent as u64 * 15);
    std::mem::swap(d.changes(), &mut spare);
    d.handed_off(true);
    spare.clear();
    for phase in 1..4 {
        assert_no_alloc::assert_no_alloc(|| lane_chunk(&mut d, &mut latest, phase));
        check(&mut d, &latest);
        assert_no_alloc::assert_no_alloc(|| {
            std::mem::swap(d.changes(), &mut spare);
            d.handed_off(true);
            spare.clear();
        });
    }
    let stats = counters.snapshot();
    assert_eq!(stats.grid_points_dropped, 4 * spent as u64 * 16);
    assert_eq!(stats.points_merged, 4 * spent as u64 * 15);
    assert_eq!(stats.points_dropped, 0);
}

/// **A queue that took a block keeps its grid marks**: its floor's
/// marks move with its points into the block (`GridBits::fits`), so at
/// its room a corner still evicts its *earliest* grid point, the one
/// it took on its floor. A pooled delivery (600 parameters at a
/// 512-frame chunk, room 273): one parameter takes a grid point on
/// frame 0, a corner, then corners to its room (borrowing a block on
/// the way); a corner past the room evicts the frame-0 grid point.
#[test]
fn a_queue_keeps_its_grid_marks_when_it_takes_a_block() {
    let (mut d, counters) = delivery(600);
    let room = d.prepare(512);
    let v = |k: usize| if k.is_multiple_of(2) { 0.25 } else { 0.75 };
    d.begin();
    d.grid_point(op(0), at_frame(0), v(0));
    for k in 1..room {
        d.point(op(0), at_frame(k as i32), v(k));
    }
    let points = |d: &ParamDelivery| d.changes.queues[0].points.len();
    assert_eq!(points(&d), room);
    d.point(op(0), at_frame(1000), v(room));
    assert_eq!(points(&d), room);
    assert_eq!(d.changes.queues[0].points[0].sample_offset.get(), 1);
    let stats = counters.snapshot();
    assert_eq!((stats.grid_points_dropped, stats.points_merged), (1, 0));
}

/// **A chunk frame's offset is its frame against the chunk's own length**: the
/// last frame keeps its offset exactly, the frame at the length is refused and
/// counted once, and a frame far past it is refused the same way (never read
/// as the last frame).
#[test]
fn a_chunk_offset_is_the_frame_against_the_chunks_length() {
    let d = ParamDelivery::new([op(1)], Arc::<DeliveryCounters>::default());
    let len = Samples::new(100);
    assert_eq!(d.chunk_offset(99, len).map(Offset::get), Some(99));
    assert_eq!(d.losses().outside_chunk.get(), 0);
    assert_eq!(d.chunk_offset(100, len), None);
    assert_eq!(d.losses().outside_chunk.get(), 1);
    assert_eq!(d.chunk_offset(1 << 40, len), None);
    assert_eq!(d.losses().outside_chunk.get(), 2);
    assert_eq!(
        d.chunk_offset(0, Samples::new(0)),
        None,
        "an empty chunk has no frame"
    );
}
