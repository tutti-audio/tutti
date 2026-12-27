use std::fmt;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tutti_audio_device::web_time::Instant;
use tutti_audio_device::{ConnectionEvent, GraphOutput, OutputConnection};
use tutti_graph::{Renderer, Samples};
use tutti_rt_lock::Mutex;

use crate::completion::IS_WEB_PAGE;
use crate::completion::assert_not_in_page;
use crate::input::{InputConnections, InputDevices};
use crate::key::NodeId;
use crate::output::{Event, OutputConfig, OutputDevices, OutputState};
use crate::session::SessionState;
use crate::streaming::StreamReader;
use crate::transport::SentNotesGuard;

/// Between two looks while a change is on its way to the audio thread.
const CHANGE_INTERVAL: Duration = Duration::from_millis(2);
/// Between two looks while nothing is on its way, to free what is no longer used.
const IDLE_INTERVAL: Duration = Duration::from_millis(50);
/// Between two looks while the transport follows a device.
#[cfg(all(
    feature = "midi",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
const FOLLOW_INTERVAL: Duration = Duration::from_millis(10);
/// How long a change waits for the user to click on a web page.
const WAITING_CHANGE_LIMIT: Duration = Duration::from_millis(500);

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
/// In a web page, [`poll`](Self::poll) it from a timer and also from the function that handles a
/// click: some browsers let a page play only then. `start` does the first by itself.
///
/// # Examples
///
/// Running it on a thread that the app starts, with a name of its choice:
///
/// ```
/// use std::thread;
/// use tutti_session::Session;
/// use tutti_session::tutti_audio_device::SilentDevice;
///
/// let builder = Session::builder().output_devices(|| [SilentDevice]);
/// let (session, driver) = builder.build::<u32>()?;
/// let thread = thread::Builder::new().name("sound".to_owned());
/// let thread = thread.spawn(move || driver.run())?;
///
/// // It ends with the last session.
/// drop(session);
/// thread.join().unwrap();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct Driver<Id> {
    // The connection holds the renderer and goes before `session_state`, which holds the graph: the graph
    // waits for its threads when it is dropped, and they end when the renderer is gone.
    connection: OutputConnection<f32>,
    /// What the connection was last told. The function that finds the devices reads it too, and
    /// must not see a newer one before that.
    config: Arc<Mutex<OutputConfig>>,
    /// Since when a web page waits for the user to click.
    waiting_since: Option<Instant>,
    /// Whether a device played at the last poll.
    had_device: bool,
    inputs: InputConnections<Id>,
    max_block: Samples,
    /// Reads for the clips where there is no thread for it.
    stream_reader: Option<StreamReader>,
    session_state: Arc<SessionState<Id>>,
    /// After the connection, so that nothing is rendered any more.
    _sent_notes: SentNotesGuard,
}

impl<Id: NodeId> Driver<Id> {
    pub(crate) fn new(
        renderer: Renderer<f32>,
        graph_outputs: Vec<GraphOutput>,
        output_devices: &OutputDevices,
        input_devices: InputDevices,
        session_state: Arc<SessionState<Id>>,
    ) -> Self {
        let max_block = renderer.config().max_block().samples();
        let config = Arc::new(Mutex::new(session_state.output.config()));
        let connection = output_devices.connect(renderer, graph_outputs, &config);
        session_state
            .transport()
            .set_output_clock(connection.clock());
        Self {
            connection,
            inputs: InputConnections::new(input_devices, max_block),
            config,
            waiting_since: None,
            had_device: false,
            max_block,
            stream_reader: IS_WEB_PAGE.then(|| session_state.stream_reader()),
            _sent_notes: SentNotesGuard(session_state.shared_transport()),
            session_state,
        }
    }

