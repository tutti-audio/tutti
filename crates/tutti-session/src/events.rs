use std::collections::VecDeque;
use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Waker};

use futures_core::Stream;

use crate::completion::assert_can_wait;

/// What a session reports, oldest first, from [`Session::events`](crate::Session::events).
///
/// Every call of `events` gives a list of its own, which starts empty. It keeps the last
/// [`CAPACITY`](Self::CAPACITY) events: if the app reads too slowly, the oldest are
/// [lost](Self::lost).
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

struct EventQueue<E> {
    state: Mutex<EventQueueState<E>>,
    changed: Condvar,
}

struct EventQueueState<E> {
    events: VecDeque<E>,
    lost: u64,
    is_closed: bool,
    waker: Option<Waker>,
}

impl<E> EventQueue<E> {
    fn new(is_closed: bool) -> Self {
        Self {
            state: Mutex::new(EventQueueState {
                events: VecDeque::new(),
                lost: 0,
                is_closed,
                waker: None,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, EventQueueState<E>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, update: impl FnOnce(&mut EventQueueState<E>)) {
        let mut state = self.lock();
        update(&mut state);
        let waker = state.waker.take();
        // An executor may run the task inside `wake`, so the lock is released first.
        drop(state);
        self.changed.notify_all();
        if let Some(waker) = waker {
            waker.wake();
        }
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
    pub fn wait(&mut self) -> Option<E> {
        let mut state = self.0.lock();
        let is_waiting =
            |state: &mut EventQueueState<E>| state.events.is_empty() && !state.is_closed;
        if is_waiting(&mut state) {
            assert_can_wait();
        }
        let state = self.0.changed.wait_while(state, is_waiting);
        let mut state = state.unwrap_or_else(PoisonError::into_inner);
        state.events.pop_front()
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
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.0.lock().lost
    }
}

impl<E> fmt::Debug for Events<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.0.lock();
        f.debug_struct("Events")
            .field("len", &state.events.len())
            .field("lost", &state.lost)
            .field("is_closed", &state.is_closed)
            .finish()
    }
}

/// Gives each event, and ends once the session is closed and all events are read.
///
/// # Panics
///
/// As [`Events::wait`] does.
impl<E> Stream for Events<E> {
    type Item = E;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<E>> {
        let mut state = self.0.lock();
        if let Some(event) = state.events.pop_front() {
            return Poll::Ready(Some(event));
        }
        if state.is_closed {
            return Poll::Ready(None);
        }
        assert_can_wait();
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let state = self.0.lock();
        let len = state.events.len();
        (len, state.is_closed.then_some(len))
    }
}

/// The session's end: one queue for each [`Events`]. `None` once it is closed.
pub(crate) struct EventSender<E>(Mutex<Option<Vec<Weak<EventQueue<E>>>>>);

impl<E> EventSender<E> {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Some(Vec::new())))
    }

    fn lock(&self) -> MutexGuard<'_, Option<Vec<Weak<EventQueue<E>>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn subscribe(&self) -> Events<E> {
        let mut queues = self.lock();
        let queue = Arc::new(EventQueue::new(queues.is_none()));
        if let Some(queues) = &mut *queues {
            queues.push(Arc::downgrade(&queue));
        }
        Events(queue)
    }

    pub(crate) fn send(&self, event: &E)
    where
        E: Clone,
    {
        let mut queues = self.lock();
        let Some(open_queues) = &mut *queues else {
            return;
        };
        open_queues.retain(|queue| queue.strong_count() > 0);
        let open_queues: Vec<_> = open_queues.iter().filter_map(Weak::upgrade).collect();
        drop(queues);
        for queue in open_queues {
            queue.update(|state| {
                if state.events.len() == Events::<E>::CAPACITY {
                    state.events.pop_front();
                    state.lost += 1;
                }
                state.events.push_back(event.clone());
            });
        }
    }

    pub(crate) fn close(&self) {
        let queues = self.lock().take();
        for queue in queues.iter().flatten().filter_map(Weak::upgrade) {
            queue.update(|state| state.is_closed = true);
        }
    }
}
