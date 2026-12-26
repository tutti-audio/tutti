use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use tutti_cpal::web_time::Instant;
use tutti_cpal::{Output, StallTimer, cpal};
use tutti_graph::{Frame, Renderer, Samples};

use crate::output::{Event, FindOutput, OutputError, OutputState, SpeakerChannels};
use crate::session::Shared;
use crate::transport::Rendered;

/// While a change is on its way to the audio thread.
const SOON: Duration = Duration::from_millis(2);
/// While nothing is on its way: for the state of the device, and to free what is no longer used.
const REGULARLY: Duration = Duration::from_millis(50);
/// Between two tries to open a device.
const RETRY: Duration = Duration::from_secs(1);
/// How long a device may ask for no sound.
const STALLED: Duration = Duration::from_secs(2);

/// Keeps a session running: it opens the sound card, sends the changes to the audio thread and
/// notices when the device is lost.
///
/// Most apps do not need it: [`Builder::start`](crate::Builder::start) runs it on a thread of its
/// own. Take it from [`Builder::build`](crate::Builder::build) to [`run`](Self::run) it on a thread
/// of the app, or to call [`poll`](Self::poll) from a loop that the app has already.
///
/// When it is dropped, the sound stops and the session is closed.
pub struct Driver<Id> {
    // The renderer goes before `shared`, which holds the graph: the graph waits for its threads when
    // it is dropped, and they end when the renderer is gone.
    device: Device,
    speakers: SpeakerChannels,
    find: FindOutput,
    shared: Arc<Shared<Id>>,
}

enum Device {
    Open {
        output: Arc<Mutex<Output<f32>>>,
        stall: StallTimer,
    },
    Closed {
        renderer: Renderer<f32>,
        /// When to try to open one. `None` is now.
        retry: Option<Instant>,
    },
    /// The renderer is gone, or about to be put back.
    Ended,
}

impl<Id> Driver<Id> {
    pub(crate) const fn new(
        renderer: Renderer<f32>,
        speakers: SpeakerChannels,
        find: FindOutput,
        shared: Arc<Shared<Id>>,
    ) -> Self {
        Self {
            device: Device::Closed {
                renderer,
                retry: None,
            },
            speakers,
            find,
            shared,
        }
    }

    /// Runs until the last [`Session`](crate::Session) is dropped, or the sound can never come back.
    pub fn run(mut self) {
        self.shared.output.set_driver(thread::current());
        while let Some(next) = self.poll(Instant::now()) {
            // A patch wakes the thread before that.
            thread::park_timeout(next.saturating_duration_since(Instant::now()));
        }
    }

    /// Does what there is to do at `now`, and returns when to call it again. Returns `None` when it is
    /// over: the last [`Session`](crate::Session) is dropped, or the sound can never come back.
    ///
    /// It can be called earlier, and a patch made in the meantime is then heard earlier. Opening and
    /// closing a device blocks, on some systems for seconds. Nothing is heard then in any case.
    pub fn poll(&mut self, now: Instant) -> Option<Instant> {
        // The driver has the only one left.
        if Arc::strong_count(&self.shared) == 1 {
            return None;
        }
        let reopen = self.shared.output.take_reopen();
        let lost = self.find_loss(now);
        if reopen || lost.is_some() {
            if let Some(error) = lost {
                self.shared.output.set_state(OutputState::Lost { error });
            }
            self.close_device();
        }
        self.open_device(now);
        let rendered = match &self.device {
            Device::Open { output, .. } => read(output),
            Device::Closed { renderer, .. } => {
                let frame = Frame::new(renderer.frames_rendered());
                Rendered {
                    done: frame,
                    soon: frame,
                }
            }
            Device::Ended => return None,
        };
        self.shared.end_changes(rendered.done, rendered.soon);
        if matches!(self.device, Device::Open { .. }) {
            self.shared.send_change();
        }
        self.shared.reclaim();
        Some(now + self.pause(now))
    }

    /// Returns how long there is nothing to do.
    fn pause(&self, now: Instant) -> Duration {
        match &self.device {
            Device::Open { .. } if self.shared.is_changing() => SOON,
            Device::Open { .. } => {
                let command = self.shared.transport().next_command();
                command.map_or(REGULARLY, |wait| wait.clamp(SOON, REGULARLY))
            }
            Device::Closed {
                retry: Some(retry), ..
            } => retry.saturating_duration_since(now).min(REGULARLY),
            Device::Closed { .. } | Device::Ended => Duration::ZERO,
        }
    }

