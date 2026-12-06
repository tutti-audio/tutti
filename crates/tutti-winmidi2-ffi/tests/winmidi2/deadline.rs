//! One overall bound on a wait for several messages: a stream of messages the wait does not
//! want cannot hold it open past the bound.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use tutti_platform::{Deadline, Instant};

/// Only a hang guard: it bounds a wait for an event that never comes, and is not a speed.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The deadline of one wait: [`HANG_GUARD`] after it starts.
pub(crate) struct Wait(Deadline);

impl Wait {
    pub(crate) fn start() -> Self {
        Self(Deadline::after(Instant::now(), HANG_GUARD))
    }

    /// The next message on `rx`, or a timeout once the deadline has passed.
    pub(crate) fn recv<T>(&self, rx: &Receiver<T>) -> Result<T, RecvTimeoutError> {
        let left = self.0.left(Instant::now()).unwrap_or(HANG_GUARD);
        rx.recv_timeout(left)
    }
}
