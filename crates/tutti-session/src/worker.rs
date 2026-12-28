//! The threads for work that must not hold up the sound, such as reading files.

use std::collections::VecDeque;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::task::Poll;
use std::thread;

use tutti_rt_panic::catch;

use crate::completion::IS_WEB_PAGE;
use crate::waitable::Waitable;

/// One step of some work. It is called again until it breaks or panics.
pub(crate) type Job = Box<dyn FnMut() -> ControlFlow<()> + Send>;

/// How many files are read at a time. The others wait, so that the first ones are ready soon.
const MAX_THREADS: usize = 4;

/// Does [`Job`]s in the order they come, on threads that start when there is work. In a web page,
/// which has no threads, [`poll`](Self::poll) does them.
pub(crate) struct Worker(Arc<Waitable<WorkQueue>>);

struct WorkQueue {
    jobs: VecDeque<Job>,
    thread_count: usize,
    /// How many of the threads have no job.
    idle_count: usize,
    is_closed: bool,
}

impl Worker {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Waitable::new(WorkQueue {
            jobs: VecDeque::new(),
            thread_count: 0,
            idle_count: 0,
            is_closed: false,
        })))
    }

    /// Does `job` when the earlier ones are done. It is dropped if the worker is closed first, or
    /// if no thread can be started.
    pub(crate) fn add(&self, job: Job) {
        let mut job = Some(job);
        let mut must_start_thread = false;
        self.0.update(|queue| {
            if queue.is_closed {
                return false;
            }
            queue.jobs.extend(job.take());
            let is_busy = queue.idle_count < queue.jobs.len();
            must_start_thread = !IS_WEB_PAGE && is_busy && queue.thread_count < MAX_THREADS;
            if must_start_thread {
                queue.thread_count += 1;
                queue.idle_count += 1;
            }
            true
        });
        if must_start_thread {
            self.start_thread();
        }
        drop_jobs(job);
    }

    fn start_thread(&self) {
        let queue = Arc::clone(&self.0);
        let thread = thread::Builder::new().name("tutti-worker".to_owned());
        if thread.spawn(move || run_jobs(&queue)).is_ok() {
            return;
        }
        let mut abandoned_jobs = VecDeque::new();
        self.0.update(|queue| {
            queue.thread_count -= 1;
            queue.idle_count -= 1;
            if queue.thread_count == 0 {
                abandoned_jobs = std::mem::take(&mut queue.jobs);
            }
            false
        });
        drop_jobs(abandoned_jobs);
    }

    /// Returns a function that tells whether the worker is closed, for a job with a step that
    /// takes long.
    pub(crate) fn is_closed_reader(&self) -> impl Fn() -> bool + Send + use<> {
        // Weak, because the jobs are in the queue.
        let queue = Arc::downgrade(&self.0);
        move || queue.upgrade().is_none_or(|queue| queue.lock().is_closed)
    }

    /// Does one step in a web page. Returns whether there is more to do.
    pub(crate) fn poll(&self) -> bool {
        if !IS_WEB_PAGE {
            return false;
        }
        let job = self.0.lock().jobs.pop_front();
        let Some(mut job) = job else {
            return false;
        };
        if do_step(&mut job).is_continue() {
            self.0.lock().jobs.push_front(job);
        } else {
            drop_jobs([job]);
        }
        !self.0.lock().jobs.is_empty()
    }

    /// Drops the jobs that are not done. One that runs ends after its step.
    pub(crate) fn close(&self) {
        let mut jobs = VecDeque::new();
        self.0.update(|queue| {
            queue.is_closed = true;
            jobs = std::mem::take(&mut queue.jobs);
            true
        });
        drop_jobs(jobs);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.close();
    }
}

/// Does the next step of `job`. It runs code of the app, such as a waker. If that panics, the job
/// is over, and the others go on.
fn do_step(job: &mut Job) -> ControlFlow<()> {
    catch(job).unwrap_or(ControlFlow::Break(()))
}

/// Drops `jobs`, each for itself: they hold what the app gave, whose drop may panic. Nothing may be
/// locked.
fn drop_jobs(jobs: impl IntoIterator<Item = Job>) {
    for job in jobs {
        let _ = catch(|| drop(job));
    }
}

fn run_jobs(queue: &Waitable<WorkQueue>) {
    while let Some(mut job) = queue.wait(take_job) {
        while !queue.lock().is_closed && do_step(&mut job).is_continue() {}
        drop_jobs([job]);
        queue.lock().idle_count += 1;
    }
}

/// Returns the next job for an idle thread, or `None` if there will be none.
fn take_job(queue: &mut WorkQueue) -> Poll<Option<Job>> {
    if queue.is_closed {
        return Poll::Ready(None);
    }
    let Some(job) = queue.jobs.pop_front() else {
        return Poll::Pending;
    };
    queue.idle_count -= 1;
    Poll::Ready(Some(job))
}
