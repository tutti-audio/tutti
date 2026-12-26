use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tutti_graph::CommitError;

use crate::answer::Answer;

type Ended = Result<ChangeResult, ApplyError>;

/// A change that is on its way to the audio thread, such as a patch.
///
/// Most code ignores it. Await it, or call [`wait`](Self::wait), to know when the change is heard.
/// Dropping it cancels nothing: the change still happens.
pub struct Applied(Arc<Answer<Ended>>);

impl Applied {
    pub(crate) fn new() -> (Change, Self) {
        let answer = Arc::new(Answer::new());
        (Change(Arc::clone(&answer)), Self(answer))
    }

    /// Returns whether the change has ended, so that [`wait`](Self::wait) returns at once.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.0.is_set()
    }

    /// Blocks until the change has ended.
    ///
    /// Do not call it on the thread that renders the session: nothing is heard while that waits.
    ///
    /// # Errors
    ///
    /// [`ApplyError`], if the change is never heard.
    pub fn wait(self) -> Result<ChangeResult, ApplyError> {
        self.0.wait()
    }
}

impl Future for Applied {
    type Output = Result<ChangeResult, ApplyError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.0.poll(cx)
    }
}

impl fmt::Debug for Applied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Applied")
            .field("is_finished", &self.is_finished())
            .finish()
    }
}

/// How a change ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeResult {
    /// It is heard.
    Applied,
    /// A newer change took its place before it was heard. This is normal while a user drags
    /// something.
    Replaced,
}

/// Why a change is never heard.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ApplyError {
    /// The session ended first.
    #[error("the session is closed")]
    Closed,
    /// The graph could not be prepared for the audio thread. What was heard before goes on, and the
    /// next patch tries again.
    #[error("the graph could not be prepared")]
    Commit(#[source] CommitError),
}

/// The session's end of an [`Applied`]. If it is dropped, the change ends with
/// [`ApplyError::Closed`].
pub(crate) struct Change(Arc<Answer<Ended>>);

impl Change {
    pub(crate) fn finish(self, end: Ended) {
        self.0.set(end);
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        self.0.set(Err(ApplyError::Closed));
    }
}
