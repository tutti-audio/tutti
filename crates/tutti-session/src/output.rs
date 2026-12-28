//! Which device a session plays on, and how that goes.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;

use tutti_audio_device::{
    ConnectionConfig, ConnectionError, DeviceError, DeviceId, GraphOutput, OpenDevice,
    OutputConnection, OutputDevice,
};
use tutti_graph::Renderer;
use tutti_rt_lock::Mutex;

use crate::completion::while_finding_devices;
use crate::events::EventSender;
use crate::input::InputState;
use tutti_nodes_clip::tutti_graph_node::WorkError;

/// Connects a graph to the devices there are.
type ConnectOutput = dyn Fn(Renderer<f32>, Vec<GraphOutput>, &Arc<Mutex<ConnectionConfig>>) -> OutputConnection<f32>
    + Send
    + Sync;

/// The devices that a session can play on.
#[derive(Clone)]
pub(crate) struct OutputDevices(Arc<ConnectOutput>);

impl OutputDevices {
    /// `find_devices` returns the devices there are now, the default one first. It gets the id of
    /// the chosen one, which it may know without listing it.
    pub(crate) fn new<D: OutputDevice + 'static>(
        find_devices: impl Fn(Option<&DeviceId>) -> Vec<D> + Send + Sync + 'static,
    ) -> Self {
        let find_devices = Arc::new(find_devices);
        Self(Arc::new(move |renderer, graph_outputs, config| {
            let connection_config = config.lock().clone();
            let find_devices = Arc::clone(&find_devices);
            OutputConnection::new(renderer, graph_outputs, connection_config, move |chosen| {
                while_finding_devices(|| find_devices(chosen))
            })
        }))
    }

    /// Returns the devices of the system, which are none without the `cpal` feature.
    pub(crate) fn system() -> Self {
        #[cfg(feature = "cpal")]
        return Self::new(|chosen| {
            // The chosen one comes from the list if it is there, and not from the default one: on some
            // systems that moves the sound along when the default changes.
            let chosen_device = chosen.and_then(tutti_cpal::Device::output);
            let default_device = tutti_cpal::Device::default_output();
            let all_devices = tutti_cpal::Device::outputs().unwrap_or_default();
            chosen_device
                .into_iter()
                .chain(default_device)
                .chain(all_devices)
                .collect()
        });
        #[cfg(not(feature = "cpal"))]
        Self::new(|_| Vec::<tutti_audio_device::SilentDevice>::new())
    }

    /// Creates the connection of a graph with these outputs to the devices. Each search for one
    /// reads `config` again.
    pub(crate) fn connect(
        &self,
        renderer: Renderer<f32>,
        graph_outputs: Vec<GraphOutput>,
        config: &Arc<Mutex<ConnectionConfig>>,
    ) -> OutputConnection<f32> {
        (self.0)(renderer, graph_outputs, config)
    }
}

/// What a session plays on now, from [`Session::output_state`](crate::Session::output_state).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum OutputState {
    /// The session renders [offline](crate::SessionBuilder::offline), and plays on no device.
    Offline,
    /// The first device is being opened, or another one after the last was closed for it.
    ///
    /// The next device can begin with an older patch for one block, before the last one. That
    /// happens if the older one was on its way to the audio thread when the last one was made.
    Opening,
    /// A web page may not play before the user has clicked on it or pressed a key. The first frame
    /// is heard then.
    ///
    /// A change that has waited half a second for that ends as
    /// [`NotHeard`](crate::ChangeResult::NotHeard), so that an app may wait for it before it shows
    /// what to click on.
    ///
    /// It is also so for a moment whenever a page opens a device. The other systems never wait.
    #[non_exhaustive]
    WaitingForUser {
        /// The device that will play. If its sample rate is not the session's, the sound is
        /// converted.
        device: OpenDevice,
        /// Whether it plays in place of the one that [`ConnectionConfig::device`] chose.
        is_fallback: bool,
    },
    /// The session plays.
    #[non_exhaustive]
    Running {
        /// The device that plays. If its sample rate is not the session's, the sound is converted.
        device: OpenDevice,
        /// Whether it plays in place of the one that [`ConnectionConfig::device`] chose.
        is_fallback: bool,
    },
    /// Nothing is heard. The session goes on looking for a device, and then goes on from where it
    /// was.
    #[non_exhaustive]
    Lost {
        /// Why.
        error: ConnectionError,
    },
    /// Nothing is heard any more: the session is closed. Start another one.
    #[non_exhaustive]
    Ended {
        /// Why.
        error: ConnectionError,
    },
    /// Nothing is heard any more: the [`Driver`](crate::Driver) of the session was dropped.
    Closed,
}

