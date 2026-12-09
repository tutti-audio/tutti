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
//! [`Helpers::for_each`] runs `exec(plugin, i)` for each index: every
//! participant claims indices from one counter, and the caller drains what the
//! helpers left, so every index runs exactly once when `request_exec` returns,
//! whatever the number of participants, one included.
//!
//! The helpers may be busy: the caller can itself be a participant of a graph
//! block running on the same pool. `for_each` then answers `false` and runs
//! nothing, as with no helpers: the plugin's own fallback is never worse than
//! running the tasks alone on the caller, and the request never waits on the
//! job it was made from.
//!
//! The tasks borrow the plugin through `for_each`'s non-`'static` job, which
//! `Helpers` owes is not running once `for_each` returns, so the plugin is
//! valid for every `exec` call.
//!
//! Nothing here allocates, locks or frees: the request lives on `process`'s
//! stack.

use std::cell::Cell;
use std::ptr;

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
    /// all have run, or `false`, having run none, when the helpers refuse.
    fn run(&self, num_tasks: u32) -> bool {
        if num_tasks == 0 {
            return true;
        }
        // SAFETY: `plugin` is the instance's live plugin (see `new`) and
        // `clap_plugin` is `Sync`, so the job may share the reference.
        let plugin = unsafe { &*self.plugin };
        let exec = self.exec;
        self.helpers.for_each(num_tasks, &|i| {
            let _task = InTask::enter();
            // SAFETY: (a) `exec` is the entry CLAP defines for host pool threads
            // to call concurrently during `process` (`ext/thread-pool.h`), and
            // `plugin` is live for the whole `process` call under the audio
            // claim. (b) The job is a `&dyn Fn + Sync` with a borrowed
            // lifetime, so safe code cannot keep it past `Helpers::try_run` or
            // `for_each`, and no participant calls `exec` after `request_exec`
            // returns. (c) The only lifetime erasure is tutti-rt's
            // loom-modelled `JobGate`, which owes that no participant is inside
            // the job once `for_each` returns.
            unsafe { exec(ptr::from_ref(plugin), i) };
        })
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
