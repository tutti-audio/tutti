use std::collections::VecDeque;
use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};

use futures_core::Stream;
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::Losses;

use crate::waitable::Waitable;

/// What a session reports, oldest first, from [`Session::events`](crate::Session::events).
///
/// Every call of `events` gives a list of its own. The first one begins with what happened since
/// the session was started, and the others start empty. A list keeps the last
/// [`CAPACITY`](Self::CAPACITY) events: if the app reads too slowly, the oldest are
/// [lost](Self::losses).
///
/// # Reading the events
///
/// * [`try_next`](Self::try_next) does not wait. A user interface calls it for every frame it
///   draws.
/// * [`wait`](Self::wait) blocks a thread until there is an event.
/// * In async code, this is a [`Stream`]. The crate `futures-lite`, `futures-util` or
///   `tokio-stream` has the methods for it, in a trait `StreamExt`. No event is lost when the
///   future of its `next` is dropped.
///
/// ```
/// use futures_lite::StreamExt;
/// use tutti_session::{Event, Events};
///
/// async fn show_device(mut events: Events<Event>) {
///     // Ends when the session does.
///     while let Some(event) = events.next().await {
///         match event {
///             Event::OutputRunning { device, .. } => println!("playing on {}", device.name),
///             Event::OutputLost { error, .. } => println!("no sound: {error}"),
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
    pub fn wait(&mut self) -> Option<E> {
        self.0.wait(EventQueueState::take_next)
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
            queue.update(|state| {
                if state.events.len() == Events::<E>::CAPACITY {
                    state.events.pop_front();
                    state.losses += Losses::evicted(1);
                }
                state.events.push_back(event.clone());
                true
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
