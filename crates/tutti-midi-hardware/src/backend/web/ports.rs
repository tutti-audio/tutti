//! An open Web MIDI port, as the rest of the crate holds it: the id of its entry in the
//! page's table ([`page`]) and what is `Send`, never a browser object.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tutti_midi_runtime::{MidiOut, Outgoing, Taken};
use tutti_rt::{FaultLatch, Mutex};
use tutti_units::Losses;

use super::page;
use crate::InputFault;
use crate::backend::web_port::failure::SendFailure;
use crate::backend::web_port::output::{Counts, Outbound};
use crate::endpoints::{DeviceOut, InputConnection};

/// An open input. Dropping it clears the port's callbacks, closes it and releases its entry;
/// a drop on another thread takes effect at the page thread's next request, open, send,
/// release or access callback.
pub(super) struct WebInput {
    entry: u32,
    /// Raised when the port disconnects or will not open.
    died: Arc<FaultLatch<InputFault>>,
}

impl WebInput {
    pub(super) fn new(entry: u32, died: Arc<FaultLatch<InputFault>>) -> Self {
        Self { entry, died }
    }
}

impl InputConnection for WebInput {
    fn fault(&self) -> Option<InputFault> {
        self.died.cause()
    }
}

impl Drop for WebInput {
    fn drop(&mut self) {
        page::release(self.entry);
    }
}

/// An open output, as a [`MidiOut`]: each packet goes to the browser as it is queued,
/// which holds it until its time. Dropping it closes the port and releases its entry, on the
/// page thread's next request, open, send, release or access callback when the drop is on another thread.
pub(super) struct WebOutput {
    entry: u32,
    outbound: Mutex<Outbound>,
    counts: Counts,
    /// Set when the browser says the port is gone or would not open it, or `send` threw
    /// InvalidStateError.
    gone: Arc<AtomicBool>,
}

impl WebOutput {
    pub(super) fn new(entry: u32, gone: Arc<AtomicBool>) -> Self {
        let (outbound, counts) = Outbound::new();
        Self {
            entry,
            outbound: Mutex::new(outbound),
            counts,
            gone,
        }
    }
}

impl MidiOut for WebOutput {
    /// Takes every message, as the browser does: one it refuses is counted in
    /// [`losses`](DeviceOut::losses) and not sent again.
    fn queue_timed(&self, events: &[Outgoing]) -> Taken {
        self.outbound
            .lock()
            .queue(events, page::pairing, |bytes, at| {
                // A port the browser reported gone is not called: each message is lost.
                if !self.is_alive() {
                    return Err(SendFailure::Disconnected);
                }
                page::send(self.entry, bytes, at).inspect_err(|failure| {
                    if failure.ends_output() {
                        self.gone.store(true, Ordering::Release);
                    }
                })
            })
    }
}

impl DeviceOut for WebOutput {
    fn is_alive(&self) -> bool {
        !self.gone.load(Ordering::Acquire)
    }

    fn losses(&self) -> Losses {
        self.counts.total()
    }
}

impl Drop for WebOutput {
    fn drop(&mut self) {
        page::release(self.entry);
    }
}
