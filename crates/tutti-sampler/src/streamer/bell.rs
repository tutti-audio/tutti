//! How the streamer is woken, and the [`StreamerSender`] that rings it after
//! every command.
//!
//! The streamer future awaits one [`tutti_rt::Bell`]'s listener. Each source of
//! work rings the same bell, and one cycle serves them all, so a source needs no
//! flag of its own:
//!
//! | Source | Rung by |
//! |---|---|
//! | a command (adopt, close, session rate) | [`StreamerSender::send`], after the push |
//! | a loop or direction a stream's control side publishes | [`ControlCell::publish`](super::control_cell::ControlCell::publish) |
//! | a voice's ring below its refill threshold, or a jump outside the window | [`RingReader::block`](super::block::RingReader::block), from the audio thread |
//! | the retired controls of a quiet cell | `Session::update`, through [`DiskStreamer::wake`](crate::DiskStreamer::wake) |
//! | shutdown | [`Running`](super::thread::Running)'s drop |
//!
//! A ring that lands while a cycle runs is kept by the bell, so the listener
//! resolves again at once. Nothing times out: a cell that goes quiet is freed
//! by its owner's collector on the control side's own tick.

use std::sync::Arc;
use std::sync::mpsc::{SendError, SyncSender, TrySendError};

use tutti_rt::{Bell, RingFloat};

use super::command::StreamerCommand;

/// The sending end of the streamer's command queue: a bounded
/// `std::sync::mpsc::sync_channel` and the [`Bell`] each send rings. Sent on by control
/// threads. A send waits while the queue is full and
/// fails once the streamer has gone (every receiver dropped: its future ended, a
/// built streamer's on its drop).
#[derive(Clone)]
pub(crate) struct StreamerSender<F: RingFloat> {
    tx: SyncSender<StreamerCommand<F>>,
    bell: Arc<Bell>,
}

impl<F: RingFloat> StreamerSender<F> {
    pub(crate) fn new(tx: SyncSender<StreamerCommand<F>>, bell: Bell) -> Self {
        Self {
            tx,
            bell: Arc::new(bell),
        }
    }

    /// Queues `cmd` and rings the bell, waiting while the queue is full.
    pub(crate) fn send(
        &self,
        cmd: StreamerCommand<F>,
    ) -> Result<(), SendError<StreamerCommand<F>>> {
        self.tx.send(cmd)?;
        self.bell.ring();
        Ok(())
    }

    /// [`send`](Self::send) that refuses instead of waiting: what the app's door
    /// uses, which must not block.
    pub(crate) fn try_send(
        &self,
        cmd: StreamerCommand<F>,
    ) -> Result<(), TrySendError<StreamerCommand<F>>> {
        self.tx.try_send(cmd)?;
        self.bell.ring();
        Ok(())
    }
}

/// A sender whose bell nobody awaits: for a test that holds the receiving end
/// itself.
#[cfg(test)]
impl<F: RingFloat> From<SyncSender<StreamerCommand<F>>> for StreamerSender<F> {
    fn from(tx: SyncSender<StreamerCommand<F>>) -> Self {
        let executor = tutti_platform::Executor::new();
        let bells = tutti_rt::Bells::new(&executor).expect("the bells' tick task");
        Self::new(tx, bells.bell().0)
    }
}

impl<F: RingFloat> std::fmt::Debug for StreamerSender<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamerSender").finish_non_exhaustive()
    }
}
