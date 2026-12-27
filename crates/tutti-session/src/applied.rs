use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use tutti_graph::CommitError;

use crate::completion::Completion;
use crate::values::SetValueError;

type AppliedResult = Result<ChangeResult, ApplyError>;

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
pub struct Applied(Arc<Completion<AppliedResult>>);

impl Applied {
    pub(crate) fn new() -> (PendingChange, Self) {
        let completion = Arc::new(Completion::new());
        (PendingChange(Arc::clone(&completion)), Self(completion))
    }

    /// Returns whether the change has ended, so that [`wait`](Self::wait) returns at once.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.0.is_complete()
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
    /// Or if this is called in a web page, which cannot wait. Use the future there.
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
    /// It is heard. This includes what a sound card had already got when it was lost.
    Applied,
    /// A newer change took its place before it was heard. This is normal while a user drags
    /// something.
    Replaced,
    /// No sound card plays, or it was lost before it got this, or a web page waits for the user to
    /// click. The change is made all the same, and is heard when there is sound, unless a newer one
    /// takes its place.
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

/// A change that is not finished yet: what the session has of an [`Applied`].
///
/// A clone is the same change, and the first one that finishes counts. If one is dropped before,
/// the change finishes with [`ApplyError::Closed`].
#[derive(Clone)]
pub(crate) struct PendingChange(Arc<Completion<AppliedResult>>);

impl PendingChange {
    pub(crate) fn finish(self, result: AppliedResult) {
        self.0.complete(result);
    }
}

impl Drop for PendingChange {
    fn drop(&mut self) {
        self.0.complete(Err(ApplyError::Closed));
    }
}
