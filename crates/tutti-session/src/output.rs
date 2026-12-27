//! Which device a session plays on, and how that goes.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;

use tutti_audio_device::{
    ConnectionConfig, ConnectionError, DeviceError, DeviceId, GraphOutput, OpenDevice,
    OutputConnection, OutputDevice,
};
use tutti_graph::{Renderer, Samples, Seconds};
use tutti_rt_lock::Mutex;
use tutti_rt_panic::catch;

use crate::completion::while_finding_devices;
use crate::events::EventSender;
use crate::input::InputState;
use crate::streaming::StreamError;

/// Which device a session plays on, and how, for
/// [`SessionBuilder::output`](crate::SessionBuilder::output) and
/// [`Session::set_output`](crate::Session::set_output).
///
/// It is plain data that an app can keep in its settings. With the `serde` feature it can be saved.
/// A field that is missing in a format with names, such as JSON, gets its default.
///
/// The default is the default output of the system. If another one becomes the default while the
/// session plays, the sound moves there.
///
/// A device plays at the session's sample rate if it can. If it cannot, it plays at its own rate
/// and the sound is converted. That takes a little work, delays it by about 130 frames of the lower
/// rate (3 ms at 44.1 kHz, 16 ms at 8 kHz), and removes what is above half of that rate or close to
/// it. [`exact_sample_rate`](Self::exact_sample_rate) refuses such a device instead.
///
/// # Examples
///
/// The device that the user chose, on its outputs 3 and 4:
///
/// ```
/// use tutti_session::OutputConfig;
/// use tutti_session::tutti_audio_device::DeviceId;
/// use tutti_session::tutti_graph::Samples;
///
/// # let id = DeviceId::new("alsa:hw:CARD=Audio,DEV=0");
/// let config = OutputConfig::device(id)
///     .channels([2, 3])
///     .buffer_size(Samples::new(256));
/// ```
///
/// Only this device, at the sample rate of the session, or else silence:
///
/// ```
/// use tutti_session::{DeviceId, OutputConfig};
///
/// # let id = DeviceId::new("alsa:hw:CARD=Audio,DEV=0");
/// let config = OutputConfig::device(id)
///     .without_fallback()
///     .exact_sample_rate();
/// ```
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
#[non_exhaustive]
pub struct OutputConfig {
    /// The device to play on, or `None` for the default one.
    pub device: Option<DeviceId>,
    /// Whether another device plays while the chosen one is missing or does not open.
    pub has_fallback: bool,
    /// How many frames the device asks for at once, at the sample rate of the session, or `None`
    /// for the session's largest block.
    pub buffer_size: Option<Samples>,
    /// The channels of the device that play, counted from 0, or `None` to find each speaker by its
    /// name.
    pub channels: Option<Vec<u16>>,
    /// What to add to the delay that the device states.
    pub latency_offset: Seconds,
    /// Whether a device is refused that does not have the sample rate of the session.
    pub is_sample_rate_exact: bool,
}

impl OutputConfig {
    /// Creates the configuration for the device with this id.
    ///
    /// While it is missing or does not open, the default one plays, or else any other. The sound
    /// moves to the chosen one when it is plugged in.
    ///
    /// The ids of the sound cards are those of `tutti_cpal::Device::outputs`.
    #[must_use]
    pub fn device(id: DeviceId) -> Self {
        Self {
            device: Some(id),
            ..Self::default()
        }
    }

    /// Plays on no other device while the chosen one is missing or does not open.
    ///
    /// Without a chosen device this changes nothing.
    #[must_use]
    pub const fn without_fallback(mut self) -> Self {
        self.has_fallback = false;
        self
    }

    /// Sets how many frames the device asks for at once, at the sample rate of the session. Fewer
    /// mean less delay, and more risk of dropouts.
    ///
    /// A device that refuses the size is opened with its own.
    #[must_use]
    pub const fn buffer_size(mut self, frames: Samples) -> Self {
        self.buffer_size = Some(frames);
        self
    }

    /// Sets which channels of the device play, counted from 0.
    ///
    /// There have to be as many as the [`Speakers`](crate::Speakers) have, or as a layout has that
    /// they can be mixed to. The first plays the first speaker, and so on.
    #[must_use]
    pub fn channels(mut self, channels: impl IntoIterator<Item = u16>) -> Self {
        self.channels = Some(channels.into_iter().collect());
        self
    }

    /// Corrects the delay that the device states, by adding `offset` to it.
    ///
    /// The session takes one that is infinite or not a number as zero.
    #[must_use]
    pub const fn latency_offset(mut self, offset: Seconds) -> Self {
        self.latency_offset = offset;
        self
    }

    /// Refuses a device that does not have the sample rate of the session, instead of converting
    /// the sound.
    #[must_use]
    pub const fn exact_sample_rate(mut self) -> Self {
        self.is_sample_rate_exact = true;
        self
    }

    /// Removes an offset that is infinite or not a number. NaN differs from itself, and so would be
    /// a new configuration each time.
    const fn without_invalid_offset(mut self) -> Self {
        if !self.latency_offset.get().is_finite() {
            self.latency_offset = Seconds::new(0.0);
        }
        self
    }

