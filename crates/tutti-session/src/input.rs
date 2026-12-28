//! Microphones and line inputs as nodes.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use tutti_audio_device::web_time::Instant;
use tutti_audio_device::{
    ConnectionConfig, ConnectionError, ConnectionEvent, DeviceId, InputClock, InputConnection,
    InputDevice, OpenDevice,
};
#[cfg(not(feature = "cpal"))]
use tutti_audio_device::{DeviceError, InputCallback, Reporter, Stream, StreamConfig};
use tutti_graph::{Declaration, Node, PrepareContext, PrepareError, Processor, Samples};
#[cfg(not(feature = "cpal"))]
use tutti_graph::{Float, SampleRate};
use tutti_nodes_inlet::{FollowReadings, FollowingInlet, InletWriter};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_timeline::tutti_units::Losses;

use crate::completion::while_finding_devices;
use crate::controls::AnyControls;
use crate::events::EventSender;
use crate::key::{Key, NodeId};
use crate::output::Event;
use crate::patch::{Patch, node};

/// Creates a node that plays what a microphone or a line input records.
///
/// It is heard only if a [`wire`](crate::wire) leads it to the [`Speakers`](crate::Speakers). From
/// a loudspeaker into the microphone it can feed back, so that is for headphones.
/// [`Session::record`](crate::Session::record) records it without a wire.
///
/// The session opens the device while the node is in the patch, and closes it when the node is
/// taken out. If the device is unplugged, the node is silent until there is another one.
/// [`InputControls::state`] says which one records. Another `config` closes the device and opens it
/// again.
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
pub fn input<Id: NodeId>(key: Key<InputControls, Id>, config: ConnectionConfig) -> Patch<Id> {
    node(key, config, |config| {
        let controls = InputControls(Arc::new(Mutex::new(InputParts {
            config: config.clone(),
            state: InputState::Opening,
            writer: None,
            readings: None,
            clock: None,
        })));
        let node = InputNode {
            controls: controls.clone(),
            inlet: None,
        };
        (node, controls)
    })
}

/// The controls of an [`input`]. It has no parameters, and says how the device is.
#[derive(Clone)]
pub struct InputControls(Arc<Mutex<InputParts>>);

struct InputParts {
    config: ConnectionConfig,
    state: InputState,
    /// Where the device puts its sound, until the driver takes it.
    writer: Option<InletWriter<f32>>,
    readings: Option<FollowReadings>,
    /// Tells when the sound of the node was recorded, once the driver opens devices for it.
    clock: Option<InputClock>,
}

impl InputControls {
    /// Returns which device the node records from now.
    #[must_use]
    pub fn state(&self) -> InputState {
        self.0.lock().state.clone()
    }

    /// Returns how many frames of the node were silent because the device had not brought them.
    ///
    /// It counts from the first sound of the node on, and only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let readings = self.0.lock().readings.clone();
        let lost = readings.map_or(Samples::ZERO, |readings| readings.losses());
        Losses::lost(lost.get() as u64)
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

/// Which device an [`input`] records from, from [`InputControls::state`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
#[expect(
    clippy::large_enum_variant,
    reason = "there is one for each input, and a box would be in the way of matching"
)]
pub enum InputState {
    /// The first device is being opened, or the session is offline and opens none.
    Opening,
    /// A device records.
    #[non_exhaustive]
    Running {
        /// The device.
        device: OpenDevice,
        /// Whether it records in place of the one that [`ConnectionConfig::device`] chose.
        is_fallback: bool,
    },
    /// The node is silent. The session goes on looking for a device.
    #[non_exhaustive]
    Lost {
        /// Why.
        error: ConnectionError,
    },
    /// The node stays silent. Another [`ConnectionConfig`] in a patch, or another node, opens a device
    /// again.
    #[non_exhaustive]
    Ended {
        /// Why.
        error: ConnectionError,
    },
}

/// Makes its inlet when it is prepared, as it does not know the sample rate before.
struct InputNode {
    controls: InputControls,
    inlet: Option<FollowingInlet<f32>>,
}

