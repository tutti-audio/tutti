//! Serving `clap.thread-pool`: a plugin's `request_exec(host, n)` from inside
//! its `process` runs `exec(plugin, 0..n)` on the [`Helpers`] the block was
//! lent, and returns once every task has run.
//!
//! # Which calls are served
//!
//! `ext/thread-pool.h` allows the call only from the audio thread, inside
//! `process`, and never from the pool; the host "should check that the
//! plugin is within the process call, and if not, reject". The check is a
//! thread-local: `process` serves a [`PoolRequest`] on its own thread for
//! exactly the span of the plugin's `process` call, and `request_exec` serves
//! a call only on the thread serving one, for the same instance. Every other
//! call (outside `process`, on another thread, from another instance, or
//! from inside a task, since the request is taken while it runs) is refused
//! with `false`, and the plugin runs its tasks itself, as the header tells it
//! to. So is every call of a block that was lent no helpers.
//!
//! # Running the tasks
//!
//! The helpers run one job; each participant claims task indices from a shared
//! counter until none is left, so every index runs exactly once whatever
//! the number of participants, one included ([`tutti_graph_node::CallerOnly`]
//! runs them all on the caller). [`Helpers::try_run`] returns `true` only once
//! no participant is inside the job, so every task's writes happen-before the
//! plugin reads them (the trait's contract). After `true` the caller drains
//! the same counter itself, so whatever the helpers did (ran every index, some,
//! or none) every index has run exactly once when `request_exec` returns.
//!
//! The helpers may be busy: the caller can itself be a participant of a graph
//! block running on the same pool. The request is then refused
//! (`try_run` returns `false`), as with no helpers: the plugin's own fallback is
//! never worse than running the tasks alone on the caller, and the request
//! never waits on the job it was made from.
//!
//! # Why the tasks may borrow the request
//!
//! The job borrows `request_exec`'s stack (the task counter) and the plugin.
//! `Helpers` is a safe trait, and the job's borrowed, non-`'static` lifetime
//! means safe code cannot keep it past `try_run`. The only lifetime erasure is
//! `tutti-rt`'s loom-modelled `JobGate` (`WorkerPool` and the test gate go
//! through it; `CallerOnly` runs the job on the caller), which owes that no
//! participant is inside the job once `try_run` returns. So the plugin and the
//! counter are valid for every `exec` call. The caller's drain makes
//! exactly-once independent of what the helpers ran: an early `true` costs
//! parallelism, never a skipped or repeated task.
//!
//! Nothing here allocates, locks or frees: the request lives on `process`'s
//! stack, the counter on `request_exec`'s.

use std::cell::Cell;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use clap_sys::plugin::clap_plugin;
use tutti_graph_node::Helpers;

/// The plugin's `clap_plugin_thread_pool::exec`.
pub(crate) type ExecFn = unsafe extern "C" fn(plugin: *const clap_plugin, task_index: u32);

/// What one `process` call lends its `request_exec` calls: the block's
/// helpers and the instance's plugin and `exec`.
pub(crate) struct PoolRequest<'a> {
    /// The instance's host, which `request_exec` matches against the
    /// `host_data` it is called with.
    host: usize,
    helpers: &'a dyn Helpers,
    plugin: *const clap_plugin,
    exec: ExecFn,
}

thread_local! {
    /// The request this thread's current `process` call serves, or null.
    /// `const`-initialised with no destructor, so reading it allocates
    /// nothing.
    static CURRENT: Cell<*const PoolRequest<'static>> = const { Cell::new(ptr::null()) };
    /// Whether this thread is running a served task.
    static IN_TASK: Cell<bool> = const { Cell::new(false) };
}

/// Whether the calling thread is running a task of a served `clap.thread-pool`
/// request: the audio thread waits for it, so it is held to the audio
/// thread's rules. Allocation-free.
pub(crate) fn in_served_task() -> bool {
    IN_TASK.with(Cell::get)
}

impl<'a> PoolRequest<'a> {
    /// A request for `plugin`'s `exec` on `helpers`, for the instance whose
    /// host is `host`. `plugin` must stay valid while the request is served;
    /// the caller (`process`) holds the plugin's audio claim for it, and
    /// `exec` is that plugin's own entry.
    pub(crate) fn new(
        host: usize,
        helpers: &'a dyn Helpers,
        plugin: *const clap_plugin,
        exec: ExecFn,
    ) -> Self {
        Self {
            host,
            helpers,
            plugin,
            exec,
        }
    }

