//! Microphones and line inputs as nodes.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use tutti_audio_device::web_time::Instant;
use tutti_audio_device::{
    ConnectionConfig, ConnectionError, ConnectionEvent, DeviceId, InputClock, InputConnection,
    InputDevice, OpenDevice,
};
#[cfg(not(feature = "cpal"))]
use tutti_audio_device::{DeviceError, InputCallback, Reporter, Stream, StreamConfig};
use tutti_buffers::ChannelCount;
use tutti_graph::{
    ChannelMap, Declaration, Node, PrepareContext, PrepareError, Processor, Samples, Seconds,
};
#[cfg(not(feature = "cpal"))]
use tutti_graph::{Float, SampleRate};
use tutti_nodes_inlet::{FollowReadings, FollowingInlet, InletWriter};
use tutti_param::{Controls, ParamList};
use tutti_rt_panic::catch;
use tutti_timeline::tutti_units::Losses;

use crate::completion::while_finding_devices;
use crate::controls::AnyControls;
use crate::events::EventSender;
use crate::key::{Key, NodeId};
use crate::output::{Event, lock, sort_devices};
use crate::patch::{Patch, node};

/// Which device an [`input`] records from, and how.
///
/// It is plain data that an app can keep in its settings. With the `serde` feature it can be saved.
/// A field that is missing in a format with names, such as JSON, gets its default.
///
/// The default is the first channel of the default input of the system. If another one becomes the
/// default, the session records from that.
///
/// A device that does not have the session's sample rate is converted, unless
/// [`exact_sample_rate`](Self::exact_sample_rate) refuses it.
///
/// # Examples
///
/// The device that the user chose, in stereo:
///
/// ```
/// use tutti_session::{DeviceId, InputConfig};
///
/// # let id = DeviceId::new("alsa:hw:CARD=Audio,DEV=0");
/// let config = InputConfig::device(id).channels([0, 1]);
/// ```
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
#[non_exhaustive]
pub struct InputConfig {
    /// The device to record from, or `None` for the default one.
    pub device: Option<DeviceId>,
    /// Whether another device records while the chosen one is missing or does not open.
    pub has_fallback: bool,
    /// How many frames the device brings at once, at the sample rate of the session, or `None` for
    /// the session's largest block.
    pub buffer_size: Option<Samples>,
    /// The channels of the device to record, counted from 0, or `None` for the first one.
    pub channels: Option<Vec<u16>>,
    /// What to add to the delay that the device states.
    pub latency_offset: Seconds,
    /// Whether a device is refused that does not have the sample rate of the session.
    pub is_sample_rate_exact: bool,
}

impl InputConfig {
    /// Creates the configuration for the device with this id.
    ///
    /// While it is missing or does not open, the default one records, or else any other. The
    /// session changes to the chosen one when it is plugged in.
    ///
    /// The ids of the sound cards are those of `tutti_cpal::Device::inputs`.
    #[must_use]
    pub fn device(id: DeviceId) -> Self {
        Self {
            device: Some(id),
            ..Self::default()
        }
    }

    /// Records from no other device while the chosen one is missing or does not open.
    ///
    /// Without a chosen device this changes nothing.
    #[must_use]
    pub const fn without_fallback(mut self) -> Self {
        self.has_fallback = false;
        self
    }

    /// Sets how many frames the device brings at once, at the sample rate of the session. Fewer
    /// mean less delay, and more risk of dropouts.
    ///
    /// A device that refuses the size is opened with its own.
    #[must_use]
    pub const fn buffer_size(mut self, frames: Samples) -> Self {
        self.buffer_size = Some(frames);
        self
    }

    /// Sets which channels of the device are recorded, counted from 0.
    ///
    /// The node has as many: one is mono, two are stereo, and more are numbered channels. No
    /// channels count as the first one. A device that lacks one of them does not fit, so stereo
    /// does not open a microphone with one channel.
    #[must_use]
    pub fn channels(mut self, channels: impl IntoIterator<Item = u16>) -> Self {
        self.channels = Some(channels.into_iter().collect());
        self
    }

    /// Adds `offset` to the delay that the device states, which places a
    /// [recording](crate::Session::record). Use it when recordings come out late by the same time
    /// again and again.
    ///
    /// An offset that is not finite counts as none. If the delay is less than zero with it, or more
    /// than a second, recordings are not moved at all.
    #[must_use]
    pub const fn latency_offset(mut self, offset: Seconds) -> Self {
        self.latency_offset = offset;
        self
    }

    /// Refuses a device that does not have the sample rate of the session, instead of converting
    /// what it records.
    #[must_use]
    pub const fn exact_sample_rate(mut self) -> Self {
        self.is_sample_rate_exact = true;
        self
    }

    /// Removes an offset that is infinite or not a number. NaN differs from itself, and so would
    /// open the device again with each patch.
    const fn without_invalid_offset(mut self) -> Self {
        if !self.latency_offset.get().is_finite() {
            self.latency_offset = Seconds::new(0.0);
        }
        self
    }

    fn device_channels(&self) -> Vec<u16> {
        let channels = self
            .channels
            .clone()
            .filter(|channels| !channels.is_empty());
        channels.unwrap_or_else(|| vec![0])
    }

