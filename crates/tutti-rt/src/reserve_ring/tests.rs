use super::*;

type Lane = (ReserveWriter<char, u64>, ReserveReader<char, u64>);

fn lane(keys: usize, room: usize) -> Lane {
    reserve_ring(keys, room, [])
}

fn drained(reader: &mut ReserveReader<char, u64>) -> Vec<Delivery<char, u64>> {
    let mut got = Vec::new();
    reader.drain(|d| got.push(d));
    got
}

fn level(key: usize, level: u64) -> Delivery<char, u64> {
    Delivery::Level { key, level }
}

/// A lane of no level room is refused at construction.
#[test]
#[should_panic(expected = "a reserve ring holds at least one level")]
fn no_level_room_is_refused() {
    let _ = lane(1, 0);
}

/// A key past the table is refused by name and sends nothing.
#[test]
fn an_unknown_key_is_refused_and_sends_nothing() {
    let (mut writer, mut reader) = lane(2, 4);
    assert_eq!(writer.send(2, 'x', Mark::Open), Err(UnknownKey(2)));
    assert_eq!(writer.send(9, 'x', Mark::Level(1)), Err(UnknownKey(9)));
    assert!(drained(&mut reader).is_empty());
    assert_eq!(reader.lost(), Losses::NONE);
}

/// Commands arrive in the order they were sent, as themselves.
#[test]
fn commands_arrive_in_order() {
    let (mut writer, mut reader) = lane(2, 4);
    writer.send(0, 'o', Mark::Open).unwrap();
    writer.send(0, 'v', Mark::Level(3)).unwrap();
    writer.send(1, 'w', Mark::Level(4)).unwrap();
    writer.send(0, 'c', Mark::Close).unwrap();
    let queued: Vec<_> = ['o', 'v', 'w', 'c'].map(Delivery::Queued).into();
    assert_eq!(drained(&mut reader), queued);
    assert_eq!(reader.lost(), Losses::NONE);
}

/// A drain delivers what was queued when it began, not what arrives during it.
#[test]
fn a_drain_is_bounded_by_what_was_queued() {
    let (mut writer, mut reader) = lane(2, 8);
    writer.send(0, 'v', Mark::Level(1)).unwrap();
    writer.send(0, 'v', Mark::Level(2)).unwrap();
    let mut applied = 0;
    reader.drain(|_| {
        applied += 1;
        writer.send(0, 'v', Mark::Level(3)).unwrap();
    });
    assert_eq!(applied, 2);
    assert_eq!(
        drained(&mut reader).len(),
        2,
        "the pushes wait for the next"
    );
}

/// A flood of levels past the room: the refused are counted exactly, and each
/// key's newest is delivered once after the queued ones.
#[test]
fn a_flood_of_levels_counts_the_refused_and_delivers_the_newest_per_key() {
    let (mut writer, mut reader) = lane(2, 4);
    for step in 0..40 {
        writer
            .send(step as usize % 2, 'v', Mark::Level(step))
            .unwrap();
    }
    assert_eq!(reader.lost(), Losses::lost(36));
    let got = drained(&mut reader);
    assert_eq!(got.len(), 4 + 2, "the queued four, then one per key");
    assert_eq!(got[4], level(0, 38));
    assert_eq!(got[5], level(1, 39));
    assert!(
        drained(&mut reader).is_empty(),
        "a parked level is taken once"
    );
}

/// A level parked while the drain runs is delivered after every level queued
/// before it, so the newest is the last delivered.
#[test]
fn a_parked_level_is_never_followed_by_an_older_queued_one() {
    let (mut writer, mut reader) = lane(1, 2);
    for step in 1..=3 {
        writer.send(0, 'v', Mark::Level(step)).unwrap();
    }
    let mut got = Vec::new();
    let mut sent = false;
    reader.drain(|d| {
        got.push(d);
        if !std::mem::replace(&mut sent, true) {
            writer.send(0, 'v', Mark::Level(4)).unwrap();
            writer.send(0, 'v', Mark::Level(5)).unwrap();
        }
    });
    got.extend(drained(&mut reader));
    assert_eq!(got.last(), Some(&level(0, 5)));
}

