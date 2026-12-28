//! When a change is heard, and what its future says.

use crate::TestSample;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;

use crate::support::{TestId, level, level_node, render_value, session};
use tutti_session::tutti_graph::Samples;
use tutti_session::tutti_timeline::At;
use tutti_session::{ApplyError, ChangeResult, Patch, Session, Speakers, wire};

fn plays(value: f64) -> (Patch<TestId, TestSample>, Patch<TestId, TestSample>) {
    (level_node(1, value), wire(level(1), Speakers))
}

#[test]
fn a_patch_is_applied_once_it_is_rendered() {
    let (session, mut offline) = session();
    let applied = session.patch(plays(1.0)).unwrap().applied;
    assert!(!applied.is_finished());
    assert_eq!(render_value(&mut offline), 1.0);
    assert!(applied.is_finished());
    assert_eq!(applied.wait().unwrap(), ChangeResult::Applied);
}

#[test]
fn a_patch_that_changes_nothing_is_applied_too() {
    let (session, mut offline) = session();
    session.patch(plays(1.0)).unwrap();
    render_value(&mut offline);
    let applied = session.patch(plays(1.0)).unwrap().applied;
    render_value(&mut offline);
    assert_eq!(applied.wait().unwrap(), ChangeResult::Applied);
}

#[test]
fn a_newer_patch_replaces_one_that_was_not_heard() {
    let (session, mut offline) = session();
    let first = session.patch(plays(1.0)).unwrap().applied;
    let second = session.patch(plays(2.0)).unwrap().applied;
    assert_eq!(first.wait().unwrap(), ChangeResult::Replaced);
    assert_eq!(render_value(&mut offline), 2.0, "the first is never heard");
    assert_eq!(second.wait().unwrap(), ChangeResult::Applied);
}

#[test]
fn a_change_ends_when_the_session_is_closed() {
    let (session, offline) = session();
    let before = session.patch(plays(1.0)).unwrap().applied;
    drop(offline);
    let after = session.patch(plays(2.0)).unwrap().applied;
    assert!(matches!(before.wait(), Err(ApplyError::Closed)));
    assert!(matches!(after.wait(), Err(ApplyError::Closed)));
}

#[test]
fn another_thread_can_wait() {
    let (session, mut offline) = session();
    let applied = session.patch(plays(1.0)).unwrap().applied;
    let waiting = thread::spawn(move || applied.wait());
    render_value(&mut offline);
    assert_eq!(waiting.join().unwrap().unwrap(), ChangeResult::Applied);
}

/// Uses the session when it is woken, as an executor does that runs the task at once.
struct UseSession(Session<TestId, TestSample>, AtomicBool);

impl Wake for UseSession {
    fn wake(self: Arc<Self>) {
        let found = self.0.controls(level(1)).is_ok();
        let _ = self.0.transport().position();
        self.1.store(found, Ordering::Relaxed);
    }
}

#[test]
fn a_waker_may_call_the_session() {
    let (session, mut offline) = session();
    let mut applied = session.patch(plays(1.0)).unwrap().applied;
    let mut play = session.transport().play(At::NextBlock).unwrap();
    let task = Arc::new(UseSession(session, AtomicBool::new(false)));
    let waker = Waker::from(Arc::clone(&task));
    let mut cx = Context::from_waker(&waker);
    assert!(Future::poll(std::pin::Pin::new(&mut applied), &mut cx).is_pending());
    assert!(Future::poll(std::pin::Pin::new(&mut play), &mut cx).is_pending());
    render_value(&mut offline);
    assert!(task.1.load(Ordering::Relaxed));
    let end = Future::poll(std::pin::Pin::new(&mut applied), &mut cx);
    assert!(matches!(end, Poll::Ready(Ok(ChangeResult::Applied))));
}

#[test]
fn a_render_starts_with_the_last_patch() {
    let (session, mut offline) = session();
    session.patch(plays(1.0)).unwrap();
    // One is made while the last block is rendered, and one is there for an empty render.
    offline.render(Samples::new(64), |_| {
        session.patch(plays(2.0)).unwrap();
    });
    session.patch(plays(3.0)).unwrap();
    offline.render(Samples::ZERO, |_| panic!("there is no block"));
    session.patch(plays(4.0)).unwrap();
    assert_eq!(render_value(&mut offline), 4.0);
}
