//! A value set through `NodeControls` the moment they show a rebuilt node must not be lost. It
//! takes two free cores to find a loss.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use tutti_session::{Patch, node};
use tutti_units::Gain;

use crate::TestSample;
use crate::support::{Level, TestId, level, session};

fn built(id: u32, settings: char) -> Patch<TestId, TestSample> {
    node(level(id), settings, |_| Level::new(2.0))
}

/// Several nodes, so that there is time between the first one's sharing and the end of the patch.
const NODES: u32 = 16;
const ROUNDS: u32 = 40;

#[test]
fn a_value_set_as_soon_as_the_new_node_shows_is_not_lost() {
    let patch = |settings| {
        (1..=NODES)
            .map(|id| built(id, settings))
            .collect::<Vec<_>>()
    };
    let mut lost = 0;
    for _ in 0..ROUNDS {
        let (session, _offline) = session();
        session.patch(patch('a')).unwrap();
        let controls = session.controls(level(1)).unwrap();
        let old = controls.now().level.to_cell();
        let is_spinning = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                is_spinning.store(true, Ordering::SeqCst);
                loop {
                    let now = controls.now().level.clone();
                    if !now.to_cell().ptr_eq(&old) {
                        now.store(Gain::new(7.0));
                        break;
                    }
                    std::hint::spin_loop();
                }
            });
            while !is_spinning.load(Ordering::SeqCst) {
                std::hint::spin_loop();
            }
            session.patch(patch('b')).unwrap();
        });
        let after = session.controls(level(1)).unwrap().now().level.load().get();
        lost += u32::from(after != 7.0);
    }
    assert_eq!(lost, 0, "of {ROUNDS} rounds");
}
