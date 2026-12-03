//! Where a peer's answer goes: a [`PeerReply`] future that the session's MIDI-CI
//! task resolves.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_channel::oneshot::{Canceled, Receiver, Sender, channel};

use super::PeFailure;
use crate::PeerError;

/// The end of a request the session answers: the sender of the future that
/// asked. A request that ends without an answer drops it, and the future
/// resolves to [`PeerError::Disconnected`].
pub(crate) type ReplySender<T, E = PeFailure> = Sender<Result<T, PeerError<E>>>;

/// Resolves the future that asked with `result`: it goes nowhere when the future was
/// dropped, since no one reads what it asked for.
pub(crate) fn resolve<T, E>(reply: ReplySender<T, E>, result: Result<T, PeerError<E>>) {
    drop(reply.send(result));
}

/// A peer's answer to a request, as a future: it resolves to `T` when the peer
/// answers, or to the [`PeerError`] that says why it could not.
///
/// It resolves on the session's MIDI-CI task, which sends the request and reads the
/// reply, with no [`update`](crate::Session::update); the session's view of the
/// peer (the port's info, [`MidiEvent`](crate::MidiEvent)) changes at the next
/// `update`, so the future may resolve before it. Dropping it is harmless: the
/// answer, when it comes, is discarded. A request whose session or device goes away
/// unanswered resolves to [`PeerError::Disconnected`]; it never waits for ever.
#[must_use = "a reply is read only when it is awaited"]
pub struct PeerReply<T, E = PeFailure> {
    reply: Receiver<Result<T, PeerError<E>>>,
}

impl<T, E> PeerReply<T, E> {
    /// A reply to await and the sender that answers it.
    pub(crate) fn new() -> (ReplySender<T, E>, Self) {
        let (sender, reply) = channel();
        (sender, Self { reply })
    }

    /// A reply that ended at the call, as `error`.
    pub(crate) fn failed(error: PeerError<E>) -> Self {
        let (sender, reply) = Self::new();
        drop(sender.send(Err(error)));
        reply
    }
}

impl<T, E> Future for PeerReply<T, E> {
    type Output = Result<T, PeerError<E>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match Pin::new(&mut self.reply).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(answer)) => Poll::Ready(answer),
            // The sender went without answering: the session ended it.
            Poll::Ready(Err(Canceled)) => Poll::Ready(Err(PeerError::Disconnected)),
        }
    }
}

impl<T, E> std::fmt::Debug for PeerReply<T, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerReply").finish_non_exhaustive()
    }
}
