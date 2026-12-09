//! `MainThreadMarker::new` against the OS's main thread.
//!
//! The default harness runs every test on a thread it spawns, never the
//! process's main thread, so this target sets `harness = false` and runs its cases
//! through `tutti_fixtures::main_thread_cases`, on `main()`, which is the main thread.
#![allow(
    clippy::disallowed_methods,
    reason = "a test starts the threads it races, outside any executor"
)]

use tutti_platform::MainThreadMarker;

/// **The process's main thread holds a token.**
fn the_main_thread_holds_a_token() {
    assert!(MainThreadMarker::new().is_some());
}

/// **A thread the process spawns holds none.**
fn a_spawned_thread_holds_no_token() {
    let held = std::thread::spawn(|| MainThreadMarker::new().is_some())
        .join()
        .expect("the probe thread runs");
    assert!(!held);
}

/// **The token is the main thread's alone, from the first query on**: asking
/// from a spawned thread first leaves the answer on the main thread unchanged.
fn the_answer_does_not_depend_on_who_asked_first() {
    let spawned = std::thread::spawn(|| MainThreadMarker::new().is_some())
        .join()
        .expect("the probe thread runs");
    assert!(!spawned);
    assert!(MainThreadMarker::new().is_some());
}

fn main() {
    tutti_fixtures::main_thread_cases(tutti_fixtures::cases![
        the_main_thread_holds_a_token,
        a_spawned_thread_holds_no_token,
        the_answer_does_not_depend_on_who_asked_first,
    ]);
}
