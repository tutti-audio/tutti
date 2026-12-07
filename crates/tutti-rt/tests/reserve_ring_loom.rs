//! A `loom` model of [`reserve_ring()`]: the shipped code, whose ring and
//! cells are loom's under the flag.
//!
//! ```text
//! cargo xtask loom reserve_ring_loom   # LOOM_MAX_PREEMPTIONS=3, with --cfg loom
//! ```
//!
//! One key's sender runs a script of edges and levels on one thread while the
//! main thread drains, then twice more after the sender joins. The delivered
//! brackets are folded into a side (open true, close false); over every
//! interleaving within the preemption bound:
//!
//! - **no two consecutive opens** are delivered for a key, and none closes a
//!   bracket that is not open;
//! - **no close is lost**: after the final drains the delivered side equals the
//!   sender's last edge;
//! - **a level is never lost**: the last level delivered for the key is the
//!   newest the sender wrote;
//! - **an edge is never refused while a reserve slot is free**: a sender that
//!   sends no more edges than the reserve, after any levels, has every edge
//!   delivered as itself, never as a repair.

#![cfg(loom)]

use loom::thread;
use tutti_rt::{Delivery, Mark, ReserveReader, reserve_ring};

type Item = (char, u64);

/// The delivered commands, flattened: a repair is its edge, a level its value.
fn collect(reader: &mut ReserveReader<Item, u64>, out: &mut Vec<Item>, repairs: &mut usize) {
    reader.drain(|d| match d {
        Delivery::Queued(item) => out.push(item),
        Delivery::Repair { open, .. } => {
            *repairs += 1;
            out.push((if open { 'O' } else { 'C' }, 0));
        }
        Delivery::Level { level, .. } => out.push(('v', level)),
    });
}

/// Folds the delivered edges, asserting none opens an open bracket nor closes a
/// closed one; returns the final side.
fn side(delivered: &[Item]) -> bool {
    let mut open = false;
    for &(kind, _) in delivered {
        match kind {
            'o' | 'O' => {
                assert!(!open, "two consecutive opens delivered: {delivered:?}");
                open = true;
            }
            'c' | 'C' => {
                assert!(open, "a close of a closed bracket: {delivered:?}");
                open = false;
            }
            _ => {}
        }
    }
    open
}

fn last_level(delivered: &[Item]) -> Option<u64> {
    delivered.iter().rev().find(|i| i.0 == 'v').map(|i| i.1)
}

/// Brackets that fill the reserve: a lane of one key has 18 reserve slots and
/// one level slot, so nine brackets leave one slot.
fn fill(sender: &mut tutti_rt::ReserveWriter<Item, u64>) {
    for _ in 0..9 {
        sender.send(0, ('o', 0), Mark::Open).unwrap();
        sender.send(0, ('c', 0), Mark::Close).unwrap();
    }
}

/// A nearly full ring refuses edges and levels while the drain runs: every
/// bracket the sender made arrives in order, and the newest level last.
#[test]
fn a_refused_edge_is_repaired_and_the_newest_level_arrives() {
    loom::model(|| {
        let (mut sender, mut reader) = reserve_ring::<Item, u64>(1, 1, []);
        fill(&mut sender);
        let producer = thread::spawn(move || {
            sender.send(0, ('o', 0), Mark::Open).unwrap();
            sender.send(0, ('v', 1), Mark::Level(1)).unwrap();
            sender.send(0, ('c', 0), Mark::Close).unwrap();
            sender.send(0, ('o', 0), Mark::Open).unwrap();
            sender.send(0, ('c', 0), Mark::Close).unwrap();
            sender.send(0, ('v', 3), Mark::Level(3)).unwrap();
        });
        let (mut delivered, mut repairs) = (Vec::new(), 0);
        collect(&mut reader, &mut delivered, &mut repairs);
        producer.join().unwrap();
        collect(&mut reader, &mut delivered, &mut repairs);
        collect(&mut reader, &mut delivered, &mut repairs);
        assert!(
            !side(&delivered),
            "the last edge was a close: {delivered:?}"
        );
        assert_eq!(last_level(&delivered), Some(3), "the newest level arrived");
    });
}

/// A lane built with key 0 open, its ring filled to the last slot by key 1's
/// edges: key 0's close is refused or lands while the drain races it, and the
/// drains deliver exactly one close of key 0, never an open, though no open of
/// key 0 was delivered by this lane.
#[test]
fn a_refused_close_of_a_seeded_open_key_is_repaired() {
    loom::model(|| {
        let (mut sender, mut reader) = reserve_ring::<Item, u64>(2, 1, [0]);
        for _ in 0..10 {
            sender.send(1, ('o', 1), Mark::Open).unwrap();
            sender.send(1, ('c', 1), Mark::Close).unwrap();
        }
        sender.send(1, ('o', 1), Mark::Open).unwrap();
        let producer = thread::spawn(move || sender.send(0, ('c', 0), Mark::Close).unwrap());
        let mut closes = 0;
        let mut drain = |reader: &mut ReserveReader<Item, u64>| {
            reader.drain(|d| match d {
                Delivery::Queued(('c', 0))
                | Delivery::Repair {
                    key: 0,
                    open: false,
                } => {
                    closes += 1;
                }
                Delivery::Repair { key: 0, open: true } => panic!("opened"),
                _ => {}
            })
        };
        drain(&mut reader);
        producer.join().unwrap();
        drain(&mut reader);
        assert_eq!(closes, 1);
    });
}

/// The sender's last edge is an open: the delivered side ends open.
#[test]
fn the_last_open_is_delivered_when_the_ring_is_full() {
    loom::model(|| {
        let (mut sender, mut reader) = reserve_ring::<Item, u64>(1, 1, []);
        fill(&mut sender);
        let producer = thread::spawn(move || {
            sender.send(0, ('o', 0), Mark::Open).unwrap();
            sender.send(0, ('c', 0), Mark::Close).unwrap();
            sender.send(0, ('o', 0), Mark::Open).unwrap();
        });
        let (mut delivered, mut repairs) = (Vec::new(), 0);
        collect(&mut reader, &mut delivered, &mut repairs);
        producer.join().unwrap();
        collect(&mut reader, &mut delivered, &mut repairs);
        collect(&mut reader, &mut delivered, &mut repairs);
        assert!(side(&delivered), "the last edge was an open: {delivered:?}");
    });
}

/// Levels fill every slot the reserve does not hold, then at most the reserve's
/// worth of edges follow: none is refused, so no drain repairs one.
#[test]
fn no_edge_is_refused_while_a_reserve_slot_is_free() {
    loom::model(|| {
        let (mut sender, mut reader) = reserve_ring::<Item, u64>(1, 2, []);
        let producer = thread::spawn(move || {
            for step in 0..4 {
                sender.send(0, ('v', step), Mark::Level(step)).unwrap();
            }
            fill(&mut sender);
        });
        let (mut delivered, mut repairs) = (Vec::new(), 0);
        collect(&mut reader, &mut delivered, &mut repairs);
        producer.join().unwrap();
        collect(&mut reader, &mut delivered, &mut repairs);
        assert_eq!(repairs, 0, "an edge was refused with a reserve slot free");
        let edges = delivered.iter().filter(|i| i.0 != 'v').count();
        assert_eq!(edges, 18, "every edge arrived as itself");
        assert!(!side(&delivered));
    });
}
