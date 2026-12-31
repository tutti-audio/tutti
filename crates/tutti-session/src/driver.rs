use std::fmt;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tutti_audio_device::web_time::Instant;
use tutti_audio_device::{
    ConnectionConfig, ConnectionEvent, ConnectionState, GraphOutput, OutputConnection,
};
use tutti_graph::Renderer;
use tutti_rt_lock::Mutex;

use crate::applied::ClickWait;
use crate::completion::assert_not_in_page;
use crate::events::Event;
use crate::input::{InputConnections, InputDevices};
use crate::key::NodeId;
use crate::output::OutputDevices;
use crate::sample::SessionSample;
use crate::session::{SessionState, drop_error};
use crate::transport::SentNotesGuard;

/// How long a call of [`Driver::poll`] does the work of the nodes where there is no thread for it.
/// It is a quarter of the time between two pictures of a web page.
const NODE_WORK_TIME: Duration = Duration::from_millis(4);

/// Between two looks while a change is on its way to the audio thread.
const CHANGE_INTERVAL: Duration = Duration::from_millis(2);
/// Between two looks while nothing is on its way, to free what is no longer used.
const IDLE_INTERVAL: Duration = Duration::from_millis(50);
/// Between two sends to MIDI devices where no thread sends, as in a web page.
#[cfg(feature = "midi")]
const MIDI_SEND_INTERVAL: Duration = Duration::from_millis(10);
/// How long until the next look at whether the nodes are ready, while one waits for that.
const READY_INTERVAL: Duration = Duration::from_millis(10);

/// Keeps a session running: it opens the sound card, goes on with another device when one is
/// lost, tells the app what was heard and frees what is no longer used.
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
///
/// `F` is the type of the session's samples.
pub struct Driver<Id, F: SessionSample = f32> {
    /// `None` once [`poll`](Driver::poll) has said that it is over.
    running: Option<Box<RunningDriver<Id, F>>>,
}

/// What a driver holds until it is over: dropping it closes all of that.
struct RunningDriver<Id, F: SessionSample> {
    // The connection holds the renderer and goes before `session_state`, which holds the graph: the graph
    // waits for its threads when it is dropped, and they end when the renderer is gone.
    connection: OutputConnection<F>,
    /// What the connection was last told. The function that finds the devices reads it too, and
    /// must not see a newer one before that.
    config: Arc<Mutex<ConnectionConfig>>,
    /// Since when a web page waits for the user to click.
    waiting_since: Option<Instant>,
    /// Whether a device played at the last poll.
    had_device: bool,
    inputs: InputConnections<Id, F>,
    /// Whether no thread does the work of the nodes, so that [`poll`](Self::poll) does it.
    must_serve_node_work: bool,
    session_state: Arc<SessionState<Id, F>>,
    /// After the connection, so that nothing is rendered any more.
    _sent_notes: SentNotesGuard,
}

impl<Id: NodeId, F: SessionSample> Driver<Id, F> {
    pub(crate) fn new(
        renderer: Renderer<F>,
        graph_outputs: Vec<GraphOutput>,
        output_devices: &OutputDevices,
        input_devices: InputDevices,
        session_state: Arc<SessionState<Id, F>>,
        must_serve_node_work: bool,
    ) -> Self {
        let max_block = renderer.config().max_block().samples();
        let config = Arc::new(Mutex::new(session_state.output.config()));
        let connection = output_devices.connect(renderer, graph_outputs, &config);
        session_state
            .transport()
            .set_output_clock(connection.clock());
        let running = RunningDriver {
            connection,
            inputs: InputConnections::new(input_devices, max_block),
            config,
            waiting_since: None,
            had_device: false,
            must_serve_node_work,
            _sent_notes: SentNotesGuard(session_state.shared_transport()),
            session_state,
        };
        Self {
            running: Some(Box::new(running)),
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
        if let Some(running) = &self.running {
            let session_state = &running.session_state;
            session_state.output.set_driver_thread(thread::current());
            session_state
                .transport()
                .set_driver_thread(thread::current());
        }
        while let Some(next_poll) = self.poll(Instant::now()) {
            // A patch wakes the thread before that.
            thread::park_timeout(next_poll.saturating_duration_since(Instant::now()));
        }
    }

    /// Does what there is to do at `now`, and returns when to call it again. Returns `None` when it
    /// is over: the last [`Session`](crate::Session) is dropped, or the sound can never come back.
    /// By then all that the driver held is let go, also while the app keeps it: the sound device
    /// and the input devices are closed, the notes on MIDI devices have ended, the ports of all
    /// MIDI nodes are closed, and the session is closed.
    ///
    /// `now` must be the present, as `Instant::now()` gives it. With a time ahead of it, a device
    /// that the transport follows seems to have stopped sending.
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
        let next_poll = self.running.as_mut()?.poll(now);
        if next_poll.is_none() {
            self.running = None;
        }
        next_poll
    }
}

