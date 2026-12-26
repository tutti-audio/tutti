use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use tutti_audio_device::web_time::Instant;
use tutti_audio_device::{self as audio_device, DeviceError, DeviceErrorKind, Output, StallTimer};
use tutti_graph::{Frame, Renderer, Samples};
use tutti_rt_panic::catch;

use crate::answer::while_choosing_output;
use crate::output::{Event, FindOutput, OutputError, OutputState};
use crate::session::Shared;
use crate::speakers::SpeakerOutput;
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
/// Most apps do not need it: [`SessionBuilder::start`](crate::SessionBuilder::start) runs it on a thread of its
/// own. Take it from [`SessionBuilder::build`](crate::SessionBuilder::build) to [`run`](Self::run) it on a thread
/// of the app, or to call [`poll`](Self::poll) from a loop that the app has already.
///
/// When it is dropped, the sound stops and the session is closed.
///
/// It does not work on the web yet, where a device never gives back what it plays.
pub struct Driver<Id> {
    // The renderer goes before `shared`, which holds the graph: the graph waits for its threads when
    // it is dropped, and they end when the renderer is gone.
    device: Device,
    speakers: Vec<SpeakerOutput>,
    find: FindOutput,
    shared: Arc<Shared<Id>>,
}

enum Device {
    Open {
        output: Arc<Mutex<Output<f32>>>,
        stall: StallTimer,
        since: Instant,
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
        speakers: Vec<SpeakerOutput>,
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
        // The driver has the only one left, or the renderer is gone.
        if Arc::strong_count(&self.shared) == 1 || matches!(self.device, Device::Ended) {
            return None;
        }
        let reopen = self.shared.output.take_reopen();
        let lost = self.find_loss(now);
        if reopen {
            self.shared.output.set_state(OutputState::Opening);
            self.close_device(None);
        } else if let Some(error) = lost {
            self.shared.output.set_state(OutputState::Lost { error });
            // One that is lost again and again is not opened more often than one that is not there.
            let retry = match &self.device {
                Device::Open { since, .. } => Some(*since + RETRY),
                _ => None,
            };
            self.close_device(retry);
            // Another one may open now, and be lost again before it plays anything.
            self.end_unheard();
        }
        self.open_device(now);
        match &self.device {
            Device::Open { output, .. } => {
                let rendered = read(output);
                self.shared.end_changes(rendered.done, rendered.soon);
                self.shared.send_change();
            }
            Device::Closed { .. } => self.end_unheard(),
            Device::Ended => return None,
        }
        self.shared.reclaim();
        Some(now + self.pause(now))
    }

    /// Ends all changes if no device is open.
    fn end_unheard(&self) {
        if let Device::Closed { renderer, .. } = &self.device {
            let rendered = Frame::new(renderer.frames_rendered());
            self.shared.end_unheard(rendered);
        }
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
        let Device::Open { output, stall, .. } = &mut self.device else {
            return None;
        };
        let output = output.lock().unwrap_or_else(PoisonError::into_inner);
        // What it reported before it closed is still there to read.
        let is_closed = output.is_closed();
        let events: Vec<_> = std::iter::from_fn(|| output.next_event()).collect();
        let is_stalled = stall.poll(output.status().callbacks, now);
        // An event can run code of the app, which may ask the transport for its position.
        drop(output);
        let mut lost = is_stalled.then_some(OutputError::Stalled);
        if is_closed {
            let error = DeviceError::new(DeviceErrorKind::Invalidated);
            lost = Some(OutputError::Device(error));
        }
        for event in events {
            match event {
                audio_device::Event::Lost(error) => lost = Some(OutputError::Device(error)),
                audio_device::Event::Panicked => lost = Some(OutputError::Panicked),
                audio_device::Event::Notice(error) => {
                    self.shared.output.events.send(&Event::OutputNotice(error));
                }
                _ => {}
            }
        }
        lost
    }

    /// Stops the device and takes the renderer back, to open one at `retry`, or now.
    fn close_device(&mut self, retry: Option<Instant>) {
        match std::mem::replace(&mut self.device, Device::Ended) {
            Device::Open { output, .. } => {
                // The transport reads the output only while it holds its lock, so this is the last one.
                self.shared.transport().set_clock(None);
                let output = Arc::into_inner(output).expect("only the transport shares the output");
                let output = output.into_inner().unwrap_or_else(PoisonError::into_inner);
                match output.stop() {
                    Ok(renderer) => {
                        // It rendered until now. A command that comes next has to know how far.
                        let frame = Frame::new(renderer.frames_rendered());
                        self.shared.transport().set_rendered(frame);
                        self.device = Device::Closed { renderer, retry };
                    }
                    Err(error) => self.end(error.into()),
                }
            }
            Device::Closed { renderer, .. } => {
                self.device = Device::Closed { renderer, retry };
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
        let opened = self.open(&mut renderer);
        match (opened, renderer) {
            (Ok((playing, output)), _) => {
                self.play(output, now);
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

    /// Opens the device that the app chooses. An error leaves the renderer there, unless it is lost.
    fn open(
        &self,
        renderer: &mut Option<Renderer<f32>>,
    ) -> Result<(OutputState, Output<f32>), OutputError> {
        let config = catch(|| while_choosing_output(|| (self.find)()))
            .map_err(|_| OutputError::FindPanicked)?;
        let config = config.ok_or(OutputError::NoDevice)?;
        let (output, stream) = config.open(renderer, &self.speakers)?;
        // The device counts the frames that it renders before the first change arrives, and the
        // renderer does not. So the change goes first.
        self.shared.send_change();
        if let Err(error) = output.play() {
            *renderer = Some(output.stop()?);
            return Err(error.into());
        }
        Ok((config.playing(&stream), output))
    }

    fn play(&mut self, output: Output<f32>, now: Instant) {
        let output = Arc::new(Mutex::new(output));
        let clock = Arc::clone(&output);
        self.shared
            .transport()
            .set_clock(Some(Box::new(move || read(&clock))));
        self.device = Device::Open {
            output,
            stall: StallTimer::new(STALLED),
            since: now,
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
