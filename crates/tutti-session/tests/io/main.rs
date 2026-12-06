//! The session's I/O edges: devices and their restart, the pump, the inlets and the taps.
#![allow(
    clippy::disallowed_methods,
    reason = "a test starts the threads it races, outside any executor"
)]
#![allow(
    unreachable_pub,
    reason = "a node declared with the cells form is the `Node` of its pub config, so it is pub"
)]

/// An allocation inside an `RtScope` aborts the running test.
#[global_allocator]
static ALLOC: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

// The device-free device tests (`ManualStreamDriver`): `device` is a feature,
// so this suite runs under it (CI's dark-features job runs the crate with every
// feature on; a workspace run does not turn it on).
// A session changes clock between the system clock and a sound card.
#[cfg(feature = "device")]
mod clock_switch;
#[cfg(feature = "device")]
mod device;
#[cfg(feature = "capture")]
mod device_input;
#[cfg(feature = "device")]
mod device_listing;
#[cfg(feature = "device")]
mod f64_device;
#[cfg(feature = "capture")]
mod input_follow;
// A streamed voice re-declared before the block that returns its old node.
#[cfg(all(feature = "device", feature = "sampler"))]
mod streamed_readd;
// An `f64` session's take.
#[cfg(all(feature = "capture", feature = "sampler"))]
mod f64_takes;
// A restart onto another rate, width or block, and the MIDI clock's re-rate.
#[cfg(all(feature = "device", feature = "midi"))]
mod device_midi_clock;
// A sink is sent at the time of each event's frame.
#[cfg(feature = "analyze")]
mod analyzer;
#[cfg(all(feature = "device", feature = "midi"))]
mod device_midi_out_timing;
#[cfg(feature = "device")]
mod device_restart;
// The pump over a tap and a decoded file.
mod event_inlet;
mod event_tap;
#[cfg(feature = "record")]
mod file_in_pump;
mod inlet;
// A node's audio-thread log, emitted as `tracing` events.
#[cfg(feature = "device")]
mod rt_log;
mod tap_close;
mod tap_ends;
#[cfg(feature = "record")]
mod tap_to_wav_roundtrip;
// A take's recording flag, as a hosted plugin is told it.
#[cfg(all(feature = "capture", feature = "clap"))]
#[path = "../support/loading.rs"]
mod loading;
// Takes: a recording placed on the graph's clock, punched, and reported.
#[cfg(feature = "capture")]
mod takes;

// What an `update`'s events say it sent.
#[path = "../support/committed.rs"]
mod committed;

// Starts a bounce, awaits its render and applies it.
#[cfg(feature = "export")]
#[path = "../support/bounced.rs"]
mod bounced;

// A plain node declared under a key and wired to the main output.
#[path = "../support/declared.rs"]
mod declared;
