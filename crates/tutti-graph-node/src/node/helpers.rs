//! [`Helpers`]: the helper threads a node may borrow for one call.

use std::sync::atomic::{AtomicU64, Ordering};

use tutti_platform::with_no_denormals;

/// What a node may borrow helper threads from: [`Io::helpers`](crate::Io::helpers)
/// lends one outside a spread block.
///
/// # Contract
///
/// [`try_run`](Self::try_run) calls `job(0)` on the calling thread and
/// `job(i)` on at most [`participants`](Self::participants)` - 1` other
/// threads, each `i` distinct and in `1..participants`, and returns `true`
/// only once no call of `job` is still running. When the threads are busy (with
/// another caller's job, or the job this call is made from) it runs nothing
/// and returns `false`; it never waits for them. The job is correct with any
/// number of participants, one included. On the audio thread it does not
/// allocate or lock.
///
/// An implementation that erases `job`'s lifetime to hand it to a thread owes
/// that no call of `job` is running once `try_run` returns.
///
/// A job runs on helper threads outside any realtime scope (the caller's
/// thread is the one already inside), and it must not unwind.
///
/// `tutti_graph::Pool` extends this trait with the calls the parallel
/// executor makes on its own pool.
pub trait Helpers: Send + Sync {
    /// Participants a job can have, the caller included. At least 1.
    fn participants(&self) -> usize;

    /// Run `job` as described in the trait docs. `wake` is how many
    /// participants (the caller included) the job can keep busy at once: an
    /// implementation need not wake more threads than that.
    fn try_run(&self, wake: usize, job: &(dyn Fn(usize) + Sync)) -> bool;

    /// Call `task(i)` once for each `i` in `0..n`, spread over the
    /// participants, and answer `true` once all have returned. `false` means
    /// the helpers were busy and no task ran: the caller does the work itself.
    ///
    /// Each participant draws indices from one counter until it passes `n`,
    /// so a participant's loop is bounded by `n`, and every participant runs
    /// its tasks with subnormals flushed to zero as the caller's render is.
    /// After the helpers return, the caller draws what they left, so each
    /// index runs exactly once whatever the helpers ran. No call allocates or
    /// locks.
    fn for_each(&self, n: u32, task: &(dyn Fn(u32) + Sync)) -> bool {
        if n == 0 {
            return true;
        }
        // 64 bits: a participant's overshoot past `n` cannot wrap it.
        let next = AtomicU64::new(0);
        let drain = || {
            with_no_denormals(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= u64::from(n) {
                        break;
                    }
                    // `i < n`, a `u32`.
                    task(i as u32);
                }
            });
        };
        let wake = self.participants().min(n as usize);
        let ran = self.try_run(wake, &|_| drain());
        if ran {
            drain();
        }
        ran
    }
}

/// The [`Helpers`] of a thread with no helpers: one participant, the caller,
/// which runs the whole job and always answers `true`.
///
/// The executor lends it where there is no pool, or a pool of one, so a node
/// finds `None` from [`Io::helpers`](crate::Io::helpers) only inside a spread
/// block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CallerOnly;

impl Helpers for CallerOnly {
    fn participants(&self) -> usize {
        1
    }

    fn try_run(&self, _wake: usize, job: &(dyn Fn(usize) + Sync)) -> bool {
        job(0);
        true
    }
}
