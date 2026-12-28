//! Microphones and line inputs as nodes.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use tutti_audio_device::web_time::Instant;
use tutti_audio_device::{
    ConnectionConfig, ConnectionEvent, ConnectionState, DeviceId, InputClock, InputConnection,
    InputDevice, ListedDevice,
};
#[cfg(not(feature = "cpal"))]
use tutti_audio_device::{DeviceError, InputCallback, Reporter, Stream, StreamConfig};
use tutti_graph::{
    Declaration, Node, PrepareContext, PrepareError, Processor, RenderMode, Samples,
};
#[cfg(not(feature = "cpal"))]
use tutti_graph::{Float, SampleRate};
use tutti_nodes_inlet::{FollowReadings, FollowingInlet, InletWriter};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::Losses;

use crate::completion::while_finding_devices;
use crate::controls::AnyControls;
use crate::events::{Event, EventSender};
use crate::key::{Key, NodeId};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::sample::{SessionSample, value_for_sample_type};
use crate::transport::SessionTransport;

/// Creates a node that plays what a microphone or a line input records.
///
/// It is heard only if a [`wire`](crate::wire) leads it to the [`Speakers`](crate::Speakers). From
/// a loudspeaker into the microphone it can feed back, so that is for headphones.
/// [`Session::record`](crate::Session::record) records it without a wire.
///
/// The session opens the device while the node is in the patch, and closes it when the node is
/// taken out. If the device is unplugged, the node is silent until there is another one.
/// [`InputControls::state`] says which one records.
///
/// A patch with another `config` hands it to the connection, which opens a device again if it has
/// to, and the node stays. One with other [`channels`](ConnectionConfig::channels) or another
/// [`buffer_size`](ConnectionConfig::buffer_size) makes a new node. A patch with an equal `config`
/// does nothing to the device: [`InputControls::reopen`] tries again.
///
/// # The config
///
/// The default is the first channel of the default input of the system. If another one becomes the
/// default, the node records from that. Without [`device`](ConnectionConfig::device)'s choice
/// being there, another one records, unless the config is
/// [`without_fallback`](ConnectionConfig::without_fallback). The ids of the sound cards are those
/// of `tutti_cpal::Device::inputs`.
///
/// The node has as many channels as [`channels`](ConnectionConfig::channels) chooses: one is mono,
/// two are stereo, and more are numbered channels. A device that lacks one of them does not fit,
/// so stereo does not open a microphone with one channel. A device that does not have the
/// session's sample rate is converted, unless
/// [`exact_sample_rate`](ConnectionConfig::exact_sample_rate) refuses it.
///
/// A [latency offset](ConnectionConfig::latency_offset) is added to the delay that the device
/// states, which places a [recording](crate::Session::record). Use it when recordings come out
/// late by the same time again and again. If the delay is less than zero with it, or more than a
/// second, recordings are not moved at all.
///
/// The sound comes later than it was made: by the delay of the device, and by what the node keeps
/// so that it does not run out, which is 2 of the device's buffers and 2 of the session's largest
/// blocks. With the defaults at 48 kHz that is 43 ms.
///
/// An [offline](crate::SessionBuilder::offline) session opens no device, and the node is silent.
///
/// # Examples
///
/// Hearing the microphone and recording it:
///
/// ```no_run
/// # #[cfg(feature = "cpal")] {
/// use tutti_session::{ConnectionConfig, InputControls, Key, Session, Speakers, input, wire};
///
/// const MICROPHONE: Key<InputControls> = Key::new(1);
///
/// let session = Session::start()?;
/// session.patch((
///     input(MICROPHONE, ConnectionConfig::new()),
///     wire(MICROPHONE, Speakers),
/// ))?;
/// let recording = session.record(MICROPHONE, ..)?;
/// # }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn input<Id: NodeId, F: SessionSample>(
    key: Key<InputControls, Id>,
    config: ConnectionConfig,
) -> Patch<Id, F> {
    Patch::with_node(key.id().clone(), InputSettings(config), plan_node::<F>)
}

#[derive(PartialEq)]
struct InputSettings(ConnectionConfig);

