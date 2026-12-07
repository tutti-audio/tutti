//! Plugins hosted in this process, through the session, on the process's main thread.
//!
//! A plugin hosted in process is driven from the main thread: a call through its handle
//! from any other thread hops to the session's update, and a fork for an export is made
//! there. `MainThreadMarker::new` asks the OS, and the default harness runs every test on a
//! thread it spawns, so this target sets `harness = false` and owns `main()`, which is the
//! main thread (`tutti_fixtures::main_thread_cases` answers the command line nextest
//! drives it with). The reference plugins load in process; a missing server is a failure,
//! never a skip.
#![allow(
    clippy::disallowed_methods,
    reason = "a test starts the threads it races, outside any executor"
)]

/// An allocation inside an `RtScope` aborts the running test.
#[global_allocator]
static ALLOC: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

#[cfg(feature = "clap")]
#[path = "../support/mod.rs"]
mod support;

// A plugin's parameter values, read through the host's mirror.
#[cfg(any(feature = "vst2", feature = "clap"))]
#[path = "../support/param_reads.rs"]
mod param_reads;

// Loading a plugin file, as a test does where an app runs the load.
#[cfg(feature = "plugin")]
#[path = "../support/loading.rs"]
mod loading;

// Modulation lanes on the reference VST2 plugin's parameters.
#[cfg(feature = "vst2")]
mod vst2_modulation;
// A plugin hosted in process through the session: the swap at a node, a restore, a port
// change. The reference CLAP plugin.
#[cfg(feature = "clap")]
mod plugin_in_process_main;
// A plugin hosted in process, as a load: the handle's last clone closes it on the main thread.
#[cfg(feature = "clap")]
mod plugin_load_main;
// A plugin declared as a node of a patch, hosted in process: the cases
// `tests/plugin` runs against a plugin server, with the same figures.
#[cfg(feature = "clap")]
#[path = "../support/plugin_decl.rs"]
mod decl;
#[cfg(feature = "clap")]
mod plugin_decl;
// What plugins hand to the main thread: each session runs its own, and `close` runs what is owed.
#[cfg(feature = "vst2")]
mod main_work;
// `typed` over a real format's own value map: the reference VST2 plugin's
// integer-ranged parameter, in process.
#[cfg(feature = "vst2")]
mod vst2_params;
// A hosted plugin's own event sources, served by the view's update: the
// reference CLAP plugin in process, with an editor open (an X11 window id).
#[cfg(all(feature = "clap", unix, not(target_os = "macos")))]
mod plugin_event_sources;
#[cfg(not(all(feature = "clap", unix, not(target_os = "macos"))))]
mod plugin_event_sources {
    /// No case here: the editor embeds into an X11 window id.
    pub(crate) const CASES: &[(&str, fn())] = &[];
}
// A virtual MIDI input's work: the main thread's proof, and a session that is gone.
#[cfg(feature = "midi-hardware")]
mod midi_virtual;
// A hosted plugin exported through a fork of its own server: fails without
// `plugin-server`, by design.
#[cfg(all(feature = "export", feature = "clap"))]
mod export_fork_plugin;

fn main() {
    let mut cases: Vec<(&str, fn())> = Vec::new();
    #[cfg(feature = "vst2")]
    cases.extend_from_slice(vst2_modulation::CASES);
    #[cfg(feature = "vst2")]
    cases.extend_from_slice(vst2_params::CASES);
    #[cfg(feature = "vst2")]
    cases.extend_from_slice(main_work::CASES);
    #[cfg(feature = "clap")]
    cases.extend_from_slice(plugin_in_process_main::CASES);
    #[cfg(feature = "clap")]
    cases.extend_from_slice(plugin_load_main::CASES);
    #[cfg(feature = "clap")]
    cases.extend_from_slice(plugin_decl::CASES);
    cases.extend_from_slice(plugin_event_sources::CASES);
    #[cfg(feature = "midi-hardware")]
    cases.extend_from_slice(midi_virtual::CASES);
    #[cfg(all(feature = "export", feature = "clap"))]
    cases.extend_from_slice(export_fork_plugin::CASES);
    tutti_fixtures::main_thread_cases(&cases);
}

// Starts a bounce, awaits its render and applies it.
#[cfg(all(feature = "export", feature = "clap"))]
#[path = "../support/bounced.rs"]
mod bounced;

// What an `update`'s events say it sent.
#[cfg(feature = "clap")]
#[path = "../support/committed.rs"]
mod committed;

// A node whose `prepare` panics above 90 kHz, which poisons the editor.
#[cfg(feature = "clap")]
#[path = "../support/grenade.rs"]
mod grenade;
