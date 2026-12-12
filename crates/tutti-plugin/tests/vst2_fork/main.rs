//! The in-process VST2 node forked, on the process's main thread.
//!
//! A fork of an in-process plugin is made on the main thread only (`MainThreadMarker::new` asks
//! the OS), and the default harness runs every test on a thread it spawns: this target sets
//! `harness = false` and owns `main()` (`tutti_fixtures::main_thread_cases`).
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "this suite calls a plugin's C ABI directly, as a host does; the calls are the test"
)]

/// An allocation inside an `RtScope` aborts the running test.
#[global_allocator]
static ALLOC: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

#[path = "../support/param_reads.rs"]
mod param_reads;
mod vst2_in_process_fork;

fn main() {
    tutti_fixtures::main_thread_cases(vst2_in_process_fork::CASES);
}
