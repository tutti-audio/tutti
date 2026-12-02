//! Nodes through the session: mix, mode, multiband params, reverbs and the sampler. The binary installs
//! `RtAllocCheck`, so an allocation inside an `assert_no_alloc` closure aborts.
#![allow(
    clippy::disallowed_methods,
    reason = "a test starts the threads it races, outside any executor"
)]
#![allow(
    unreachable_pub,
    reason = "a node declared with the cells form is the `Node` of its pub config, so it is pub"
)]

#[global_allocator]
static ALLOC: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

// The offline sessions the files share.
mod bus_strip;
#[path = "../support/committed.rs"]
mod committed;
#[path = "../support/declared.rs"]
mod declared;
mod halve_rig;
mod multiband_params;
mod node_mix;
mod node_mode;
mod node_settings;
#[path = "../support/offline.rs"]
mod offline;
mod param_units;
mod reverb_nodes;
mod silenced_event;
// A sampler node the graph adds reads the session's tempo map (doc 020, stage 5).
#[cfg(feature = "sampler")]
mod sampler_tempo;
// A placed voice declared in a patch starts on its beat and is as wide as its config says.
#[cfg(feature = "sampler")]
mod placed_voice;
// A stream or a clip opened on the spawner lands in `update()` (doc 030, A5 and A6).
#[cfg(feature = "sampler")]
mod sampler_loads;
// A load is a value and its handle the app's (`load_audio`).
#[cfg(feature = "sampler")]
mod audio_loads;
// A load and a disk stream on an `f64` session.
#[cfg(feature = "sampler")]
mod f64_loads;
// A voice of either tier arrives where the compiler puts it (doc 025 stage 5).
#[cfg(feature = "sampler")]
mod tier_alignment;
// A sampler voice's window written through the session's verbs.
#[cfg(feature = "sampler")]
mod sampler_values;

// Starts a bounce, awaits its render and applies it.
#[cfg(feature = "export")]
#[path = "../support/bounced.rs"]
mod bounced;
// A streamed voice declared through `Session::patch` builds a live voice every time.
#[cfg(feature = "sampler")]
mod streamed_patch;
