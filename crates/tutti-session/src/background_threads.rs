//! The threads that do what the nodes need done away from the audio thread, such as reading the
//! files of streamed clips.

use std::sync::{Arc, Weak};
use std::thread;

use tutti_graph::WorkQueue;

use crate::key::NodeId;
use crate::sample::SessionSample;
use crate::session::{SessionState, drop_error};

/// How many threads serve a session. With one, a file that is slow to read would hold up the
/// others.
const THREAD_COUNT: usize = 2;

/// Starts the threads that serve `work_queue` until it is closed, and returns whether one runs.
pub(crate) fn start<Id: NodeId, F: SessionSample>(
    work_queue: &WorkQueue,
    session: &Arc<SessionState<Id, F>>,
) -> bool {
    let started = (0..THREAD_COUNT).filter(|_| {
        let (work_queue, session) = (work_queue.clone(), Arc::downgrade(session));
        thread::Builder::new()
            .name("tutti-node-work".to_owned())
            .spawn(move || serve_work_queue(&work_queue, &session))
            .is_ok()
    });
    started.count() > 0
}

fn serve_work_queue<Id: NodeId, F: SessionSample>(
    work_queue: &WorkQueue,
    session: &Weak<SessionState<Id, F>>,
) {
    work_queue.run(|failure| {
        if let Some(session) = session.upgrade() {
            drop_error(session.report_failure(failure));
        }
    });
}