    /// Run `process` (the plugin's `process` call) with this as the request
    /// `request_exec` serves on this thread, and stop serving it when
    /// `process` returns or unwinds.
    pub(crate) fn serve<R>(&self, process: impl FnOnce() -> R) -> R {
        let _served = Swap::new(ptr::from_ref(self).cast::<PoolRequest<'static>>());
        process()
    }

    /// Run `exec(plugin, 0..num_tasks)` on the helpers and return `true` when
    /// all have run, or return `false` at once, having run none, when the
    /// helpers refuse.
    fn run(&self, num_tasks: u32) -> bool {
        if num_tasks == 0 {
            return true;
        }
        let tasks = Tasks {
            next: AtomicU64::new(0),
            num_tasks: u64::from(num_tasks),
            plugin: self.plugin,
            exec: self.exec,
        };
        let wake = (num_tasks as usize).min(self.helpers.participants());
        // Each participant runs the plugin's DSP under the audio thread's float
        // mode, as the helpers run a node's.
        let ran = self.helpers.try_run(wake, &|_| {
            tutti_platform::with_no_denormals(|| {
                let _task = InTask::enter();
                tasks.drain();
            });
        });
        if !ran {
            return false;
        }
        // The caller is a participant: it claims what the helpers left (every
        // index when they ran nothing), so each index runs exactly once
        // whatever the helpers did. Nothing is left once they ran it all.
        tutti_platform::with_no_denormals(|| {
            let _task = InTask::enter();
            tasks.drain();
        });
        true
    }
}

/// Marks this thread as running a served task until dropped.
struct InTask(bool);

impl InTask {
    fn enter() -> Self {
        Self(IN_TASK.with(|t| t.replace(true)))
    }
}

impl Drop for InTask {
    fn drop(&mut self) {
        IN_TASK.with(|t| t.set(self.0));
    }
}

/// Sets this thread's served request, restoring the previous one on drop
/// (return or unwind). Private and never forgotten: only
/// [`PoolRequest::serve`] and [`request_exec`] make one, each on its own
/// stack for one call.
struct Swap {
    prev: *const PoolRequest<'static>,
}

impl Swap {
    fn new(to: *const PoolRequest<'static>) -> Self {
        Self {
            prev: CURRENT.with(|c| c.replace(to)),
        }
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        CURRENT.with(|c| c.set(self.prev));
    }
}

/// The tasks of one request, claimed by index.
struct Tasks {
    /// The next unclaimed index. 64-bit so that `num_tasks` near `u32::MAX`
    /// plus one overshoot per participant cannot wrap.
    next: AtomicU64,
    num_tasks: u64,
    plugin: *const clap_plugin,
    exec: ExecFn,
}

// SAFETY: `exec` is the entry point CLAP defines for the host's pool threads
// to call, concurrently, during the plugin's `process` (`ext/thread-pool.h`);
// the counter is an atomic. `plugin` is valid for every `exec` call: a call
// runs inside the job or the caller's drain, both inside `request_exec`, which
// is inside `process` under the audio claim. The job's borrowed, non-`'static`
// lifetime means safe code cannot keep it past `try_run`; the only lifetime
// erasure is `tutti-rt`'s `JobGate` (`WorkerPool` and the test gate go through
// it), so no participant is inside the job once `try_run` returns.
unsafe impl Sync for Tasks {}

impl Tasks {
    /// Claim and run tasks until none is left.
    fn drain(&self) {
        loop {
            // `Relaxed`: the counter only hands out distinct indices; the
            // tasks' own writes are ordered by the pool's return.
            let i = self.next.fetch_add(1, Ordering::Relaxed);
            if i >= self.num_tasks {
                return;
            }
            // SAFETY: see `impl Sync for Tasks`; `i < num_tasks <= u32::MAX`, so
            // the cast is exact.
            unsafe { (self.exec)(self.plugin, i as u32) };
        }
    }
}

/// `clap_host_thread_pool::request_exec` for the instance whose host is
/// `host`: whether every task ran (module docs).
pub(crate) fn request_exec(host: usize, num_tasks: u32) -> bool {
    let current = CURRENT.with(Cell::get);
    if current.is_null() {
        return false;
    }
    // SAFETY: only a `Swap` sets the thread-local to non-null, from `serve`,
    // to a request that outlives the `serve` call; the `Swap` lives on
    // `serve`'s stack, is never forgotten, and restores the previous value
    // when `serve` returns or unwinds, on this same thread. So a non-null
    // value is a request still being served.
    let request = unsafe { &*current };
    if request.host != host {
        return false;
    }
    // Taken while the tasks run, so a call from inside one is refused.
    let _taken = Swap::new(ptr::null());
    request.run(num_tasks)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn current() -> *const PoolRequest<'static> {
        CURRENT.with(Cell::get)
    }

    /// The served request is cleared when the span ends, by return or by
    /// unwind, so a later `request_exec` on this thread finds nothing (the
    /// integration test `a_request_after_process_returns_is_refused` covers
    /// the call; a stale pointer there would be a dangling read it cannot
    /// observe reliably).
    #[test]
    fn a_swap_restores_the_previous_request_on_return_and_unwind() {
        let fake = std::ptr::NonNull::<PoolRequest<'static>>::dangling().as_ptr()
            as *const PoolRequest<'static>;
        {
            let _s = Swap::new(fake);
            assert_eq!(current(), fake);
            {
                let _taken = Swap::new(ptr::null());
                assert!(current().is_null());
            }
            assert_eq!(current(), fake, "the inner span restores the outer");
        }
        assert!(current().is_null());
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _s = Swap::new(fake);
            panic!("unwind through the span");
        }));
        assert!(unwound.is_err());
        assert!(current().is_null(), "an unwind restores too");
    }
}
