use std::collections::VecDeque;
use std::fmt;
use std::pin::Pin;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::Stream;
use tutti_audio_device::ConnectionEvent;
use tutti_nodes_clip::tutti_graph_node::WorkError;
use tutti_rt_lock::Mutex;
use tutti_rt_panic::catch;
use tutti_timeline::tutti_units::Losses;

use crate::waitable::Waitable;

/// Something that happened to a session, from [`Session::events`](crate::Session::events).
///
/// `Id` is what the app names its nodes with.
///
/// The events of the connections are those of the lower crates, as they are.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Event<Id = u32> {
    /// What happened to the connection of the output. It is one of those of
    /// [`OutputConnection::next_event`](tutti_audio_device::OutputConnection::next_event).
    ///
    /// [`Session::output_state`](crate::Session::output_state) says where the connection is.
    Output(ConnectionEvent),
    /// What happened to the connection of an [`input`](crate::input).
    ///
    /// [`InputControls::state`](crate::InputControls::state) says where the connection is.
    #[non_exhaustive]
    Input {
        /// The node.
        id: Id,
        /// What happened.
        event: ConnectionEvent,
    },
    #[cfg(feature = "midi")]
    /// What happened to the connection of a [`midi_input`](crate::midi_input). It is never
    /// [`Received`](crate::MidiInputEvent::Received) or
    /// [`PacketsLost`](crate::MidiInputEvent::PacketsLost): the node takes those.
    ///
    /// [`MidiInputControls::state`](crate::MidiInputControls::state) says where the connection is.
    /// One to all ports can change that with no event, as when a port that did not work goes away:
    /// [`Ports::add_change_notifier`](tutti_midi_connection::Ports::add_change_notifier) tells of
    /// that.
    #[non_exhaustive]
    MidiInput {
        /// The node.
        id: Id,
        /// What happened.
        event: crate::MidiInputEvent,
    },
    #[cfg(feature = "midi")]
    /// What happened to the connection of a [`midi_output`](crate::midi_output).
    ///
    /// [`MidiOutputControls::state`](crate::MidiOutputControls::state) says where the connection
    /// is.
    #[non_exhaustive]
    MidiOutput {
        /// The node.
        id: Id,
        /// What happened.
        event: crate::MidiOutputEvent,
    },
    #[cfg(feature = "midi")]
    /// What happened to the connection to the device that is followed. It is never
    /// [`Received`](crate::MidiInputEvent::Received) or
    /// [`PacketsLost`](crate::MidiInputEvent::PacketsLost).
    ///
    /// [`FollowedDevice::state`](crate::FollowedDevice::state) says where the connection is.
    FollowedDevice(crate::MidiInputEvent),
    #[cfg(feature = "midi")]
    /// What happened to the connection of the output on which the followed device is sent
    /// [`MachineControl`](crate::MachineControl) commands, such as that there is no port for it.
    ///
    /// [`FollowedDevice::control_state`](crate::FollowedDevice::control_state) says where the
    /// connection is.
    ControlledDevice(crate::MidiOutputEvent),
    #[cfg(feature = "midi")]
    /// A tempo map or a loop of the app, which a `follow` took, could not be given back when the
    /// following ended. The error has the command, so the app can give it again.
    RestoreRefused(tutti_timeline::CommandError),
    #[cfg(all(feature = "plugin", not(target_family = "wasm")))]
    /// What happened to a [plugin](crate::plugin) that a patch has.
    #[non_exhaustive]
    Plugin {
        /// The node.
        id: Id,
        /// What happened.
        event: crate::PluginEvent,
    },
    /// The background work of a node failed, such as reading the file of a
    /// [`clip`](crate::clip()), or a node reported an error while it played.
    ///
    /// A clip is silent from there on, until
    /// [`ClipControls::retry`](crate::ClipControls::retry) succeeds.
    ///
    /// It says what was so when it failed. A patch that replaces the node at that moment may have
    /// put another one under its id, which may be fine: the node's controls say what is so now,
    /// such as [`fault`](crate::ClipControls::fault) of a clip's.
    #[non_exhaustive]
    NodeFailed {
        /// The node, or `None` if it is none of the app's: one that the session adds itself, such
        /// as for the speakers or a [recording](crate::Session::record).
        id: Option<Id>,
        /// Why.
        error: WorkError,
    },
}