    /// Returns how to open whichever device plays, in a session with this largest block.
    pub(crate) fn to_connection_config(&self, max_block: Samples) -> ConnectionConfig {
        let mut config = ConnectionConfig::new()
            .buffer_size(self.buffer_size.unwrap_or(max_block))
            .latency_offset(self.latency_offset);
        if let Some(channels) = &self.channels {
            config = config.channels(channels.iter().copied());
        }
        if self.is_sample_rate_exact {
            config = config.exact_sample_rate();
        }
        config
    }

    /// Returns whether `device` plays in place of the chosen one.
    pub(crate) fn is_fallback(&self, device: &OpenDevice) -> bool {
        self.device.is_some() && self.device != device.id
    }
}

impl Default for OutputConfig {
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

/// Connects a graph to the devices there are.
type ConnectOutput = dyn Fn(Renderer<f32>, Vec<GraphOutput>, &Arc<Mutex<OutputConfig>>) -> OutputConnection<f32>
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
            let max_block = renderer.config().max_block().samples();
            let connection_config = config.lock().to_connection_config(max_block);
            let (find_devices, config) = (Arc::clone(&find_devices), Arc::clone(config));
            let find_sorted_devices = move || {
                let config = config.lock().clone();
                // A panic is reported by its message, and the search goes on.
                let found =
                    catch(|| while_finding_devices(|| find_devices(config.device.as_ref())));
                sort_devices(
                    found.unwrap_or_default(),
                    config.device.as_ref(),
                    config.has_fallback,
                    OutputDevice::output_id,
                )
            };
            OutputConnection::new(
                renderer,
                graph_outputs,
                connection_config,
                find_sorted_devices,
            )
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
        config: &Arc<Mutex<OutputConfig>>,
    ) -> OutputConnection<f32> {
        (self.0)(renderer, graph_outputs, config)
    }
}

/// Puts the chosen device before the others, or leaves them out without a fallback.
pub(crate) fn sort_devices<D>(
    devices: Vec<D>,
    chosen: Option<&DeviceId>,
    has_fallback: bool,
    find_id: impl Fn(&D) -> Option<DeviceId>,
) -> Vec<D> {
    let Some(chosen) = chosen else {
        return devices;
    };
    let is_chosen = |device: &D| find_id(device).as_ref() == Some(chosen);
    let (mut sorted_devices, other_devices): (Vec<_>, Vec<_>) =
        devices.into_iter().partition(is_chosen);
    if has_fallback {
        sorted_devices.extend(other_devices);
    }
    sorted_devices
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
        /// Whether it plays in place of the one that [`OutputConfig::device`] chose.
        is_fallback: bool,
    },
    /// The session plays.
    #[non_exhaustive]
    Running {
        /// The device that plays. If its sample rate is not the session's, the sound is converted.
        device: OpenDevice,
        /// Whether it plays in place of the one that [`OutputConfig::device`] chose.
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
#[derive(Clone, Debug, PartialEq)]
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
        /// Whether it plays in place of the one that [`OutputConfig::device`] chose.
        is_fallback: bool,
    },
    /// The session plays on a device from now on: the first one, the next after a loss, or a better
    /// one.
    #[non_exhaustive]
    OutputRunning {
        /// The device that plays. If its sample rate is not the session's, the sound is converted.
        device: OpenDevice,
        /// Whether it plays in place of the one that [`OutputConfig::device`] chose.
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
    #[non_exhaustive]
    ClipFailed {
        /// The node.
        clip: Id,
        /// Why.
        error: StreamError,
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
    config: Mutex<OutputConfig>,
    /// Whether the app asked to open the device again.
    must_reopen: AtomicBool,
    /// The thread that runs the driver, if one does.
    driver_thread: OnceLock<Thread>,
}

impl<Id> SessionOutput<Id> {
    pub(crate) fn new(state: OutputState, config: OutputConfig) -> Self {
        Self {
            event_sender: Arc::new(EventSender::new()),
            state: Mutex::new(state),
            config: Mutex::new(config.without_invalid_offset()),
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

    pub(crate) fn config(&self) -> OutputConfig {
        self.config.lock().clone()
    }

    pub(crate) fn set_config(&self, config: OutputConfig) {
        *self.config.lock() = config.without_invalid_offset();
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The session cannot show all of them, such as the corrected delay.
    #[test]
    fn a_connection_gets_every_setting() {
        let config = OutputConfig::default()
            .buffer_size(Samples::new(64))
            .channels([2, 3])
            .latency_offset(Seconds::new(0.01))
            .exact_sample_rate();
        let expected = ConnectionConfig::new()
            .buffer_size(Samples::new(64))
            .channels([2, 3])
            .latency_offset(Seconds::new(0.01))
            .exact_sample_rate();
        assert_eq!(config.to_connection_config(Samples::new(512)), expected);
        let expected = ConnectionConfig::new().buffer_size(Samples::new(512));
        let config = OutputConfig::default();
        assert_eq!(config.to_connection_config(Samples::new(512)), expected);
    }
}