/// Keeps the running node if its inlet suits the new config, which only its connection has to know
/// then.
fn plan_node<F: SessionSample>(
    InputSettings(config): &InputSettings,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode<F>, PlanError> {
    let running = running.and_then(RunningNode::downcast::<InputSettings, InputControls>);
    if let Some((InputSettings(old), controls)) = running
        && (chosen_channels(old), old.buffer_size) == (chosen_channels(config), config.buffer_size)
        // A connection that ended takes no other config.
        && !matches!(controls.state(), Some(ConnectionState::Ended(_)))
    {
        let (controls, config) = (controls.clone(), config.clone());
        return Ok(PlannedNode::Kept(Box::new(move || {
            controls.0.lock().config = config;
            true
        })));
    }
    let controls = InputControls(Arc::new(Mutex::new(InputParts {
        config: config.clone(),
        state: None,
        transport: Arc::clone(&context.transport),
        devices: Vec::new(),
        must_reopen: false,
        dropped_frames: 0,
        writer: None,
        readings: None,
        clock: None,
    })));
    let node = InputNode::<F> {
        controls: controls.clone(),
        inlet: None,
    };
    Ok(PlannedNode::New(BuiltNode::new(node, controls)))
}

/// Returns the channels that `config` chooses, if it chooses any.
fn chosen_channels(config: &ConnectionConfig) -> Option<&[u16]> {
    config.channels.as_deref().filter(|list| !list.is_empty())
}

/// The controls of an [`input`]. It has no parameters, and says how the device is.
#[derive(Clone)]
pub struct InputControls(Arc<Mutex<InputParts>>);

struct InputParts {
    config: ConnectionConfig,
    /// `None` while there is no connection.
    state: Option<ConnectionState>,
    /// Says whether the session is closed.
    transport: Arc<SessionTransport>,
    /// What the last search of the connection found.
    devices: Vec<ListedDevice>,
    /// Whether the app asked to open the device again.
    must_reopen: bool,
    /// The frames that the devices brought and the node had no room for.
    dropped_frames: u64,
    /// Where the device puts its sound, until the driver takes it.
    writer: Option<Box<dyn Any + Send>>,
    readings: Option<FollowReadings>,
    /// Tells when the sound of the node was recorded, once the driver opens devices for it.
    clock: Option<InputClock>,
}

impl InputControls {
    /// Returns where the connection of the node is: which device records, or why none does.
    ///
    /// It is `None` if there is no connection: the session is
    /// [offline](crate::SessionBuilder::offline) or closed, or the node was taken out of the patch.
    #[must_use]
    pub fn state(&self) -> Option<ConnectionState> {
        let parts = self.0.lock();
        let (state, transport) = (parts.state.clone(), Arc::clone(&parts.transport));
        drop(parts);
        // A closed session has no driver that would open a device, or say that it closed one.
        state.filter(|state| matches!(state, ConnectionState::Ended(_)) || !transport.is_closed())
    }

    /// Returns which device the node is to record from, and how, as the last patch said.
    #[must_use]
    pub fn config(&self) -> ConnectionConfig {
        self.0.lock().config.clone()
    }

    /// Returns the devices that there were at the last search, to choose one of by its
    /// [id](ListedDevice::id). All of them, also those that the config leaves out.
    ///
    /// It is empty while there is no connection, and until the first search is done.
    /// [`ConnectionEvent::DevicesChanged`](tutti_audio_device::ConnectionEvent::DevicesChanged)
    /// tells when it changes after that.
    #[must_use]
    pub fn devices(&self) -> Vec<ListedDevice> {
        self.0.lock().devices.clone()
    }

    /// Closes the device and opens the best one again, also one that did not open before. Call it
    /// when the user asks to try again.
    ///
    /// The call does not wait. It does nothing while there is no connection, or once it has ended.
    pub fn reopen(&self) {
        let mut parts = self.0.lock();
        parts.must_reopen = parts.state.is_some();
    }

    /// Returns how many frames were lost: those of the node that were silent because the device
    /// had not brought them, counted from the first sound of the node on, and those that the
    /// device brought and the node had no room for, such as while the session has no sound card.
    ///
    /// It only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let parts = self.0.lock();
        let (readings, dropped_frames) = (parts.readings.clone(), parts.dropped_frames);
        drop(parts);
        let silent = readings.map_or(Samples::ZERO, |readings| readings.losses());
        Losses::lost((silent.get() as u64).saturating_add(dropped_frames))
    }

    pub(crate) fn clock(&self) -> Option<InputClock> {
        self.0.lock().clock.clone()
    }

    fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Controls for InputControls {
    fn list(&self, _: &mut ParamList) {}
}

impl fmt::Debug for InputControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputControls")
            .field("state", &self.state())
            .field("losses", &self.losses())
            .finish()
    }
}

/// Returns the controls of an input, or `None` if `controls` are of another node.
pub(crate) fn find_input_controls(controls: &dyn AnyControls) -> Option<InputControls> {
    let controls: &dyn Any = controls;
    controls.downcast_ref().cloned()
}