/// What a session reports, oldest first, from [`Session::events`](crate::Session::events).
///
/// Every call of `events` gives a list of its own. The first one begins with what happened since
/// the session was started, and the others start empty. A list keeps the last
/// [`CAPACITY`](Self::CAPACITY) events: if the app reads too slowly, the oldest are
/// [lost](Self::losses).
///
/// Where a connection is now, its `state` says, such as
/// [`Session::output_state`](crate::Session::output_state): a reader that comes late or lost events
/// reads that. A clip keeps its [`fault`](crate::tutti_nodes_clip::ClipControls::fault). A
/// [`Notice`](crate::ConnectionEvent::Notice) of an audio connection, and the failure of another
/// node, are told by their event alone.
///
/// # Wakers
///
/// The waker of a task that waits for an event must only wake the task. It can run on a thread of
/// the MIDI system, inside the function of a connection: a patch made there that adds a MIDI node
/// panics, as a call of `follow` does. The new node's state is then `Ended`, and the next patch
/// that gives it another config makes it anew.
///
/// # Reading the events
///
/// * [`try_next`](Self::try_next) does not wait. A user interface calls it for every frame it
///   draws.
/// * [`wait_next`](Self::wait_next) blocks a thread until there is an event.
/// * In async code, this is a [`Stream`]. The crate `futures-lite`, `futures-util` or
///   `tokio-stream` has the methods for it, in a trait `StreamExt`. No event is lost when the
///   future of its `next` is dropped.
///
/// ```
/// use futures_lite::StreamExt;
/// use tutti_session::tutti_audio_device::ConnectionEvent;
/// use tutti_session::{Event, Events};
///
/// async fn show_device(mut events: Events<Event>) {
///     // Ends when the session does.
///     while let Some(event) = events.next().await {
///         match event {
///             Event::Output(ConnectionEvent::Opened(device)) => println!("on {}", device.name),
///             Event::Output(ConnectionEvent::Lost { error, .. }) => println!("no sound: {error}"),
///             _ => {}
///         }
///     }
/// }
/// ```
pub struct Events<E>(Arc<EventQueue<E>>);

type EventQueue<E> = Waitable<EventQueueState<E>>;

struct EventQueueState<E> {
    events: VecDeque<E>,
    losses: Losses,
    is_closed: bool,
}

impl<E> EventQueueState<E> {
    const fn new(is_closed: bool) -> Self {
        Self {
            events: VecDeque::new(),
            losses: Losses::ZERO,
            is_closed,
        }
    }

    /// Takes the next event, or `None` if no more come. It is pending while one may come.
    fn take_next(&mut self) -> Poll<Option<E>> {
        let event = self.events.pop_front();
        if event.is_none() && !self.is_closed {
            return Poll::Pending;
        }
        Poll::Ready(event)
    }
}

impl<E> Events<E> {
    /// The most events that wait to be read.
    pub const CAPACITY: usize = 64;

    /// Blocks until there is an event and returns it, or `None` once the session is closed and all
    /// events are read.
    ///
    /// # Panics
    ///
    /// If there is no event, and it is called in the function that
    /// [finds the devices](crate::SessionBuilder::output_devices). The session waits for that one.
    /// Or if there is no event in a web page, which cannot wait. Read them as a stream there.
    pub fn wait_next(&mut self) -> Option<E> {
        self.0.wait(EventQueueState::take_next)
    }