/// With the ring full of edges, an edge is refused, kept out and repaired in
/// key order after what the ring held; nothing counts it.
#[test]
fn a_refused_open_and_close_are_repaired_in_order() {
    let (mut writer, mut reader) = lane(2, 1);
    // The ring holds 1 + 2 * 2 + 16 = 21: fill it with brackets of key 0.
    for _ in 0..10 {
        writer.send(0, 'o', Mark::Open).unwrap();
        writer.send(0, 'c', Mark::Close).unwrap();
    }
    writer.send(0, 'o', Mark::Open).unwrap();
    writer.send(1, 'o', Mark::Open).unwrap();
    writer.send(0, 'c', Mark::Close).unwrap();
    let got = drained(&mut reader);
    assert_eq!(
        got[got.len() - 2..],
        [
            Delivery::Repair {
                key: 0,
                open: false
            },
            Delivery::Repair { key: 1, open: true }
        ],
        "the edges the ring refused arrive, in key order, after what it held"
    );
    assert_eq!(reader.lost(), Losses::NONE);
}

/// A lane built with a key open repairs a refused close of it as a close, though
/// the lane delivered no open; the only repair is that one.
#[test]
fn a_refused_close_of_a_key_the_lane_was_built_open_is_repaired() {
    let (mut writer, mut reader) = reserve_ring::<char, u64>(2, 1, [0]);
    // The ring holds 1 + 2 * 2 + 16 = 21: fill it with brackets of key 1.
    for _ in 0..10 {
        writer.send(1, 'o', Mark::Open).unwrap();
        writer.send(1, 'c', Mark::Close).unwrap();
    }
    writer.send(1, 'o', Mark::Open).unwrap();
    writer.send(0, 'c', Mark::Close).unwrap();
    let got = drained(&mut reader);
    assert_eq!(
        got[got.len() - 1],
        Delivery::Repair {
            key: 0,
            open: false
        },
        "the refused close of the seeded key arrives, after what the ring held"
    );
    assert_eq!(
        got.iter()
            .filter(|d| matches!(d, Delivery::Repair { .. }))
            .count(),
        1
    );
}

/// A refused close then an open of one key delivers both, in order: the close
/// is not lost to the sender's final side.
#[test]
fn a_refused_close_then_an_open_delivers_both() {
    let (mut writer, mut reader) = lane(2, 1);
    writer.send(0, 'o', Mark::Open).unwrap();
    assert_eq!(drained(&mut reader), [Delivery::Queued('o')]);
    for _ in 0..21 {
        writer.send(1, 'o', Mark::Open).unwrap();
    }
    writer.send(0, 'c', Mark::Close).unwrap();
    writer.send(0, 'o', Mark::Open).unwrap();
    let got = drained(&mut reader);
    assert_eq!(
        got[got.len() - 2..],
        [
            Delivery::Repair {
                key: 0,
                open: false
            },
            Delivery::Repair { key: 0, open: true }
        ]
    );
}

/// After a refused edge the key's later edges are kept out until the drain
/// takes the repair, then queue again.
#[test]
fn edges_queue_again_once_the_repair_is_taken() {
    let (mut writer, mut reader) = lane(1, 1);
    for _ in 0..19 {
        writer.send(0, 'o', Mark::Open).unwrap();
    }
    writer.send(0, 'c', Mark::Close).unwrap();
    let got = drained(&mut reader);
    assert_eq!(
        got.last(),
        Some(&Delivery::Repair {
            key: 0,
            open: false
        })
    );
    writer.send(0, 'o', Mark::Open).unwrap();
    assert_eq!(drained(&mut reader), [Delivery::Queued('o')]);
}

/// A level is refused unless the ring has more than the reserve vacant; an
/// edge is taken while any slot is.
#[test]
fn a_level_leaves_the_reserve_to_the_edges() {
    let (mut writer, mut reader) = lane(1, 2);
    for step in 0..4 {
        writer.send(0, 'v', Mark::Level(step)).unwrap();
    }
    assert_eq!(
        reader.lost(),
        Losses::lost(2),
        "two levels queued, two lost"
    );
    for _ in 0..9 {
        writer.send(0, 'o', Mark::Open).unwrap();
        writer.send(0, 'c', Mark::Close).unwrap();
    }
    let got = drained(&mut reader);
    assert!(
        !got.iter().any(|d| matches!(d, Delivery::Repair { .. })),
        "every edge fit the reserve"
    );
    assert_eq!(
        got.len(),
        2 + 18 + 1,
        "two levels, eighteen edges, the newest"
    );
}
