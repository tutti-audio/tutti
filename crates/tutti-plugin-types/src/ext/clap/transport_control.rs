//! What a CLAP plugin asks the host's transport to do (`clap.transport-control`).
//!
//! A plugin may ask; the host decides. [`TransportRequest`] is the value the
//! request callback is decoded into, and [`TransportCells`] is the ordered
//! queue it waits in until the application takes it.

use std::sync::Arc;
use tutti_music::TimeSignature;
use tutti_rt::{Bell, Mutex, PushError, Queue, TallyWriter};
use tutti_units::{Beat, BeatDuration, Bpm, Losses};

/// One transport request from a plugin (CLAP `transport-control`).
///
/// Exhaustive: the requests the extension defines, tempo and time signature
/// included. A value that is not a tempo or a meter is never one.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TransportRequest {
    /// Jump back to the start point and start the transport.
    Start,
    /// Stop the transport and jump to the start point.
    Stop,
    /// Start from the current position when not playing.
    Continue,
    /// Stop at the current position when playing.
    Pause,
    /// Play when stopped, pause when playing.
    TogglePlay,
    /// Move to a position without starting.
    Jump(Beat),
    /// Set the loop region.
    LoopRegion {
        /// Where the region starts.
        start: Beat,
        /// How long it is.
        duration: BeatDuration,
    },
    /// Switch looping.
    ToggleLoop,
    /// Switch looping on or off.
    EnableLoop(bool),
    /// Switch recording on or off.
    Record(bool),
    /// Switch recording.
    ToggleRecord,
    /// Set the project's tempo.
    Tempo(Bpm),
    /// Set the project's time signature.
    TimeSignature(TimeSignature),
}

/// The requests a CLAP instance's plugin made and the application has not yet
/// taken: one ordered queue of [`CAPACITY`](Self::CAPACITY) requests, and the
/// count of the requests it refused when full.
///
/// A clone is another handle to the same queue and count. A request waits in
/// the order it was made, none merged; one past the capacity is the newest, and
/// it is refused and counted while the queued ones keep their order.
///
/// One taker holds a [`Bell`] on the queue at a time ([`attach`](Self::attach)):
/// a request pushed while it is attached rings it.
#[derive(Debug, Clone)]
pub struct TransportCells {
    queue: Queue<TransportRequest>,
    refused: TallyWriter<Losses>,
    /// The taker's bell, rung by a push. Pushers are the host's callback
    /// threads and the bridge's lane, never the audio thread.
    bell: Arc<Mutex<Option<Bell>>>,
}

/// A bell was attached to a [`TransportCells`] already.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a bell is attached to the transport cells already")]
pub struct Attached;

impl TransportCells {
    /// How many requests wait at most.
    pub const CAPACITY: usize = 64;

    /// An empty queue. Allocates: control side.
    #[must_use]
    pub fn new() -> Self {
        Self {
            queue: Queue::new(Self::CAPACITY),
            refused: tutti_rt::tally().writer(),
            bell: Arc::new(Mutex::new(None)),
        }
    }

    /// Makes `bell` the one a push rings, and rings it at once when requests
    /// wait: the taker hears what was queued before it came.
    ///
    /// # Errors
    ///
    /// [`Attached`] when a bell is attached: the cells have one taker, until
    /// [`detach`](Self::detach).
    pub fn attach(&self, bell: Bell) -> Result<(), Attached> {
        let mut slot = self.bell.lock();
        if slot.is_some() {
            return Err(Attached);
        }
        if !self.queue.is_empty() {
            bell.ring();
        }
        *slot = Some(bell);
        Ok(())
    }

    /// Ends the taker's attachment: no push rings a bell until the next
    /// [`attach`](Self::attach). Drops the bell: call it on the control side.
    pub fn detach(&self) {
        let bell = self.bell.lock().take();
        drop(bell);
    }

    /// Queues `request` after the ones waiting.
    ///
    /// # Errors
    ///
    /// [`PushError::Full`] when [`CAPACITY`](Self::CAPACITY) requests wait: the
    /// request is dropped and counted in [`refused`](Self::refused).
    pub fn push(&self, request: TransportRequest) -> Result<(), PushError> {
        self.queue.push(request).map_err(|returned| {
            self.refused.add(Losses::refused(1));
            returned.error
        })?;
        if let Some(bell) = &*self.bell.lock() {
            bell.ring();
        }
        Ok(())
    }

    /// The oldest waiting request.
    #[must_use]
    pub fn pop(&self) -> Option<TransportRequest> {
        self.queue.pop()
    }

    /// Whether no request waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// The requests refused at a full queue, cumulative.
    #[must_use]
    pub fn refused(&self) -> Losses {
        self.refused.get()
    }
}

impl Default for TransportCells {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **Requests wait in the order made, none merged, and the 65th is the one
    /// refused and counted** (`clap-transport-control.model#2`, `deliver#2`,
    /// `counter#1`).
    /// Spec: tutti.ext-clap-transport-control.model#2, tutti.ext-clap-transport-control.deliver#2, tutti.ext-clap-transport-control.counter#1
    #[test]
    fn a_full_queue_refuses_the_newest_and_keeps_the_order() {
        let cells = TransportCells::new();
        let reader = cells.clone();
        for _ in 0..TransportCells::CAPACITY {
            assert_eq!(cells.push(TransportRequest::TogglePlay), Ok(()));
        }
        assert_eq!(cells.push(TransportRequest::Stop), Err(PushError::Full));
        assert_eq!(reader.refused(), Losses::refused(1));
        let mut taken = Vec::new();
        while let Some(request) = reader.pop() {
            taken.push(request);
        }
        assert_eq!(taken.len(), TransportCells::CAPACITY);
        assert!(taken.iter().all(|r| *r == TransportRequest::TogglePlay));
        assert!(cells.is_empty());
    }
}
