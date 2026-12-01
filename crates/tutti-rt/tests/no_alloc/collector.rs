//! A cell the collector adopted is freed by its tick, never by the last reader.

use std::sync::Arc;
use std::thread::{self, ThreadId};

use tutti_rt::{Adopt, Collector, Mutex, Publisher};

/// A value that records the thread it drops on.
struct Witness(Arc<Mutex<Vec<ThreadId>>>);

impl Drop for Witness {
    fn drop(&mut self) {
        self.0.lock().push(thread::current().id());
    }
}

#[test]
fn a_cell_freed_by_the_collector_tick_not_the_last_reader() {
    let drops = Arc::new(Mutex::new(Vec::new()));
    let mut collector = Collector::new();
    let publisher = Publisher::new(Witness(Arc::clone(&drops)));
    publisher.adopt(&mut collector);
    let reader = publisher.reader();
    drop(publisher);

    let reader_thread = thread::spawn(move || {
        drop(reader);
        thread::current().id()
    })
    .join()
    .unwrap();
    assert!(
        drops.lock().is_empty(),
        "the last reader dropped, and freed nothing"
    );

    let _ = collector.tick();
    let freed_on = drops.lock().clone();
    assert_eq!(freed_on, [thread::current().id()]);
    assert_ne!(freed_on[0], reader_thread);
}

#[test]
#[should_panic(expected = "already has an adopter")]
fn a_second_adopter_of_one_cell_is_a_named_panic() {
    let publisher = Publisher::new(0_u8);
    let (mut first, mut second) = (Collector::new(), Collector::new());
    publisher.adopt(&mut first);
    // A clone of the publisher is the same cell.
    publisher.clone().adopt(&mut second);
}

#[test]
fn adopting_a_cell_twice_into_one_collector_changes_nothing() {
    let drops = Arc::new(Mutex::new(Vec::new()));
    let mut collector = Collector::new();
    let publisher = Publisher::new(Witness(Arc::clone(&drops)));
    publisher.adopt(&mut collector);
    publisher.clone().adopt(&mut collector);
    assert_eq!(collector.len(), 1);
    drop(publisher);
    let _ = collector.tick();
    assert_eq!(drops.lock().len(), 1, "freed once, by the tick");
}