    /// Blocks until there is an event, for no longer than `timeout`, and returns it.
    ///
    /// # Errors
    ///
    /// [`Timeout`](RecvTimeoutError::Timeout) if none came in that time, and
    /// [`Disconnected`](RecvTimeoutError::Disconnected) once the session is closed and all events
    /// are read.
    ///
    /// # Panics
    ///
    /// As [`wait_next`](Self::wait_next). With a `timeout` of zero it never blocks.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::mpsc::RecvTimeoutError;
    /// use std::time::Duration;
    ///
    /// use tutti_session::Session;
    ///
    /// let (session, offline) = Session::builder().offline::<u32>()?;
    /// let mut events = session.events();
    /// let soon = Duration::from_millis(1);
    /// let next = events.wait_next_timeout(soon);
    /// assert!(matches!(next, Err(RecvTimeoutError::Timeout)));
    ///
    /// // The session ends.
    /// drop(offline);
    /// let next = events.wait_next_timeout(soon);
    /// assert!(matches!(next, Err(RecvTimeoutError::Disconnected)));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn wait_next_timeout(&mut self, timeout: Duration) -> Result<E, RecvTimeoutError> {
        self.0
            .wait_next_timeout(timeout, EventQueueState::take_next)
    }

    /// Returns the next event if there is one now, for example once for every frame of a user
    /// interface.
    pub fn try_next(&mut self) -> Option<E> {
        self.0.lock().events.pop_front()
    }

    /// Returns whether no more events will come. Those that came before can still be read.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.0.lock().is_closed
    }

    /// Returns how many events were lost because they were not read in time.
    ///
    /// They are [`evicted`](Losses::evicted): the oldest one makes room for a new one.
    #[must_use]
    pub fn losses(&self) -> Losses {
        self.0.lock().losses
    }
}

impl<E> fmt::Debug for Events<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.0.lock();
        f.debug_struct("Events")
            .field("len", &state.events.len())
            .field("losses", &state.losses)
            .field("is_closed", &state.is_closed)
            .finish()
    }
}

/// Gives each event, and ends once the session is closed and all events are read.
///
/// # Panics
///
/// If there is no event, and it is polled in the function that
/// [finds the devices](crate::SessionBuilder::output_devices).
impl<E> Stream for Events<E> {
    type Item = E;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<E>> {
        self.0.poll(cx, EventQueueState::take_next)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let state = self.0.lock();
        let len = state.events.len();
        (len, state.is_closed.then_some(len))
    }
}

/// The session's end.
pub(crate) struct EventSender<E>(Mutex<EventQueues<E>>);

struct EventQueues<E> {
    /// One for each [`Events`]. `None` once the session is closed.
    open: Option<Vec<Weak<EventQueue<E>>>>,
    /// The first one, until the app asks for it: a device can open before that.
    first: Option<Arc<EventQueue<E>>>,
}

impl<E> EventSender<E> {
    pub(crate) fn new() -> Self {
        let first = Arc::new(Waitable::new(EventQueueState::new(false)));
        Self(Mutex::new(EventQueues {
            open: Some(vec![Arc::downgrade(&first)]),
            first: Some(first),
        }))
    }

    pub(crate) fn subscribe(&self) -> Events<E> {
        let mut queues = self.0.lock();
        if let Some(first) = queues.first.take() {
            return Events(first);
        }
        let queue = Arc::new(Waitable::new(EventQueueState::new(queues.open.is_none())));
        if let Some(open_queues) = &mut queues.open {
            open_queues.push(Arc::downgrade(&queue));
        }
        Events(queue)
    }

    pub(crate) fn send(&self, event: &E)
    where
        E: Clone,
    {
        let mut queues = self.0.lock();
        let Some(open_queues) = &mut queues.open else {
            return;
        };
        open_queues.retain(|queue| queue.strong_count() > 0);
        let open_queues: Vec<_> = open_queues.iter().filter_map(Weak::upgrade).collect();
        drop(queues);
        for queue in open_queues {
            // It wakes who waits for the events, which is code of the app. A panic there must not
            // end the thread that sends, nor keep the event from the other lists.
            let _ = catch(|| {
                queue.update(|state| {
                    if state.events.len() == Events::<E>::CAPACITY {
                        state.events.pop_front();
                        state.losses += Losses::evicted(1);
                    }
                    state.events.push_back(event.clone());
                    true
                });
            });
        }
    }

    pub(crate) fn close(&self) {
        let queues = self.0.lock().open.take();
        for queue in queues.iter().flatten().filter_map(Weak::upgrade) {
            queue.update(|state| {
                state.is_closed = true;
                true
            });
        }
    }
}