    /// Runs until the last [`Session`](crate::Session) is dropped, or the sound can never come
    /// back.
    ///
    /// See the [type's example](Self#examples).
    ///
    /// # Panics
    ///
    /// If this is called in a web page, which cannot wait.
    /// [`SessionBuilder::start`](crate::SessionBuilder::start) runs it there.
    pub fn run(mut self) {
        assert_not_in_page("start the session with `SessionBuilder::start`");
        self.session_state
            .output
            .set_driver_thread(thread::current());
        while let Some(next_poll) = self.poll(Instant::now()) {
            // A patch wakes the thread before that.
            thread::park_timeout(next_poll.saturating_duration_since(Instant::now()));
        }
    }

    /// Does what there is to do at `now`, and returns when to call it again. Returns `None` when it
    /// is over: the last [`Session`](crate::Session) is dropped, or the sound can never come back.
    ///
    /// It can be called earlier, and a patch made in the meantime is then heard earlier. Opening
    /// and closing a device blocks, on some systems for seconds. Nothing is heard then in any case.
    ///
    /// # Examples
    ///
    /// In a loop that the app has already, which does something else until the next call:
    ///
    /// ```
    /// use std::thread;
    /// use tutti_session::Session;
    /// use tutti_session::tutti_audio_device::SilentDevice;
    /// use tutti_session::web_time::Instant;
    ///
    /// let builder = Session::builder().output_devices(|| [SilentDevice]);
    /// let (session, mut driver) = builder.build::<u32>()?;
    /// let mut session = Some(session);
    ///
    /// while let Some(next_poll) = driver.poll(Instant::now()) {
    ///     // The app does its own work, and at some time ends the session.
    ///     drop(session.take());
    ///     thread::sleep(next_poll.saturating_duration_since(Instant::now()));
    /// }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn poll(&mut self, now: Instant) -> Option<Instant> {
        if self.all_sessions_dropped() {
            return None;
        }
        self.update_config(now);
        let next_poll = self.connection.poll(now)?;
        while let Some(event) = self.connection.next_event() {
            self.handle_event(event);
        }
        self.update_waiting();
        let state = self.session_state.output.state();
        if matches!(state, OutputState::Ended { .. }) {
            return None;
        }
        self.waiting_since = match state {
            OutputState::WaitingForUser { .. } => self.waiting_since.or(Some(now)),
            _ => None,
        };
        let has_device = self.connection.device().is_some();
        if self.had_device && !has_device {
            self.session_state.transport().release_sent_notes();
        }
        self.had_device = has_device;
        self.session_state.transport().retry_releases();
        if has_device {
            self.session_state.complete_heard();
            if let Some(since) = self.waiting_since {
                // An app may wait for a change before it shows what the user has to click on. But a
                // page also waits for a moment when it opens a device, and after the click.
                self.session_state.complete_as_not_heard(|change| {
                    change.has_waited(since, now, WAITING_CHANGE_LIMIT)
                });
            }
            // A device that was opened now starts at the next poll, and so has the change from its
            // first frame on.
            self.session_state.send_change();
        } else if matches!(state, OutputState::Lost { .. }) {
            self.session_state.complete_heard();
            self.session_state.complete_as_not_heard(|_| true);
            self.session_state.transport().skip_lost_sound();
        } else {
            // The last one was closed for another one, which can take long to open.
            self.session_state.output.set_state(OutputState::Opening);
        }
        self.session_state.free_unused();
        let event_sender = &self.session_state.output.event_sender;
        let next_input_poll = self
            .inputs
            .poll(self.session_state.inputs(), now, event_sender);
        let next_poll = next_input_poll.map_or(next_poll, |next| next.min(next_poll));
        let next_read = self
            .stream_reader
            .as_mut()
            .and_then(StreamReader::poll_in_page);
        let next_poll = next_read.map_or(next_poll, |next| next.min(next_poll));
        if self.session_state.worker.poll() {
            return Some(now);
        }
        let next_poll = next_poll.min(now + self.poll_delay());
        #[cfg(all(
            feature = "midi",
            not(all(target_arch = "wasm32", target_os = "unknown"))
        ))]
        let next_poll = if self.session_state.transport().poll_follower() {
            next_poll.min(now + FOLLOW_INTERVAL)
        } else {
            next_poll
        };
        Some(next_poll)
    }

    fn all_sessions_dropped(&self) -> bool {
        // The driver has the only one left.
        Arc::strong_count(&self.session_state) == 1
    }

    /// Tells the connection what the app wants.
    fn update_config(&mut self, now: Instant) {
        let config = self.session_state.output.config();
        let old_config = self.config.lock().clone();
        if config != old_config {
            let connection_config = config.to_connection_config(self.max_block);
            let device = self.connection.device();
            // A chosen device that plays goes on, whatever may play instead of it.
            let is_chosen_open = device.is_some_and(|device| !config.is_fallback(device));
            let is_fallback_changed = config.has_fallback != old_config.has_fallback;
            let must_reopen =
                config.device != old_config.device || (is_fallback_changed && !is_chosen_open);
            *self.config.lock() = config;
            self.connection.set_config(connection_config, now);
            if must_reopen {
                self.connection.reopen(now);
            }
        }
        if self.session_state.output.take_reopen_request() {
            self.connection.reopen(now);
        }
    }

    fn handle_event(&self, event: ConnectionEvent) {
        match event {
            ConnectionEvent::Running => self.report_running(),
            ConnectionEvent::NotOpened { name, id, error } => {
                self.send_event(Event::OutputNotOpened { name, id, error });
            }
            ConnectionEvent::Lost(error) => {
                self.send_event(Event::OutputLost { error });
            }
            ConnectionEvent::Notice(error) => self.send_event(Event::OutputNotice(error)),
            ConnectionEvent::Ended(error) => {
                self.send_event(Event::OutputEnded { error });
                self.session_state.close();
            }
            _ => {}
        }
    }

    /// Tells the app that the device plays, or that the browser waits for the user.
    fn report_running(&self) {
        let Some(device) = self.connection.device().cloned() else {
            return;
        };
        let is_fallback = self.config.lock().is_fallback(&device);
        self.send_event(if self.connection.is_waiting_for_user() {
            Event::OutputWaitingForUser {
                device,
                is_fallback,
            }
        } else {
            Event::OutputRunning {
                device,
                is_fallback,
            }
        });
    }

    /// Tells the app when the browser no longer waits for the user.
    fn update_waiting(&self) {
        let state = self.session_state.output.state();
        if matches!(state, OutputState::WaitingForUser { .. })
            && !self.connection.is_waiting_for_user()
        {
            self.report_running();
        }
    }

    /// Tells the app what happened, and changes the state with it.
    fn send_event(&self, event: Event<Id>) {
        let state = match event.clone() {
            Event::OutputRunning {
                device,
                is_fallback,
            } => Some(OutputState::Running {
                device,
                is_fallback,
            }),
            Event::OutputWaitingForUser {
                device,
                is_fallback,
            } => Some(OutputState::WaitingForUser {
                device,
                is_fallback,
            }),
            Event::OutputLost { error } => Some(OutputState::Lost { error }),
            Event::OutputEnded { error } => Some(OutputState::Ended { error }),
            _ => None,
        };
        if let Some(state) = state {
            self.session_state.output.set_state(state);
        }
        self.session_state.output.event_sender.send(&event);
    }

    /// Returns how long the changes and the transport have nothing to do.
    fn poll_delay(&self) -> Duration {
        // Nothing changes before the user has clicked on the page.
        if self.connection.device().is_none() || self.connection.is_waiting_for_user() {
            return IDLE_INTERVAL;
        }
        if self.session_state.is_changing() {
            return CHANGE_INTERVAL;
        }
        let time_to_change = self.session_state.transport().time_to_next_change();
        time_to_change.map_or(IDLE_INTERVAL, |time| {
            time.clamp(CHANGE_INTERVAL, IDLE_INTERVAL)
        })
    }
}

impl<Id> Drop for Driver<Id> {
    fn drop(&mut self) {
        if !matches!(self.session_state.output.state(), OutputState::Ended { .. }) {
            self.session_state.output.set_state(OutputState::Closed);
        }
        self.session_state.close();
    }
}

impl<Id> fmt::Debug for Driver<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Driver")
            .field("output", &self.session_state.output)
            .finish_non_exhaustive()
    }
}