/// Makes its inlet when it is prepared, as it does not know the sample rate before.
struct InputNode<F: SessionSample> {
    controls: InputControls,
    inlet: Option<FollowingInlet<F>>,
}

impl<F: SessionSample> Node<F> for InputNode<F> {
    fn prepare(
        &mut self,
        cx: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<F>>), PrepareError> {
        let inlet = self.inlet.get_or_insert_with(|| {
            let mut parts = self.controls.0.lock();
            let max_block = cx.config().max_block().samples();
            let made = parts
                .config
                .input_inlet::<F>(max_block, cx.config().sample_rate());
            parts.writer = Some(Box::new(made.writer));
            if cx.config().mode() != RenderMode::Offline {
                parts.state = Some(ConnectionState::Opening);
            }
            parts.readings = Some(made.readings);
            made.inlet
        });
        inlet.prepare(cx)
    }
}

type ConnectInput<F> =
    dyn Fn(InletWriter<F>, Samples, ConnectionConfig) -> InputConnection<F> + Send + Sync;

/// The devices that the inputs of a session record from, with the system's as a case of their own
/// for the same reason as for the outputs.
#[derive(Clone)]
pub(crate) enum InputDevices {
    /// The devices of the system, which are none without the `cpal` feature.
    System,
    /// The devices of the app, with its function kept for both sample types.
    OfApp {
        for_f32: Arc<ConnectInput<f32>>,
        for_f64: Arc<ConnectInput<f64>>,
    },
}

fn input_connector<F: SessionSample, D: InputDevice + 'static>(
    find_devices: Arc<impl Fn(Option<&DeviceId>) -> Vec<D> + Send + Sync + 'static>,
) -> Arc<ConnectInput<F>> {
    Arc::new(move |writer, max_block, connection_config| {
        let find_devices = Arc::clone(&find_devices);
        InputConnection::new(writer, max_block, connection_config, move |chosen| {
            while_finding_devices(|| find_devices(chosen))
        })
    })
}

impl InputDevices {
    /// `find_devices` gets the chosen device, and returns the default one first.
    pub(crate) fn new<D: InputDevice + 'static>(
        find_devices: impl Fn(Option<&DeviceId>) -> Vec<D> + Send + Sync + 'static,
    ) -> Self {
        let find_devices = Arc::new(find_devices);
        Self::OfApp {
            for_f32: input_connector(Arc::clone(&find_devices)),
            for_f64: input_connector(find_devices),
        }
    }

    /// Returns what connects the inlet of a node to one of these devices.
    fn connector<F: SessionSample>(&self) -> Arc<ConnectInput<F>> {
        match self {
            Self::System => input_connector(Arc::new(system_inputs)),
            Self::OfApp { for_f32, for_f64 } => Arc::clone(value_for_sample_type(for_f32, for_f64)),
        }
    }
}

/// Returns the sound cards of the system, `chosen` or else the default one first.
#[cfg(feature = "cpal")]
fn system_inputs(chosen: Option<&DeviceId>) -> Vec<tutti_cpal::Device> {
    // As for the outputs: the chosen one comes from the list if it is there.
    let chosen_device = chosen.and_then(tutti_cpal::Device::input);
    let default_device = tutti_cpal::Device::default_input();
    let all_devices = tutti_cpal::Device::inputs().unwrap_or_default();
    chosen_device
        .into_iter()
        .chain(default_device)
        .chain(all_devices)
        .collect()
}

/// Returns no device: the system's sound cards come with the `cpal` feature.
#[cfg(not(feature = "cpal"))]
fn system_inputs(_: Option<&DeviceId>) -> Vec<NoDevice> {
    Vec::new()
}

/// The input of a session without the sound cards of the system. There is none.
#[cfg(not(feature = "cpal"))]
enum NoDevice {}

#[cfg(not(feature = "cpal"))]
impl fmt::Display for NoDevice {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {}
    }
}

#[cfg(not(feature = "cpal"))]
impl InputDevice for NoDevice {
    fn input_config(&self, _: Option<SampleRate>) -> Result<StreamConfig, DeviceError> {
        match *self {}
    }

    fn open_input<F: Float>(
        &self,
        _: StreamConfig,
        _: InputCallback<F>,
        _: Reporter,
    ) -> Result<Box<dyn Stream>, DeviceError> {
        match *self {}
    }
}

