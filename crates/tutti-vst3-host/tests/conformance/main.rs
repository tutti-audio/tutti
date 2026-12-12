//! VST3 host conformance, correctness and robustness against the reference plugin (feature `conformance`).
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "this suite calls a plugin's C ABI directly, as a host does; the calls are the test"
)]
#![allow(
    clippy::disallowed_methods,
    reason = "a test starts the threads it races, outside any executor"
)]

#[cfg(feature = "conformance")]
#[path = "../support/conformance.rs"]
mod conformance_support;
#[cfg(feature = "conformance")]
#[path = "../support/probe.rs"]
mod probe;
// The one copy of `active`: `conformance_support` already loads it.
#[cfg(feature = "conformance")]
use conformance_support::active;

// `assert_no_alloc` is inert unless `RtAllocCheck` is the global allocator. It
// does nothing outside an `assert_no_alloc` closure, so the other tests here are
// unaffected.
#[global_allocator]
static A: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

mod vst3_audio_correctness;
mod vst3_busy_list;
mod vst3_com_dispatch;
mod vst3_conformance_blocks;
mod vst3_conformance_controller;
mod vst3_conformance_interfaces;
mod vst3_conformance_modes;
mod vst3_editor;
mod vst3_misbehaving_plugin;
mod vst3_process_no_alloc;
mod vst3_run_loop;
mod vst3_traits;
mod vst3_view_input;
mod vst3_view_teardown;