/// Something that happened to a session, from [`Session::events`](crate::Session::events).
///
/// `Id` is what the app names its nodes with.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Event<Id = u32> {
    /// The browser holds the sound back until the user clicks on the page or presses a key. Show
    /// something to click on. After the click comes [`OutputRunning`](Self::OutputRunning), unless
    /// the device is lost or opened again before.
    ///
    /// It also comes for a moment whenever a page opens a device. The other systems never wait.
    #[non_exhaustive]
    OutputWaitingForUser {
        /// The device that will play. If its sample rate is not the session's, the sound is
        /// converted.
        device: OpenDevice,
        /// Whether it plays in place of the one that [`ConnectionConfig::device`] chose.
        is_fallback: bool,
    },
    /// The session plays on a device from now on: the first one, the next after a loss, or a better
    /// one.
    #[non_exhaustive]
    OutputRunning {
        /// The device that plays. If its sample rate is not the session's, the sound is converted.
        device: OpenDevice,
        /// Whether it plays in place of the one that [`ConnectionConfig::device`] chose.
        is_fallback: bool,
    },
    /// A better device did not open, such as the chosen one, so another one plays.
    #[non_exhaustive]
    OutputNotOpened {
        /// Its name, to show to a user.
        name: String,
        /// Its id, if it has one.
        id: Option<DeviceId>,
        /// Why it did not open.
        error: ConnectionError,
    },
    /// Nothing is heard. The session goes on looking for a device, and then goes on from where it
    /// was. This is reported again when the reason changes.
    #[non_exhaustive]
    OutputLost {
        /// Why.
        error: ConnectionError,
    },
    /// Nothing is heard any more: the session is closed. Start another one.
    #[non_exhaustive]
    OutputEnded {
        /// Why.
        error: ConnectionError,
    },
    /// The system reported something about the device, which plays on. For example, the sound moved
    /// to another device, or the audio thread got no priority.
    OutputNotice(DeviceError),
    /// The sound of a [`clip`](crate::clip()) could not be read. The clip is silent from there on,
    /// until [`ClipControls::retry`](crate::ClipControls::retry) succeeds.
    ///
    /// It says what was so when it was sent: a clip that a patch has replaced since may be fine,
    /// and [`fault`](crate::ClipControls::fault) of its controls says what is so now.
    #[non_exhaustive]
    ClipFailed {
        /// The node.
        clip: Id,
        /// Why.
        error: WorkError,
    },
    /// Another device records for an [`input`](crate::input) from now on, or none does.
    #[non_exhaustive]
    InputChanged {
        /// The node.
        input: Id,
        /// What [`InputControls::state`](crate::InputControls::state) returns now.
        state: InputState,
    },
    /// A better device for an [`input`](crate::input) did not open, so another one records.
    #[non_exhaustive]
    InputNotOpened {
        /// The node.
        input: Id,
        /// The name of the device, to show to a user.
        name: String,
        /// Its id, if it has one.
        id: Option<DeviceId>,
        /// Why it did not open.
        error: ConnectionError,
    },
    /// The system reported something about the device of an [`input`](crate::input), which records
    /// on.
    #[non_exhaustive]
    InputNotice {
        /// The node.
        input: Id,
        /// What it reported.
        error: DeviceError,
    },
}

/// What a session and its driver share about the output.
pub(crate) struct SessionOutput<Id> {
    pub(crate) event_sender: Arc<EventSender<Event<Id>>>,
    state: Mutex<OutputState>,
    /// What the app wants. The driver takes it over at its next poll.
    config: Mutex<ConnectionConfig>,
    /// Whether the app asked to open the device again.
    must_reopen: AtomicBool,
    /// The thread that runs the driver, if one does.
    driver_thread: OnceLock<Thread>,
}

impl<Id> SessionOutput<Id> {
    pub(crate) fn new(state: OutputState, config: ConnectionConfig) -> Self {
        Self {
            event_sender: Arc::new(EventSender::new()),
            state: Mutex::new(state),
            config: Mutex::new(config),
            must_reopen: AtomicBool::new(false),
            driver_thread: OnceLock::new(),
        }
    }

    pub(crate) fn state(&self) -> OutputState {
        self.state.lock().clone()
    }

    pub(crate) fn set_state(&self, state: OutputState) {
        *self.state.lock() = state;
    }

    pub(crate) fn config(&self) -> ConnectionConfig {
        self.config.lock().clone()
    }

    pub(crate) fn set_config(&self, config: ConnectionConfig) {
        *self.config.lock() = config;
        self.wake_driver();
    }

    pub(crate) fn reopen(&self) {
        self.must_reopen.store(true, Ordering::Release);
        self.wake_driver();
    }

    /// Returns whether the app asked to open the device again since the last call.
    pub(crate) fn take_reopen_request(&self) -> bool {
        self.must_reopen.swap(false, Ordering::AcqRel)
    }

    /// Makes the thread that runs the driver look at the session now.
    pub(crate) fn wake_driver(&self) {
        if let Some(thread) = self.driver_thread.get() {
            thread.unpark();
        }
    }

    pub(crate) fn set_driver_thread(&self, thread: Thread) {
        // A driver runs once, so there is no other thread.
        let _ = self.driver_thread.set(thread);
    }
}

impl<Id> fmt::Debug for SessionOutput<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.state().fmt(f)
    }
}