/// Keeps the devices of the inputs open that are in the patch.
pub(crate) struct InputConnections<Id, F: SessionSample> {
    devices: InputDevices,
    max_block: Samples,
    connections: BTreeMap<Id, OpenInput<F>>,
}

struct OpenInput<F: SessionSample> {
    controls: InputControls,
    connection: InputConnection<F>,
    /// What the connection was last told.
    config: ConnectionConfig,
    /// What the devices before the open one had no room for. A device counts from zero.
    earlier_dropped_frames: u64,
    /// The same of the open one, as it was last read.
    open_dropped_frames: u64,
    has_ended: bool,
}

impl<F: SessionSample> Drop for OpenInput<F> {
    /// The node is gone, or the session is closed. Why the connection ended stays to be read.
    fn drop(&mut self) {
        let mut parts = self.controls.0.lock();
        parts.devices.clear();
        parts.must_reopen = false;
        if !matches!(parts.state, Some(ConnectionState::Ended(_))) {
            parts.state = None;
        }
    }
}

impl<Id: NodeId, F: SessionSample> InputConnections<Id, F> {
    pub(crate) const fn new(devices: InputDevices, max_block: Samples) -> Self {
        Self {
            devices,
            max_block,
            connections: BTreeMap::new(),
        }
    }

    /// Closes all devices.
    pub(crate) fn close(&mut self) {
        self.connections.clear();
    }

    /// Opens and closes devices, so that there is one for each of `inputs`. Returns when to call it
    /// again, or `None` if there is no input.
    pub(crate) fn poll(
        &mut self,
        inputs: Vec<(Id, InputControls)>,
        now: Instant,
        event_sender: &EventSender<Event<Id>>,
    ) -> Option<Instant> {
        // The old ones are closed first, as some devices can be opened only once.
        self.connections.retain(|id, open| {
            let mut inputs = inputs.iter();
            inputs.any(|(input, controls)| input == id && controls.is_same(&open.controls))
        });
        for (id, controls) in inputs {
            let mut parts = controls.0.lock();
            let Some(writer) = parts.writer.take() else {
                continue;
            };
            let writer = writer.downcast::<InletWriter<F>>();
            let writer = *writer.expect("the node is of this session");
            let config = parts.config.clone();
            let connection =
                (self.devices.connector::<F>())(writer, self.max_block, config.clone());
            parts.clock = Some(connection.clock());
            drop(parts);
            let open = OpenInput {
                controls,
                connection,
                config,
                earlier_dropped_frames: 0,
                open_dropped_frames: 0,
                has_ended: false,
            };
            self.connections.insert(id, open);
        }
        let polls = self.connections.iter_mut();
        polls
            .filter_map(|(id, open)| open.poll(id, now, event_sender))
            .min()
    }
}

impl<F: SessionSample> OpenInput<F> {
    fn poll<Id: NodeId>(
        &mut self,
        id: &Id,
        now: Instant,
        event_sender: &EventSender<Event<Id>>,
    ) -> Option<Instant> {
        if self.has_ended {
            return None;
        }
        let mut parts = self.controls.0.lock();
        let config = (parts.config != self.config).then(|| parts.config.clone());
        let must_reopen = std::mem::take(&mut parts.must_reopen);
        // Opening a device can take seconds, in which the app reads the controls.
        drop(parts);
        if let Some(config) = config {
            self.config.clone_from(&config);
            self.connection.set_config(config, now);
        }
        if must_reopen {
            self.connection.reopen(now);
        }
        let next_poll = self.connection.poll(now);
        self.has_ended = next_poll.is_none();
        // Who reads an event reads a list and a state that are no older.
        let mut parts = self.controls.0.lock();
        if parts.devices != self.connection.devices() {
            parts.devices = self.connection.devices().to_vec();
        }
        drop(parts);
        while let Some(event) = self.connection.next_event() {
            if matches!(event, ConnectionEvent::Opened(_)) {
                self.earlier_dropped_frames = self
                    .earlier_dropped_frames
                    .saturating_add(self.open_dropped_frames);
                self.open_dropped_frames = 0;
            }
            self.controls.0.lock().state = Some(self.connection.state());
            let id = id.clone();
            event_sender.send(&Event::Input { id, event });
        }
        // Some states come without an event, and the counts have none.
        let status = self.connection.clock().status();
        if let Some(status) = status {
            self.open_dropped_frames = status.dropped_frames;
        }
        let mut parts = self.controls.0.lock();
        parts.state = Some(self.connection.state());
        parts.dropped_frames = self
            .earlier_dropped_frames
            .saturating_add(self.open_dropped_frames);
        drop(parts);
        next_poll
    }
}
