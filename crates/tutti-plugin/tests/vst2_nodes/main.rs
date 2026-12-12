//! VST2: the in-process node (feature `vst2`).
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "this suite calls a plugin's C ABI directly, as a host does; the calls are the test"
)]

/// An allocation inside an `RtScope` aborts the running test.
#[global_allocator]
static ALLOC: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

#[cfg(feature = "vst2")]
#[path = "../support/param_list.rs"]
mod param_list;
#[cfg(feature = "vst2")]
#[path = "../support/param_reads.rs"]
mod param_reads;
#[cfg(feature = "vst2")]
#[path = "../support/said_at.rs"]
mod said_at;
mod vst2_in_process;
mod vst2_in_process_transport;
mod vst2_project_time;
