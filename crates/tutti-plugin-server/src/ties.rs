//! What the main thread and the render thread wake each other with.
//!
//! Nothing on either side sleeps for a guessed time: a thread that has nothing
//! to do waits on the event that gives it something.
//!
//! - **The render thread's wake** ([`Ties::wake`]) is a [`Bell`] the main thread
//!   rings after it queues a command, lends or recalls the Processor, or stops
//!   the thread. The render thread waits on it together with the audio
//!   connection.
//! - **The main thread's settle** ([`Settle`]) is a count the render thread
//!   raises ([`Notify::bump`]) after it takes a command, trades the Processor or
//!   hands something back, with a `tutti_rt` [`Unparker`]. The main thread reads
//!   the count, looks at what it waits for, and waits for the count to move
//!   ([`Settle::wait_past`]), so a change that lands between its look and its
//!   wait is not missed.
//! - **The main loop's bell** ([`Ties::bell`]) is the plugin's: it ends the
//!   loop's wait when a plugin calls the host from a thread of its own.
//!
//! A wait that must end is bounded by a [`Deadline`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tutti_platform::{Deadline, Instant};

use tutti_rt::{Mutex, Parker, Tally, TallyWriter, Unparker, parker, tally};

use crate::main_loop::Bell;

/// The main thread's end of the render thread's progress: see the module docs.
#[derive(Clone)]
pub(crate) struct Settle {
    progress: Arc<AtomicU64>,
    parker: Arc<Mutex<Parker>>,
}

/// The render thread's end of its progress.
pub(crate) struct Notify {
    progress: Arc<AtomicU64>,
    unparker: Unparker,
}

impl Notify {
    /// Tells the main thread the render thread has done something: raises the
    /// count and wakes a main thread that waits. Allocates nothing, takes no
    /// lock and never waits.
    pub(crate) fn bump(&self) {
        self.progress.fetch_add(1, Ordering::Release);
        self.unparker.unpark();
    }
}

impl Settle {
    /// The count now: read before looking at what is waited for.
    pub(crate) fn seen(&self) -> u64 {
        self.progress.load(Ordering::Acquire)
    }

    /// Waits until the count is past `seen`, or `deadline` has passed. It may
    /// return with the count unmoved (a spurious wake): the caller looks again
    /// and asks `deadline`.
    pub(crate) fn wait_past(&self, seen: u64, deadline: Deadline) {
        let now = Instant::now();
        if deadline.passed(now) {
            return;
        }
        let left = deadline.left(now).unwrap_or(Duration::MAX);
        self.parker
            .lock()
            .park_timeout(|| self.progress.load(Ordering::Acquire) != seen, left);
    }
}

/// Everything the main thread holds to wake the render thread and be woken by
/// it, and what the plugins it serves ring: made once, on the main thread, with
/// the session.
#[derive(Clone)]
pub(crate) struct Ties {
    /// What a plugin's call on any thread rings.
    pub(crate) bell: Bell,
    /// What ends the render thread's wait.
    pub(crate) wake: Bell,
    /// The render thread's progress.
    pub(crate) settle: Settle,
    /// Set when the host process has ended: the main loop then shuts down
    /// as it does when the control connection ends.
    pub(crate) host_gone: Arc<AtomicBool>,
    /// Commands for the render thread that the main thread could not queue
    /// ([`RenderLink::tell`](crate::render::RenderLink::tell)).
    pub(crate) commands_refused: Tally<u64>,
    /// One-way edits (an automation state, a track's info, a parameter write)
    /// the plugin refused: the wire has no reply to carry the refusal.
    pub(crate) edits_refused: Tally<u64>,
    /// Tasks of the server's (the render lane, a load's beat) that did not stop
    /// within their patience and were left running.
    pub(crate) detached: Tally<u64>,
    /// Render lanes that ended without handing their state back: they
    /// panicked, or were dropped under the executor's shutdown. A lane is
    /// counted when it is torn down, so this reads 0 while every lane runs.
    pub(crate) lanes_lost: Tally<u64>,
    /// Blocks the plugin wrote a NaN or an infinity in, each zeroed
    /// (`AudioPipeline`'s count).
    pub(crate) nonfinite_blocks: Tally<u64>,
    /// Parameter flushes the plugin failed between blocks: counted apart from
    /// the blocks it failed.
    pub(crate) flushes_failed: Tally<u64>,
}

/// The render thread's half of [`Ties`].
pub(crate) struct RenderTies {
    /// What the render thread waits on, with its connection.
    pub(crate) wake: Bell,
    /// How it tells the main thread.
    pub(crate) notify: Notify,
    /// Adds to [`Ties::detached`], for the thread that stops the lane.
    pub(crate) detached: TallyWriter<u64>,
    /// Adds to [`Ties::nonfinite_blocks`].
    pub(crate) nonfinite_blocks: TallyWriter<u64>,
    /// Adds to [`Ties::flushes_failed`].
    pub(crate) flushes_failed: TallyWriter<u64>,
}

/// A main thread's ties and the render thread's.
///
/// # Errors
///
/// The OS refused a bell.
pub(crate) fn ties() -> std::io::Result<(Ties, RenderTies)> {
    let (wake, bell) = (Bell::new()?, Bell::new()?);
    let progress = Arc::new(AtomicU64::new(0));
    let (unparker, parker) = parker();
    let detached = tally();
    let (nonfinite_blocks, flushes_failed) = (tally(), tally());
    Ok((
        Ties {
            bell,
            wake: wake.clone(),
            settle: Settle {
                progress: Arc::clone(&progress),
                parker: Arc::new(Mutex::new(parker)),
            },
            host_gone: Arc::default(),
            commands_refused: tally(),
            edits_refused: tally(),
            lanes_lost: tally(),
            detached: detached.clone(),
            nonfinite_blocks: nonfinite_blocks.clone(),
            flushes_failed: flushes_failed.clone(),
        },
        RenderTies {
            wake,
            notify: Notify { progress, unparker },
            detached: detached.writer(),
            nonfinite_blocks: nonfinite_blocks.writer(),
            flushes_failed: flushes_failed.writer(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **A bump from another thread ends a wait on the count**, and a bump
    /// before the wait ends it at once: the wait's limit outlasts the test
    /// harness's, so a wait that never wakes fails.
    #[test]
    fn a_bump_ends_a_wait_past_the_count_it_was_read_at() {
        let (ties, render) = super::ties().expect("bells");
        let seen = ties.settle.seen();
        let waiter = std::thread::spawn({
            let settle = ties.settle.clone();
            move || {
                settle.wait_past(
                    seen,
                    Deadline::after(Instant::now(), Duration::from_secs(600)),
                );
                settle.seen()
            }
        });
        render.notify.bump();
        assert!(waiter.join().expect("the waiter") > seen);

        let (ties, render) = super::ties().expect("bells");
        let seen = ties.settle.seen();
        render.notify.bump();
        ties.settle.wait_past(
            seen,
            Deadline::after(Instant::now(), Duration::from_secs(600)),
        );
        assert!(ties.settle.seen() > seen);
    }
}