impl<Id: NodeId, F: SessionSample> RunningDriver<Id, F> {
    fn poll(&mut self, now: Instant) -> Option<Instant> {
        if self.all_sessions_dropped() {
            return None;
        }
        self.update_config(now);
        let next_poll = self.connection.poll(now)?;
        // Who reads an event reads a list that is no older.
        self.session_state
            .output
            .set_devices(self.connection.devices());
        while let Some(event) = self.connection.next_event() {
            self.handle_event(event);
        }
        // Some states come without an event, such as that the next device is being opened.
        let state = self.connection.state();
        self.session_state.output.set_state(Some(state.clone()));
        if matches!(state, ConnectionState::Ended(_)) {
            // The session is closed.
            self.inputs.close();
            return None;
        }
        self.waiting_since = match state {
            ConnectionState::WaitingForUser(_) => self.waiting_since.or(Some(now)),
            _ => None,
        };
        let has_device = self.connection.device().is_some();
        if self.had_device && !has_device {
            self.session_state.transport().release_sent_notes();
        }
        self.had_device = has_device;
        // Also between two devices: what the last one played is heard, and the rest waits.
        self.session_state.complete_heard();
        // Whether one that waits for a block to be rendered waits no longer: none will be for now.
        // A change and a wait for readiness end by this alike.
        let is_lost = matches!(state, ConnectionState::Lost(_));
        let page_waiting_since = self.waiting_since;
        let gives_up = |click_wait: &mut ClickWait| match (has_device, page_waiting_since) {
            // An app may wait before it shows what the user has to click on. But a page also waits
            // for a moment when it opens a device, and after the click.
            (true, Some(since)) => click_wait.is_over(since, now),
            (true, None) => false,
            (false, _) => is_lost,
        };
        self.session_state
            .complete_as_not_heard(|change| gives_up(&mut change.click_wait));
        if !has_device {
            self.session_state.transport().end_commands_without_device();
        }
        self.session_state.finish_ready_waits(gives_up);
        self.session_state.free_unused();
        let event_sender = &self.session_state.output.event_sender;
        let next_input_poll = self
            .inputs
            .poll(self.session_state.inputs(), now, event_sender);
        let next_poll = next_input_poll.map_or(next_poll, |next| next.min(next_poll));
        let next_poll = if self.must_serve_node_work {
            let (idle, failure) = self.session_state.serve_node_work(NODE_WORK_TIME);
            drop_error(failure);
            next_poll.min(now + idle)
        } else {
            next_poll
        };
        let next_poll = self.send_midi_outputs(now, next_poll);
        if self.session_state.worker.poll() {
            return Some(now);
        }
        let next_poll = next_poll.min(now + self.poll_delay(now));
        let next_follow = self.poll_follower(now);
        Some(next_follow.map_or(next_poll, |next| next.min(next_poll)))
    }

    /// Sends what MIDI outputs without a thread have, and returns `next_poll`, or the earlier
    /// time when to send again.
    fn send_midi_outputs(&self, now: Instant, next_poll: Instant) -> Instant {
        #[cfg(feature = "midi")]
        {
            // Whether a block can still be rendered, in which a node that was taken out runs.
            let can_render =
                self.connection.device().is_some() && !self.connection.is_waiting_for_user();
            let transport = self.session_state.transport();
            let outputs = transport.midi_outputs();
            let is_retiring = outputs.finish_retired(can_render);
            if outputs.send_for_nodes_without_thread() || is_retiring {
                return next_poll.min(now + MIDI_SEND_INTERVAL);
            }
        }
        #[cfg(not(feature = "midi"))]
        let _ = now;
        next_poll
    }

    /// Returns when to look at the followed device again at the latest, if one is followed.
    fn poll_follower(&self, now: Instant) -> Option<Instant> {
        let poll = self.session_state.transport().poll_follower(now);
        #[cfg(feature = "midi")]
        for error in poll.refused {
            let event = Event::RestoreRefused(error);
            self.session_state.output.event_sender.send(&event);
        }
        poll.next
    }

    fn all_sessions_dropped(&self) -> bool {
        // The driver has the only one left.
        Arc::strong_count(&self.session_state) == 1
    }

    /// Tells the connection what the app wants.
    fn update_config(&mut self, now: Instant) {
        let config = self.session_state.output.config();
        if config != *self.config.lock() {
            self.config.lock().clone_from(&config);
            self.connection.set_config(config, now);
        }
        if self.session_state.output.take_reopen_request() {
            self.connection.reopen(now);
        }
    }

    fn handle_event(&self, event: ConnectionEvent) {
        // Who reads the event reads a state that is no older.
        let output = &self.session_state.output;
        output.set_state(Some(self.connection.state()));
        let is_ended = matches!(event, ConnectionEvent::Ended { .. });
        output.event_sender.send(&Event::Output(event));
        if is_ended {
            self.session_state.close();
        }
    }

    /// Returns how long the changes and the transport have nothing to do.
    fn poll_delay(&self, now: Instant) -> Duration {
        // Nothing changes before the user has clicked on the page.
        if self.connection.device().is_none() || self.connection.is_waiting_for_user() {
            return IDLE_INTERVAL;
        }
        if self.session_state.is_changing() {
            return CHANGE_INTERVAL;
        }
        let time_to_change = self.session_state.transport().time_to_next_change(now);
        let delay = time_to_change.map_or(IDLE_INTERVAL, |time| {
            time.clamp(CHANGE_INTERVAL, IDLE_INTERVAL)
        });
        // Nothing says when a node gets ready. The graph's change notifier would, but it takes a
        // thread that runs its tick and wakes this one, which a web page has not.
        if self.session_state.has_ready_waiters() {
            delay.min(READY_INTERVAL)
        } else {
            delay
        }
    }
}

impl<Id, F: SessionSample> Drop for RunningDriver<Id, F> {
    fn drop(&mut self) {
        // Why it ended stays to be read.
        let state = self.session_state.output.state();
        if !matches!(state, Some(ConnectionState::Ended(_))) {
            self.session_state.output.set_state(None);
        }
        self.session_state.output.set_devices(&[]);
        // What is to be sent to the followed device, such as the stop that the app gave just
        // before it dropped the session.
        let now = Instant::now();
        self.session_state.transport().poll_follower(now);
        self.session_state.close();
    }
}

impl<Id, F: SessionSample> fmt::Debug for Driver<Id, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let output = self
            .running
            .as_ref()
            .map(|running| &running.session_state.output);
        f.debug_struct("Driver")
            .field("output", &output)
            .finish_non_exhaustive()
    }
}
