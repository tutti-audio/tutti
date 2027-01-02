//! The two threads of a session's plugins.

use std::io;
use std::thread;

use tutti_graph::WorkQueue;
use tutti_rt_notify::Notifiers;

/// The thread that takes the slots of a session's plugins forward, and the one that wakes it for
/// what their audio threads say.
///
/// Every plugin has them, and they end when the last one is dropped. Neither is joined.
pub(super) struct PluginThreads {
    /// Where each plugin has its work, which the thread `tutti-plugins` does.
    pub(super) queue: WorkQueue,
    /// What the slots notify: the thread `tutti-plugin-wake` runs its tick.
    pub(super) notifiers: Notifiers,
}

impl PluginThreads {
    pub(super) fn start() -> io::Result<Self> {
        let (notifiers, tick) = Notifiers::new();
        if let Some(tick) = tick {
            let waker = thread::Builder::new().name("tutti-plugin-wake".to_owned());
            waker.spawn(move || tick.run())?;
        }
        let queue = WorkQueue::new();
        let served = queue.clone();
        let worker = thread::Builder::new().name("tutti-plugins".to_owned());
        // A work that fails says so itself, as an event of its plugin.
        worker.spawn(move || {
            crate::task::mark_plugin_thread();
            served.run(drop);
        })?;
        Ok(Self { queue, notifiers })
    }
}

impl Drop for PluginThreads {
    fn drop(&mut self) {
        // The thread has a clone, so dropping ours would not end it.
        self.queue.close();
    }
}
