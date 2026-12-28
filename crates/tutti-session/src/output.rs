//! Which device a session plays on, and how that goes.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;

use tutti_audio_device::{
    ConnectionConfig, ConnectionState, DeviceId, GraphOutput, ListedDevice, OutputConnection,
    OutputDevice,
};
use tutti_graph::Renderer;
use tutti_rt_lock::Mutex;

use crate::completion::while_finding_devices;
use crate::events::{Event, EventSender};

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

/// What a session and its driver share about the output.
pub(crate) struct SessionOutput<Id> {
    pub(crate) event_sender: Arc<EventSender<Event<Id>>>,
    /// `None` while there is no connection.
    state: Mutex<Option<ConnectionState>>,
    /// What the last search of the connection found.
    devices: Mutex<Vec<ListedDevice>>,
    /// What the app wants. The driver takes it over at its next poll.
    config: Mutex<ConnectionConfig>,
    /// Whether the app asked to open the device again.
    must_reopen: AtomicBool,
    /// The thread that runs the driver, if one does.
    driver_thread: OnceLock<Thread>,
}

impl<Id> SessionOutput<Id> {
    pub(crate) fn new(state: Option<ConnectionState>, config: ConnectionConfig) -> Self {
        Self {
            event_sender: Arc::new(EventSender::new()),
            state: Mutex::new(state),
            devices: Mutex::new(Vec::new()),
            config: Mutex::new(config),
            must_reopen: AtomicBool::new(false),
            driver_thread: OnceLock::new(),
        }
    }

    pub(crate) fn state(&self) -> Option<ConnectionState> {
        self.state.lock().clone()
    }

    pub(crate) fn set_state(&self, state: Option<ConnectionState>) {
        *self.state.lock() = state;
    }

    pub(crate) fn devices(&self) -> Vec<ListedDevice> {
        self.devices.lock().clone()
    }

    pub(crate) fn set_devices(&self, devices: &[ListedDevice]) {
        let mut listed = self.devices.lock();
        if *listed != devices {
            *listed = devices.to_vec();
        }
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