    /// Passes on what the device reported, and returns why it is gone, if it is.
    fn find_loss(&mut self, now: Instant) -> Option<OutputError> {
        let Device::Open { output, stall } = &mut self.device else {
            return None;
        };
        let output = output.lock().unwrap_or_else(PoisonError::into_inner);
        // What it reported before it closed is still there to read.
        let is_closed = output.is_closed();
        while let Some(event) = output.next_event() {
            match event {
                tutti_cpal::Event::Lost(error) => return Some(OutputError::Stream(error)),
                tutti_cpal::Event::Panicked => return Some(OutputError::Panicked),
                tutti_cpal::Event::Notice(error) => {
                    self.shared.output.events.send(&Event::OutputNotice(error));
                }
                _ => {}
            }
        }
        if is_closed {
            let error = cpal::Error::new(cpal::ErrorKind::StreamInvalidated);
            return Some(OutputError::Stream(error));
        }
        let is_stalled = stall.poll(output.status().callbacks, now);
        is_stalled.then_some(OutputError::Stalled)
    }

    /// Stops the device and takes the renderer back.
    fn close_device(&mut self) {
        match std::mem::replace(&mut self.device, Device::Ended) {
            Device::Open { output, .. } => {
                // The transport reads the output only while it holds its lock, so this is the last one.
                self.shared.transport().set_clock(None);
                let output = Arc::into_inner(output).expect("only the transport shares the output");
                let output = output.into_inner().unwrap_or_else(PoisonError::into_inner);
                match output.stop() {
                    Ok(renderer) => {
                        self.device = Device::Closed {
                            renderer,
                            retry: None,
                        }
                    }
                    Err(error) => self.end(error.into()),
                }
            }
            Device::Closed { renderer, .. } => {
                self.device = Device::Closed {
                    renderer,
                    retry: None,
                }
            }
            Device::Ended => {}
        }
    }

    /// Opens a device if none is open and it is time to.
    fn open_device(&mut self, now: Instant) {
        let mut renderer = match std::mem::replace(&mut self.device, Device::Ended) {
            Device::Closed { renderer, retry } if retry.is_none_or(|retry| retry <= now) => {
                Some(renderer)
            }
            other => {
                self.device = other;
                return;
            }
        };
        let config = (self.find)().ok_or(OutputError::NoDevice);
        let opened = config.and_then(|config| {
            let output = config.open(&mut renderer, &self.speakers)?;
            Ok((config.device_name(), output))
        });
        match (opened, renderer) {
            (Ok((device, output)), _) => {
                self.play(output);
                let playing = OutputState::Playing { device };
                self.shared.output.set_state(playing);
            }
            (Err(error), Some(renderer)) => {
                self.device = Device::Closed {
                    renderer,
                    retry: Some(now + RETRY),
                };
                self.shared.output.set_state(OutputState::Lost { error });
            }
            (Err(error), None) => self.end(error),
        }
    }

    fn play(&mut self, output: Output<f32>) {
        let output = Arc::new(Mutex::new(output));
        let clock = Arc::clone(&output);
        self.shared
            .transport()
            .set_clock(Some(Box::new(move || read(&clock))));
        self.device = Device::Open {
            output,
            stall: StallTimer::new(STALLED),
        };
    }

    fn end(&self, error: OutputError) {
        self.shared.output.set_state(OutputState::Ended { error });
        self.shared.close();
    }
}

/// Returns what the device has rendered by now.
fn read(output: &Mutex<Output<f32>>) -> Rendered {
    let output = output.lock().unwrap_or_else(PoisonError::into_inner);
    let status = output.status();
    Rendered {
        done: status.rendered,
        // The latency of the graph is the transport's part.
        soon: status.earliest_frame(Samples::ZERO),
    }
}

impl<Id> Drop for Driver<Id> {
    fn drop(&mut self) {
        // The clock shares the output, which has to go before the graph.
        self.shared.transport().set_clock(None);
        if !matches!(self.shared.output.state(), OutputState::Ended { .. }) {
            self.shared.output.set_state(OutputState::Closed);
        }
        self.shared.close();
    }
}

impl<Id> fmt::Debug for Driver<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Driver")
            .field("output", &self.shared.output)
            .finish_non_exhaustive()
    }
}
