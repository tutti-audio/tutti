#![doc = include_str!("../README.md")]
//!
//! ## What this is
//!
//! The code that differs by operating system or architecture, in one crate at the
//! bottom of tutti, so that every crate above it builds on every target. It names no
//! tutti crate; its dependencies are `std`, `async-executor`, `async-task` and the OS
//! bindings (`libc` on Unix, `windows` on Windows, `thread-priority` everywhere but the
//! web, `web-time`, `wasm-bindgen-futures` and `gloo-timers` on it).
//!
//! - [`Instant`] — a point on the monotonic clock, std's on a native target and
//!   `performance.now()` on the web, where std's `Instant::now` panics. It is a tutti
//!   type with std's arithmetic and no conversion to or from std's. `Duration` stays
//!   `std::time::Duration`; tutti has no wall clock.
//! - [`monotonic_ns`] / [`sleep_until_ns`] / [`instant_of_monotonic_ns`] /
//!   [`monotonic_ns_of`] — the OS monotonic clock, in nanoseconds, a sleep until an
//!   absolute deadline on it (it returns at once on the web, which cannot block),
//!   and the [`Instant`] of a reading and the reading of an [`Instant`].
//! - [`request_priority`] — asks the OS to raise the calling thread's priority
//!   and returns what it granted ([`PriorityOutcome`], [`Scheduling`]) or the
//!   refusal (never real time on Linux; always a refusal on the web).
//! - [`spawn_named`] — starts a named, optionally prioritised control-side
//!   thread whose body gets a [`StopToken`]; its [`ThreadHandle`] stops and
//!   joins on drop (or within a bound, `stop_within`) and reports a panic once
//!   ([`Panicked`]); on the web it fails as `Unsupported`. Outside this crate clippy
//!   refuses it (`disallowed-methods`), bar a real-time thread whose `#[expect]` says why.
//! - [`Executor`] — where tutti's background work runs: a run queue and a deadline queue
//!   that the caller's [`run_until_stalled`](Executor::run_until_stalled) and
//!   [`tick`](Executor::tick), or the [`Threads`] of
//!   [`spawn_threads`](Executor::spawn_threads) (native) or the [`PageDriver`] of
//!   `Executor::drive_on_page` (the web, on the browser's own queue), drive.
//!   [`spawn`](Executor::spawn) returns a [`Task`] that cancels on drop;
//!   [`unblock`](Executor::unblock) runs a blocking closure off the drive;
//!   [`spawn_dedicated`](Executor::spawn_dedicated) gives a long-lived future a thread
//!   of its own; [`Executor::sleep_until`] is a deadline as a future ([`Sleep`]);
//!   [`Executor::timer`] gives a [`Timer`] that makes them and keeps nothing alive, and
//!   [`Executor::downgrade`] a [`WeakExecutor`] that reaches the executor while it lives;
//!   [`join`] waits on the calling thread for a [`Task`] that runs elsewhere to end, and
//!   [`join_within`] waits at most a bound, handing the task back ([`Unjoined`]) past it
//!   and on a thread that drives an executor, where it cannot wait.
//! - [`MainThreadMarker`] — proof that the holder is on the process's main
//!   thread, made only where the OS says so (`!Send`, `!Sync`).
//! - [`Asset`] — where bytes come from, as every file entry point takes it
//!   (`impl Into<Asset>`): a path or shared bytes, or an app's own [`Open`]
//!   source that opens again and again, with an [`Identity`] to cache by (a
//!   path's carries its [`FileStamp`]). [`WriteTarget`] is where one write goes: a
//!   path, written staged and replacing by default (or refusing an existing file
//!   with [`create_new`](WriteTarget::create_new)), or a borrowed writer;
//!   [`Staged`] opens the temporary beside a path that a write target writes through, a
//!   [`StagedFile`] that syncs, closes and renames on `commit`, keeping the file in a
//!   [`StagedCommitError`] if that fails; [`InPlace`] opens a file at its path from the
//!   start, which nothing removes. The path implementations fail at `open` on the web.
//! - [`temp_beside`] — the [`NamedTempFile`] in a target's directory that every atomic
//!   replace of a file writes, syncs and persists: random name, the umask's mode, removed
//!   on drop.
//! - [`Deadline`] — when a wait's time is up, a rule over [`Instant`]s its caller
//!   takes: it reads no clock.
//! - [`with_no_denormals`] — runs a closure with subnormals flushed to zero and
//!   restores the mode after, unwinding included.
//!
//! An item belongs here only if it needs a `#[cfg]` on the platform or
//! architecture: each is a module whose platform version one `cfg_attr` chooses.
//! The asset edge is the exception: it has no `cfg`, because std's file calls
//! fail at run time on the web, and it sits here so every reader reaches it.
//! **The root is the API.** Every item is re-exported at the root
//! (`tutti_platform::monotonic_ns`); the modules are private.
//!
//! ## Safety
//!
//! This crate's `unsafe` is the OS calls and nothing else; each sits behind a safe
//! function, and a caller never sees it:
//!
//! - `monotonic_ns` (`clock/`): `clock_gettime` on Unix, `QueryPerformanceCounter`
//!   and `QueryPerformanceFrequency` on Windows.
//! - `sleep_until_ns` (`clock/sleep/absolute.rs`): the `clock_nanosleep` call on Linux and
//!   Android.
//! - `MainThreadMarker::new` (`current_thread/main_thread/`): the OS's "is this the main thread"
//!   query, one module per OS (on Windows, a `.CRT$XCU` initializer entry), and
//!   `MainThreadMarker::new_unchecked`, whose `# Safety` names the caller's duty (a
//!   test harness's constructor).
//! - `with_no_denormals` (`current_thread/denormals/`): saves, sets and restores the FPU control
//!   register with `asm!`, which has no safe spelling; its `# Soundness` docs say
//!   what it does and does not guarantee.
#![deny(missing_docs)]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![allow(
    clippy::disallowed_types,
    reason = "layer 0, below tutti-rt: the executor and thread edges wrap std's locks themselves"
)]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "a test starts the threads it races"
    )
)]

mod asset;
mod clock;
mod current_thread;
mod deadline;
// A loom build leaves the executor out (see the manifest).
#[cfg(not(loom))]
mod executor;
mod instant;
mod thread;

pub use asset::{
    Asset, FileStamp, Identity, InPlace, Open, ReadSeek, Staged, StagedCommitError, StagedFile,
    StagedKeep, WriteTarget, temp_beside,
};
pub use clock::{instant_of_monotonic_ns, monotonic_ns, monotonic_ns_of, sleep_until_ns};
pub use current_thread::{
    MainThreadMarker, PriorityOutcome, PriorityRequest, Scheduling, request_priority,
    with_no_denormals,
};
pub use deadline::Deadline;
#[cfg(not(loom))]
pub use executor::*;
pub use instant::Instant;
pub use tempfile::NamedTempFile;
pub use thread::{Panicked, StopToken, ThreadHandle, panic_message, spawn_named};
