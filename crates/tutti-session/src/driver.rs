use std::fmt;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use tutti_audio_device::web_time::Instant;
use tutti_audio_device::{ConnectionEvent, GraphOutput, OutputConnection};
use tutti_graph::{Renderer, Samples};

use crate::output::{Event, OutputConfig, OutputDevices, OutputState, lock};
use crate::session::Shared;

/// Between two looks while a change is on its way to the audio thread.
const CHANGE_INTERVAL: Duration = Duration::from_millis(2);
/// Between two looks while nothing is on its way, to free what is no longer used.
const IDLE_INTERVAL: Duration = Duration::from_millis(50);

/// Keeps a session running: it opens the sound card, sends the changes to the audio thread and
/// goes on with another device when one is lost.
///
/// Most apps do not need it: [`SessionBuilder::start`](crate::SessionBuilder::start) runs it on a
/// thread of its own. Take it from [`SessionBuilder::build`](crate::SessionBuilder::build) to
/// [`run`](Self::run) it on a thread of the app, or to call [`poll`](Self::poll) from a loop that
/// the app has already.
///
/// When it is dropped, the sound stops and the session is closed.
///
/// It does not work on the web yet, where a device never gives back what it plays.
pub struct Driver<Id> {
    // The connection holds the renderer and goes before `shared`, which holds the graph: the graph
    // waits for its threads when it is dropped, and they end when the renderer is gone.
    connection: OutputConnection<f32>,
    /// What the connection was last told. The function that finds the devices reads it too, and
    /// must not see a newer one before that.
    config: Arc<Mutex<OutputConfig>>,
    max_block: Samples,
    shared: Arc<Shared<Id>>,
}

impl<Id> Driver<Id> {
    pub(crate) fn new(
        renderer: Renderer<f32>,
        graph_outputs: Vec<GraphOutput>,
        devices: &OutputDevices,
        shared: Arc<Shared<Id>>,
    ) -> Self {
        let max_block = renderer.config().max_block().samples();
        let config = Arc::new(Mutex::new(shared.output.config()));
        let connection = devices.connect(renderer, graph_outputs, &config);
        shared.transport().set_clock(connection.clock());
        Self {
            connection,
            config,
            max_block,
            shared,
        }
    }

    /// Runs until the last [`Session`](crate::Session) is dropped, or the sound can never come
    /// back.
    pub fn run(mut self) {
        self.shared.output.set_driver(thread::current());
        while let Some(next) = self.poll(Instant::now()) {
            // A patch wakes the thread before that.
            thread::park_timeout(next.saturating_duration_since(Instant::now()));
        }
    }

    /// Does what there is to do at `now`, and returns when to call it again. Returns `None` when it
    /// is over: the last [`Session`](crate::Session) is dropped, or the sound can never come back.
    ///
    /// It can be called earlier, and a patch made in the meantime is then heard earlier. Opening
    /// and closing a device blocks, on some systems for seconds. Nothing is heard then in any case.
    pub fn poll(&mut self, now: Instant) -> Option<Instant> {
        if self.all_sessions_dropped() {
            return None;
        }
        self.update_config(now);
        let next_poll = self.connection.poll(now)?;
        while let Some(event) = self.connection.next_event() {
            self.handle_event(event);
        }
        let state = self.shared.output.state();
        if matches!(state, OutputState::Ended { .. }) {
            return None;
        }
        if self.connection.device().is_some() {
            self.shared.complete_applied();
            // A device that was opened now starts at the next poll, and so has the change from its
            // first frame on.
            self.shared.send_change();
        } else if matches!(state, OutputState::Lost { .. }) {
            self.shared.complete_all_applied();
        } else {
            // The last one was closed for another one, which can take long to open.
            self.shared.output.set_state(OutputState::Opening);
        }
        self.shared.free_unused();
        Some(next_poll.min(now + self.poll_delay()))
    }

    fn all_sessions_dropped(&self) -> bool {
        // The driver has the only one left.
        Arc::strong_count(&self.shared) == 1
    }

    /// Tells the connection what the app wants.
    fn update_config(&mut self, now: Instant) {
        let config = self.shared.output.config();
        let old = lock(&self.config).clone();
        if config != old {
            let connection_config = config.to_connection_config(self.max_block);
            let device = self.connection.device();
            // A chosen device that plays goes on, whatever may play instead of it.
            let is_chosen_open = device.is_some_and(|device| !config.is_fallback(device));
            let is_fallback_changed = config.has_fallback != old.has_fallback;
            let must_reopen =
                config.device != old.device || (is_fallback_changed && !is_chosen_open);
            *lock(&self.config) = config;
            self.connection.set_config(connection_config, now);
            if must_reopen {
                self.connection.reopen(now);
            }
        }
        if self.shared.output.take_reopen() {
            self.connection.reopen(now);
        }
    }

    fn handle_event(&self, event: ConnectionEvent) {
        match event {
            ConnectionEvent::Running => {
                if let Some(device) = self.connection.device().cloned() {
                    let is_fallback = lock(&self.config).is_fallback(&device);
                    self.send_event(Event::OutputRunning {
                        device,
                        is_fallback,
                    });
                }
            }
            ConnectionEvent::NotOpened { name, id, error } => {
                self.send_event(Event::OutputNotOpened { name, id, error });
            }
            ConnectionEvent::Lost(error) => {
                self.send_event(Event::OutputLost { error });
            }
            ConnectionEvent::Notice(error) => self.send_event(Event::OutputNotice(error)),
            ConnectionEvent::Ended(error) => {
                self.send_event(Event::OutputEnded { error });
                self.shared.close();
            }
            _ => {}
        }
    }

    /// Tells the app what happened, and changes the state with it.
    fn send_event(&self, event: Event) {
        let state = match event.clone() {
            Event::OutputRunning {
                device,
                is_fallback,
            } => Some(OutputState::Running {
                device,
                is_fallback,
            }),
            Event::OutputLost { error } => Some(OutputState::Lost { error }),
            Event::OutputEnded { error } => Some(OutputState::Ended { error }),
            Event::OutputNotOpened { .. } | Event::OutputNotice(_) => None,
        };
        if let Some(state) = state {
            self.shared.output.set_state(state);
        }
        self.shared.output.events.send(&event);
    }

    /// Returns how long the changes and the transport have nothing to do.
    fn poll_delay(&self) -> Duration {
        if self.connection.device().is_none() {
            return IDLE_INTERVAL;
        }
        if self.shared.is_changing() {
            return CHANGE_INTERVAL;
        }
        let command = self.shared.transport().next_command();
        command.map_or(IDLE_INTERVAL, |wait| {
            wait.clamp(CHANGE_INTERVAL, IDLE_INTERVAL)
        })
    }
}

impl<Id> Drop for Driver<Id> {
    fn drop(&mut self) {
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