impl Node<f32> for InputNode {
    fn prepare(
        &mut self,
        cx: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
        let inlet = self.inlet.get_or_insert_with(|| {
            let mut parts = self.controls.0.lock();
            let max_block = cx.config().max_block().samples();
            let made = parts
                .config
                .input_inlet(max_block, cx.config().sample_rate());
            parts.writer = Some(made.writer);
            parts.readings = Some(made.readings);
            made.inlet
        });
        inlet.prepare(cx)
    }
}

type ConnectInput =
    dyn Fn(InletWriter<f32>, Samples, ConnectionConfig) -> InputConnection<f32> + Send + Sync;

/// The devices that inputs can record from.
#[derive(Clone)]
pub(crate) struct InputDevices(Arc<ConnectInput>);

impl InputDevices {
    /// `find_devices` gets the chosen device, and returns the default one first.
    pub(crate) fn new<D: InputDevice + 'static>(
        find_devices: impl Fn(Option<&DeviceId>) -> Vec<D> + Send + Sync + 'static,
    ) -> Self {
        let find_devices = Arc::new(find_devices);
        Self(Arc::new(move |writer, max_block, connection_config| {
            let find_devices = Arc::clone(&find_devices);
            InputConnection::new(writer, max_block, connection_config, move |chosen| {
                while_finding_devices(|| find_devices(chosen))
            })
        }))
    }

    /// The sound cards of the system, or no device without the feature `cpal`.
    pub(crate) fn system() -> Self {
        #[cfg(feature = "cpal")]
        return Self::new(|chosen| {
            // As for the outputs: the chosen one comes from the list if it is there.
            let chosen_device = chosen.and_then(tutti_cpal::Device::input);
            let default_device = tutti_cpal::Device::default_input();
            let all_devices = tutti_cpal::Device::inputs().unwrap_or_default();
            chosen_device
                .into_iter()
                .chain(default_device)
                .chain(all_devices)
                .collect()
        });
        #[cfg(not(feature = "cpal"))]
        Self::new(|_| Vec::<NoDevice>::new())
    }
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
pub(crate) struct InputConnections<Id> {
    devices: InputDevices,
    max_block: Samples,
    connections: BTreeMap<Id, OpenInput>,
}

struct OpenInput {
    controls: InputControls,
    connection: InputConnection<f32>,
    has_ended: bool,
}

impl<Id: NodeId> InputConnections<Id> {
    pub(crate) const fn new(devices: InputDevices, max_block: Samples) -> Self {
        Self {
            devices,
            max_block,
            connections: BTreeMap::new(),
        }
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
            let config = parts.config.clone();
            let connection = (self.devices.0)(writer, self.max_block, config);
            parts.clock = Some(connection.clock());
            drop(parts);
            let open = OpenInput {
                controls,
                connection,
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

impl OpenInput {
    fn poll<Id: NodeId>(
        &mut self,
        id: &Id,
        now: Instant,
        event_sender: &EventSender<Event<Id>>,
    ) -> Option<Instant> {
        if self.has_ended {
            return None;
        }
        let next_poll = self.connection.poll(now);
        self.has_ended = next_poll.is_none();
        while let Some(event) = self.connection.next_event() {
            let input = id.clone();
            let state = match event {
                ConnectionEvent::Running | ConnectionEvent::WaitingForUser(_) => {
                    let Some(device) = self.connection.device().cloned() else {
                        continue;
                    };
                    InputState::Running {
                        is_fallback: device.is_fallback,
                        device,
                    }
                }
                ConnectionEvent::Lost { error, .. } => InputState::Lost { error },
                ConnectionEvent::Ended { error, .. } => InputState::Ended { error },
                ConnectionEvent::NotOpened { name, id, error } => {
                    event_sender.send(&Event::InputNotOpened {
                        input,
                        name,
                        id,
                        error,
                    });
                    continue;
                }
                ConnectionEvent::Notice(error) => {
                    event_sender.send(&Event::InputNotice { input, error });
                    continue;
                }
                _ => continue,
            };
            self.controls.0.lock().state = state.clone();
            event_sender.send(&Event::InputChanged { input, state });
        }
        next_poll
    }
}
