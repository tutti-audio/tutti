//! Offline render through the session: bounce, cancel and the forks of every node kind.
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

// `Session::new` is a full session: it bounces.
#[cfg(feature = "export")]
mod new_session;
// Stems: a node's own output beside the main output, aligned to it, in one pass.
#[cfg(feature = "export")]
mod bounce_stems;
// A bounce's `replace`: a path that exists is refused unless the bounce replaces it.
#[cfg(feature = "export")]
mod bounce_replace;
// A bounce's dither: triangular unless it says otherwise.
#[cfg(feature = "export")]
mod bounce_dither;
// Stopping an export and reading its progress (`BounceHandle`).
#[cfg(feature = "export")]
mod export_cancel;
// What an export renders and forks: the graph's own latency and tail, a
// prepare hook's edit and timeline, a fork's isolation from live playback,
// and where a fork is built and dropped.
#[cfg(feature = "export")]
mod export_fork;
#[cfg(feature = "export")]
mod f64_export;
// What a bounce's nodes log on the audio thread, as `tracing` events.
#[cfg(feature = "export")]
mod rt_log;
// A parallel export is bit-identical to the one-participant one.
#[cfg(feature = "export")]
mod export_parallel;
// What a bounce keeps past its range for the sampler's nodes, and a voice pool's fork.
#[cfg(all(feature = "export", feature = "sampler"))]
mod bounce_sampler;
// A bounce at a rate a node does not run at is refused.
#[cfg(feature = "export")]
mod bounce_rates;
// A disk stream: opened, primed and bounced, and ended by the session's drop.
#[cfg(all(feature = "export", feature = "sampler"))]
mod streaming;
// A sampler voice (memory and disk) exported through a fork.
#[cfg(all(feature = "export", feature = "sampler"))]
mod export_fork_sampler;
// A SoundFont, a polysynth and their clip, exported through a fork.
#[cfg(all(
    feature = "export",
    feature = "midi",
    feature = "synth",
    feature = "soundfont"
))]
mod export_fork_synth;

// A General MIDI setup's bounce ends at the tail its nodes report, not their ceiling.
#[cfg(all(
    feature = "export",
    feature = "midi",
    feature = "synth",
    feature = "soundfont"
))]
mod bounce_general_midi;

// Starts a bounce, awaits its render and applies it.
#[cfg(feature = "export")]
#[path = "../support/bounced.rs"]
mod bounced;

// A plain node declared under a key and wired to the main output.
#[path = "../support/declared.rs"]
mod declared;

// Two nodes in any sample format and a figure `f32` cannot hold.
#[cfg(feature = "export")]
#[path = "../support/f64_nodes.rs"]
mod f64_nodes;