    fn node_channels(&self) -> ChannelMap {
        let count = self.device_channels().len();
        match count {
            1 => ChannelMap::MONO,
            2 => ChannelMap::STEREO,
            _ => ChannelMap::Discrete(ChannelCount::try_from(count).unwrap_or(ChannelCount::MONO)),
        }
    }

    fn to_connection_config(&self, max_block: Samples) -> ConnectionConfig {
        let mut config = ConnectionConfig::new()
            .buffer_size(self.buffer_size.unwrap_or(max_block))
            .channels(self.device_channels())
            .latency_offset(self.latency_offset);
        if self.is_sample_rate_exact {
            config = config.exact_sample_rate();
        }
        config
    }
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            device: None,
            has_fallback: true,
            buffer_size: None,
            channels: None,
            latency_offset: Seconds::new(0.0),
            is_sample_rate_exact: false,
        }
    }
}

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
/// use tutti_session::{InputConfig, InputControls, Key, Session, Speakers, input, wire};
///
/// const MICROPHONE: Key<InputControls> = Key::new(1);
///
/// let session = Session::start()?;
/// session.patch((
///     input(MICROPHONE, InputConfig::default()),
///     wire(MICROPHONE, Speakers),
/// ))?;
/// let recording = session.record(MICROPHONE, ..)?;
/// # }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn input<Id: NodeId>(key: Key<InputControls, Id>, config: InputConfig) -> Patch<Id> {
    node(key, config.without_invalid_offset(), |config| {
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
    config: InputConfig,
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
        lock(&self.0).state.clone()
    }

    /// Returns how many frames of the node were silent because the device had not brought them.
    ///
    /// It counts from the first sound of the node on, and only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let readings = lock(&self.0).readings.clone();
        readings.map_or(Losses::lost(0), |readings| readings.losses())
    }

    pub(crate) fn clock(&self) -> Option<InputClock> {
        lock(&self.0).clock.clone()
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
        /// Whether it records in place of the one that [`InputConfig::device`] chose.
        is_fallback: bool,
    },
    /// The node is silent. The session goes on looking for a device.
    #[non_exhaustive]
    Lost {
        /// Why.
        error: ConnectionError,
    },
    /// The node stays silent. Another [`InputConfig`] in a patch, or another node, opens a device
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
            let mut parts = lock(&self.controls.0);
            let max_block = cx.config().max_block().samples();
            let buffer_size = parts.config.buffer_size.unwrap_or(max_block);
            // Twice what each side should move at once, for devices with larger buffers.
            // No device has a second in a buffer, but saved settings can say anything.
            let second = cx.config().sample_rate().get() as usize;
            let target = Samples::new(2 * (buffer_size.get().min(second) + max_block.get()));
            let capacity = Samples::new(4 * target.get());
            let (inlet, writer, readings) = FollowingInlet::new(
                parts.config.node_channels(),
                capacity,
                cx.config().sample_rate(),
                target,
            );
            parts.writer = Some(writer);
            parts.readings = Some(readings);
            inlet
        });
        inlet.prepare(cx)
    }
}

type ConnectInput =
    dyn Fn(InletWriter<f32>, ConnectionConfig, InputConfig) -> InputConnection<f32> + Send + Sync;

/// The devices that inputs can record from.
#[derive(Clone)]
pub(crate) struct InputDevices(Arc<ConnectInput>);

impl InputDevices {
    /// `find_devices` gets the chosen device, and returns the default one first.
    pub(crate) fn new<D: InputDevice + 'static>(
        find_devices: impl Fn(Option<&DeviceId>) -> Vec<D> + Send + Sync + 'static,
    ) -> Self {
        let find_devices = Arc::new(find_devices);
        Self(Arc::new(move |writer, connection_config, config| {
            let find_devices = Arc::clone(&find_devices);
            InputConnection::new(writer, connection_config, move || {
                let chosen = config.device.as_ref();
                // A panic is reported by its message, and the search goes on.
                let found = catch(|| while_finding_devices(|| find_devices(chosen)));
                sort_devices(
                    found.unwrap_or_default(),
                    chosen,
                    config.has_fallback,
                    InputDevice::input_id,
                )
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
    config: InputConfig,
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
            let mut parts = lock(&controls.0);
            let Some(writer) = parts.writer.take() else {
                continue;
            };
            let config = parts.config.clone();
            let connection_config = config.to_connection_config(self.max_block);
            let connection = (self.devices.0)(writer, connection_config, config.clone());
            parts.clock = Some(connection.clock());
            drop(parts);
            let open = OpenInput {
                controls,
                config,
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
                ConnectionEvent::Running => {
                    let Some(device) = self.connection.device().cloned() else {
                        continue;
                    };
                    let chosen = &self.config.device;
                    InputState::Running {
                        is_fallback: chosen.is_some() && *chosen != device.id,
                        device,
                    }
                }
                ConnectionEvent::Lost(error) => InputState::Lost { error },
                ConnectionEvent::Ended(error) => InputState::Ended { error },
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
            lock(&self.controls.0).state = state.clone();
            event_sender.send(&Event::InputChanged { input, state });
        }
        next_poll
    }
}
