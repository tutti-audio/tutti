use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tutti_graph::CommitError;

use crate::answer::Answer;
use crate::values::SetValueError;

type Ended = Result<ChangeResult, ApplyError>;

/// What a patch did, from [`Session::patch`](crate::Session::patch).
#[derive(Debug)]
#[non_exhaustive]
pub struct Patched<Id: fmt::Debug> {
    /// Tells when the change is heard.
    pub applied: Applied,
    /// The [`Values`](crate::Values) of the patch that could not be set, and why: for example
    /// because a parameter has another name since the file was saved. All others are set.
    ///
    /// It is empty if the patch has no values. An app that opens a file can tell the user about
    /// them.
    pub skipped: Vec<SetValueError<Id>>,
}

/// A change that is on its way to the audio thread, such as a patch.
///
/// Most code ignores it. Await it, or call [`wait`](Self::wait), to know when the change is heard.
/// Dropping it cancels nothing: the change still happens.
///
/// # Examples
///
/// A patch that is heard, and one that another takes the place of before that:
///
/// ```
/// use tutti_session::tutti_graph::Samples;
/// use tutti_session::{ChangeResult, Patch, Session};
///
/// let (session, mut offline) = Session::builder().offline::<u32>()?;
/// let first = session.patch(Patch::new())?.applied;
/// let second = session.patch(Patch::new())?.applied;
/// assert_eq!(first.wait()?, ChangeResult::Replaced);
///
/// assert!(!second.is_finished());
/// offline.render(Samples::new(64), |_| {});
/// assert_eq!(second.wait()?, ChangeResult::Applied);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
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
    /// See the [type's example](Self#examples). In async code, use `applied.await` instead.
    ///
    /// If no sound card plays, it returns too, with [`ChangeResult::NotHeard`].
    ///
    /// Do not call it on the thread that polls the [`Driver`](crate::Driver) or renders
    /// [`Offline`](crate::Offline): that one ends the change, and would wait for ever.
    ///
    /// # Errors
    ///
    /// [`ApplyError`], if the change is never heard.
    ///
    /// # Panics
    ///
    /// If the change has not ended, and this is called in the function that
    /// [finds the devices](crate::SessionBuilder::output_devices). The session waits for that one.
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
    /// No sound card plays, or it was lost before it played this. The change is made all the same,
    /// and is heard when one plays, unless a newer one takes its place.
    NotHeard,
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
    /// Returns another end of the same change. The first one that finishes counts.
    pub(crate) fn share(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    pub(crate) fn finish(self, end: Ended) {
        self.0.set(end);
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        self.0.set(Err(ApplyError::Closed));
    }
}
