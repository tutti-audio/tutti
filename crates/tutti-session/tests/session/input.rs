//! Microphones as nodes, with devices that the tests control.

use crate::TestSample;
use crate::support::as_f32;
use crate::support::session_builder;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use tutti_rt_lock::Mutex;
use tutti_session::tutti_audio_device::TestDevice;
use tutti_session::tutti_graph::{ChannelMap, SampleRate, Samples};
use tutti_session::tutti_timeline::{At, LoopRegion, StopMode};
use tutti_session::web_time::Instant;
use tutti_session::{
    ConnectionConfig, Driver, Events, InputControls, Key, Recording, Session, Speakers, input, wire,
};
use tutti_session::{ConnectionEvent, ConnectionState};
use tutti_units::{Beat, Seconds};

use crate::support::{TestId, session};
use crate::transport::{BEAT, BEATS, beats};

type Event = tutti_session::Event<TestId>;

pub(crate) const MICROPHONE: Key<InputControls, TestId> = Key::new(TestId::Level(90));
/// The frames of a device's buffer in these tests: 10 ms.
const BUFFER: usize = 480;

/// A room, in which the microphone hears what the speakers play.
pub(crate) struct Room {
    pub(crate) session: Session<TestId, TestSample>,
    driver: Driver<TestId, TestSample>,
    events: Events<Event>,
    speakers: TestDevice,
    microphones: Arc<Mutex<Vec<TestDevice>>>,
    /// What the speakers have played, and the microphone has not brought yet.
    air: VecDeque<f32>,
    now: Instant,
}

impl Room {
    fn new(microphones: &[&TestDevice]) -> Self {
        Self::with_latency(microphones, 0, 0)
    }

    /// `output` and `input` are the latencies in milliseconds.
    pub(crate) fn with_latency(microphones: &[&TestDevice], output: u64, input: u64) -> Self {
        let speakers = TestDevice::new("speakers").with_latency(Duration::from_millis(output));
        let plugged_in = speakers.clone();
        let microphones: Vec<_> = microphones.iter().copied().cloned().collect();
        let microphones = Arc::new(Mutex::new(microphones));
        let found = Arc::clone(&microphones);
        let builder = session_builder()
            .speakers(ChannelMap::MONO)
            .output_devices(move || [plugged_in.clone()])
            .input_devices(move || found.lock().clone());
        let (session, driver) = builder.build().unwrap();
        Self {
            events: session.events(),
            session,
            driver,
            speakers,
            microphones,
            air: std::iter::repeat_n(0.0, (output + input) as usize * 48).collect(),
            now: Instant::now(),
        }
    }

    /// Adds an input that is not wired, beside a node that puts out the beat to the speakers.
    pub(crate) fn patch(&self, config: ConnectionConfig) {
        let source = self.session.transport().source();
        let patch = (
            beats(source),
            wire(BEATS, Speakers),
            input(MICROPHONE, config),
        );
        self.session.patch(patch).unwrap();
    }

    fn poll(&mut self) {
        for _ in 0..3 {
            self.driver.poll(self.now).unwrap();
        }
    }

    /// Lets so many buffers pass, which all microphones record.
    pub(crate) fn run(&mut self, buffers: usize) {
        for _ in 0..buffers {
            self.poll();
            self.now += Duration::from_millis(10);
            let frames = self.speakers.render(BUFFER).unwrap();
            self.air.extend(frames.iter().step_by(2));
            let heard: Vec<f32> = self.air.drain(..BUFFER).collect();
            for microphone in self.microphones.lock().iter() {
                microphone.record(&heard);
            }
        }
        self.poll();
    }

    /// Lets so many buffers pass, which no microphone records.
    fn miss(&mut self, buffers: usize) {
        for _ in 0..buffers {
            self.poll();
            self.now += Duration::from_millis(10);
            self.speakers.render(BUFFER).unwrap();
            for microphone in self.microphones.lock().iter() {
                microphone.advance(Duration::from_millis(10));
            }
        }
        self.poll();
    }

    fn state(&self) -> Option<ConnectionState> {
        self.session.controls(MICROPHONE).unwrap().now().state()
    }

    fn running_name(&self) -> Option<String> {
        match self.state() {
            Some(ConnectionState::Running(device)) => Some(device.name),
            _ => None,
        }
    }

    fn take_input_events(&mut self) -> Vec<Event> {
        let events = std::iter::from_fn(|| self.events.try_next());
        events
            .filter(|event| !matches!(event, Event::Output(_)))
            .collect()
    }
}

pub(crate) fn microphone(name: &str) -> TestDevice {
    TestDevice::new(name).with_channels(ChannelMap::MONO)
}

fn read_all(recording: &mut Recording<TestSample>) -> Vec<f32> {
    let blocks = std::iter::from_fn(|| recording.try_next());
    blocks
        .flat_map(|block| block.into_vec())
        .map(as_f32)
        .collect()
}

/// Checks that `samples` are the beats from `start` on, each at most `frames` too early or late.
#[track_caller]
fn assert_beats(samples: &[f32], start: f64, frames: f64) {
    for (index, sample) in samples.iter().enumerate() {
        let beat = start + index as f64 / BEAT as f64;
        let distance = (f64::from(*sample) - beat) * BEAT as f64;
        assert!(distance.abs() <= frames, "{index}: {distance} frames");
    }
}

/// Records the input five times at once, and returns the one with the middle delay.
///
/// The clock of a test device stands still while real time passes. If the system takes the thread
/// away between the reading of two clocks, that delay is wrong by as much.
fn record_input(room: &mut Room, start: f64, end: f64) -> (Vec<f32>, usize) {
    let range = Beat::new(start)..Beat::new(end);
    let recordings = [(); 5].map(|()| room.session.record(MICROPHONE, range.clone()).unwrap());
    room.session.transport().play(At::NextBlock).unwrap();
    room.run(150);
    let mut results = recordings.map(|mut recording| {
        let samples = read_all(&mut recording);
        assert!(recording.is_finished());
        assert_eq!(recording.losses().lost, 0);
        (samples, recording.input_delay().unwrap().get())
    });
    results.sort_by_key(|(_, delay)| *delay);
    let [_, _, middle, ..] = results;
    middle
}

/// Someone who sings with beat 1 as they hear it is recorded on beat 1.
#[test]
fn a_recording_has_what_was_sung_to_the_beat() {
    for (output, input) in [(0, 0), (5, 7), (40, 23)] {
        let microphone = microphone("microphone").with_latency(Duration::from_millis(input));
        let mut room = Room::with_latency(&[&microphone], output, input);
        room.patch(ConnectionConfig::new());
        room.run(50);
        let (samples, delay) = record_input(&mut room, 1.0, 2.0);
        assert_eq!(samples.len(), BEAT as usize);
        assert_beats(&samples, 1.0, 2.0);
        assert!(delay as u64 >= (output + input) * 48, "{delay}");
    }
}

#[test]
fn an_input_is_heard_when_it_is_wired() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    let patch = (
        input(MICROPHONE, ConnectionConfig::new()),
        wire(MICROPHONE, Speakers),
    );
    room.session.patch(patch).unwrap();
    let mut played = Vec::new();
    for _ in 0..20 {
        room.poll();
        played.extend(room.speakers.render(BUFFER).unwrap());
        microphone.record(&[0.25; BUFFER]);
    }
    assert_eq!(played[0], 0.0);
    let last = played[played.len() - 1];
    assert!((last - 0.25).abs() < 1e-3, "{last}");
}

#[test]
fn it_goes_on_with_another_device_and_says_so() {
    let (first, second) = (microphone("first"), microphone("second"));
    let mut room = Room::new(&[&first, &second]);
    room.patch(ConnectionConfig::new().device(first.id()));
    assert_eq!(room.state(), Some(ConnectionState::Opening));
    room.run(3);
    assert_eq!(room.running_name().as_deref(), Some("first"));
    let events = room.take_input_events();
    let [
        Event::Input {
            id,
            event: ConnectionEvent::Opened(device),
            ..
        },
        Event::Input {
            event: ConnectionEvent::Running,
            ..
        },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert_eq!((id, device.name.as_str()), (MICROPHONE.id(), "first"));

    first.unplug();
    room.run(1);
    let Some(ConnectionState::Running(device)) = room.state() else {
        panic!("{:?}", room.state());
    };
    assert_eq!((device.name.as_str(), device.is_fallback), ("second", true));

    second.unplug();
    room.microphones.lock().clear();
    room.run(1);
    assert!(matches!(room.state(), Some(ConnectionState::Lost(_))));
    let last = room.take_input_events().pop();
    assert!(
        matches!(
            last,
            Some(Event::Input {
                event: ConnectionEvent::Lost { .. },
                ..
            })
        ),
        "{last:?}"
    );
}

#[test]
fn the_device_is_closed_with_the_node() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    room.run(3);
    assert!(microphone.record(&[0.0; BUFFER]));
    // The same settings keep it open.
    room.patch(ConnectionConfig::new());
    room.run(3);
    assert_eq!(microphone.open_count(), 1);
    room.session
        .patch(beats(room.session.transport().source()))
        .unwrap();
    room.run(3);
    assert!(!microphone.record(&[0.0; BUFFER]));
}

#[test]
fn there_is_no_state_without_a_connection() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    let removed = room.session.controls(MICROPHONE).unwrap().now().clone();
    room.run(3);
    assert!(matches!(removed.state(), Some(ConnectionState::Running(_))));
    let source = room.session.transport().source();
    room.session.patch(beats(source)).unwrap();
    room.run(1);
    assert_eq!(removed.state(), None, "the node is gone");

    room.patch(ConnectionConfig::new());
    room.run(3);
    let closed = room.session.controls(MICROPHONE).unwrap().now().clone();
    drop(room.driver);
    assert_eq!(closed.state(), None, "the session is closed");
}

#[test]
fn other_settings_open_the_other_device() {
    let (first, second) = (microphone("first"), microphone("second"));
    let mut room = Room::new(&[&first, &second]);
    room.patch(ConnectionConfig::new());
    room.run(3);
    assert_eq!(room.running_name().as_deref(), Some("first"));
    room.patch(ConnectionConfig::new().device(second.id()));
    room.run(3);
    assert_eq!(room.running_name().as_deref(), Some("second"));
    assert!(!first.record(&[0.0; BUFFER]));
}

/// The same node takes another device, and a new one is made for other channels. A patch that
/// changes nothing leaves the device alone, and `reopen` is how to try again.
#[test]
fn a_patch_hands_the_connection_only_another_config() {
    let interface = microphone("interface").with_channels(ChannelMap::STEREO);
    let mut room = Room::new(&[&interface]);
    room.patch(ConnectionConfig::new());
    let first = room.session.controls(MICROPHONE).unwrap().now().clone();
    room.run(3);
    let offset = ConnectionConfig::new().latency_offset(Seconds::new(0.01));
    room.patch(offset.clone());
    room.run(3);
    assert_eq!(first.config(), offset);
    assert!(matches!(first.state(), Some(ConnectionState::Running(_))));
    assert_eq!(interface.open_count(), 1);
    assert_eq!(first.devices().len(), 1);
    assert_eq!(first.devices()[0].id, Some(interface.id()));

    first.reopen();
    room.run(3);
    assert_eq!(interface.open_count(), 2);

    room.patch(offset.channels([0, 1]));
    room.run(3);
    assert_eq!(first.state(), None, "it is another node");
    assert_eq!(first.devices(), []);
}

/// An app may patch many times a second, and a search for devices takes time.
#[test]
fn a_patch_that_changes_nothing_searches_for_no_device() {
    let searches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&searches);
    let builder = session_builder()
        .output_devices(|| [TestDevice::new("speakers")])
        .input_devices(move || {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Vec::<TestDevice>::new()
        });
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    let now = Instant::now();
    session
        .patch(input(MICROPHONE, ConnectionConfig::new()))
        .unwrap();
    driver.poll(now);
    driver.poll(now);
    let before = searches.load(std::sync::atomic::Ordering::Relaxed);
    assert!(before > 0);
    for _ in 0..10 {
        session
            .patch(input(MICROPHONE, ConnectionConfig::new()))
            .unwrap();
        driver.poll(now);
    }
    assert_eq!(searches.load(std::sync::atomic::Ordering::Relaxed), before);
    // Another one is handed over, which looks at once.
    let other = ConnectionConfig::new().device(tutti_session::DeviceId::new("gone"));
    session.patch(input(MICROPHONE, other)).unwrap();
    driver.poll(now);
    driver.poll(now);
    assert!(searches.load(std::sync::atomic::Ordering::Relaxed) > before);
}

/// `tutti-audio-device` waits five seconds for the callbacks, and so does this test.
#[test]
fn another_config_starts_again_after_the_connection_ended() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    room.run(3);
    let ended = room.session.controls(MICROPHONE).unwrap().now().clone();
    microphone.keep_callbacks();
    microphone.unplug();
    room.poll();
    assert!(matches!(ended.state(), Some(ConnectionState::Ended(_))));
    microphone.plug_in();
    room.patch(ConnectionConfig::new().latency_offset(Seconds::new(0.01)));
    room.run(3);
    assert!(matches!(room.state(), Some(ConnectionState::Running(_))));
}

#[test]
fn it_records_the_channels_that_were_chosen() {
    let interface = TestDevice::new("interface").with_channels(ChannelMap::from(
        tutti_session::tutti_buffers::SoundSystem::Quad,
    ));
    let mut room = Room::new(&[]);
    room.microphones.lock().push(interface.clone());
    room.patch(ConnectionConfig::new().channels([3, 1]));
    room.poll();
    let mut recording = room.session.record(MICROPHONE, ..).unwrap();
    assert_eq!(recording.spec().channels, ChannelMap::STEREO);
    room.session.transport().play(At::NextBlock).unwrap();
    for _ in 0..30 {
        room.poll();
        room.speakers.render(BUFFER).unwrap();
        let frame = [0.1, 0.2, 0.3, 0.4];
        interface.record(&frame.repeat(BUFFER));
    }
    room.poll();
    let samples = read_all(&mut recording);
    let last = &samples[samples.len() - 2..];
    assert!(
        (last[0] - 0.4).abs() < 1e-3 && (last[1] - 0.2).abs() < 1e-3,
        "{last:?}"
    );
}

/// The microphone brings nothing for 100 ms in the middle.
#[test]
fn what_the_device_does_not_bring_counts_as_lost() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    room.run(50);
    let mut recording = room.session.record(MICROPHONE, Beat::ZERO..).unwrap();
    room.session.transport().play(At::NextBlock).unwrap();
    room.run(50);
    assert!(!read_all(&mut recording).is_empty());
    assert_eq!(recording.losses().lost, 0);
    room.miss(10);
    room.run(50);
    read_all(&mut recording);
    let lost = recording.losses().lost;
    // Less by what the node had kept, and more by what it keeps again before it goes on.
    assert!((4_800 - 2_048..=4_800 + 2_048).contains(&lost), "{lost}");
}

/// The graph takes nothing for a while, so what the microphone brings has no room.
#[test]
fn what_the_node_has_no_room_for_counts_as_lost() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    room.run(50);
    let controls = room.session.controls(MICROPHONE).unwrap().now().clone();
    let recording = room.session.record(MICROPHONE, Beat::ZERO..).unwrap();
    room.session.transport().play(At::NextBlock).unwrap();
    room.run(20);
    assert_eq!(controls.losses().lost, 0);
    let stall = |room: &mut Room| {
        for _ in 0..100 {
            microphone.record(&[0.5; BUFFER]);
        }
        room.poll();
    };
    stall(&mut room);
    let first = controls.losses().lost;
    // All but what the node keeps.
    assert!((48_000 - 8_192..=48_000).contains(&first), "{first}");
    room.run(20);
    assert!(recording.losses().lost >= first);
    // Another device counts from zero.
    controls.reopen();
    room.run(20);
    stall(&mut room);
    let second = controls.losses().lost;
    assert!(second >= first + 40_000, "{first} {second}");
}

/// There is no microphone. The recording is silent, as long as asked, and says that it is not moved.
#[test]
fn a_recording_without_a_device_is_silent() {
    let mut room = Room::new(&[]);
    room.patch(ConnectionConfig::new());
    room.run(3);
    let range = Beat::ZERO..Beat::new(1.0);
    let mut recording = room.session.record(MICROPHONE, range).unwrap();
    room.session.transport().play(At::NextBlock).unwrap();
    room.run(200);
    let samples = read_all(&mut recording);
    assert_eq!(samples, vec![0.0; BEAT as usize]);
    assert!(recording.is_finished());
    assert_eq!(recording.input_delay(), None);
    assert!(matches!(room.state(), Some(ConnectionState::Lost(_))));
}

#[test]
fn it_is_silent_in_an_offline_session() {
    let (session, mut offline) = session();
    let patch = (
        input(MICROPHONE, ConnectionConfig::new()),
        wire(MICROPHONE, Speakers),
    );
    session.patch(patch).unwrap();
    let mut recording = session
        .record(MICROPHONE, Beat::ZERO..Beat::new(1.0))
        .unwrap();
    session.transport().play(At::NextBlock).unwrap();
    offline.render(Samples::new(2 * BEAT as usize), |_| {});
    assert_eq!(read_all(&mut recording), vec![0.0; BEAT as usize]);
    let state = session.controls(MICROPHONE).unwrap().now().state();
    // No connection is made.
    assert_eq!(state, None);
}

#[test]
fn a_device_with_another_rate_is_converted_or_refused() {
    let other = microphone("other").with_sample_rates([SampleRate::HZ_44100]);
    let mut room = Room::new(&[&other]);
    room.patch(ConnectionConfig::new());
    room.run(2);
    assert_eq!(room.running_name().as_deref(), Some("other"));
    room.patch(ConnectionConfig::new().exact_sample_rate());
    room.run(2);
    assert!(matches!(room.state(), Some(ConnectionState::Lost(_))));
}

/// The offset moves the recording back by as much more.
#[test]
fn a_latency_offset_moves_the_recording() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new().latency_offset(Seconds::new(0.01)));
    room.run(50);
    let (samples, _) = record_input(&mut room, 1.0, 2.0);
    assert_eq!(samples.len(), BEAT as usize);
    assert_beats(&samples, 1.0 + 480.0 / BEAT as f64, 2.0);
}

/// The microphone brings nothing for 80 ms just when the song starts.
#[test]
fn a_gap_at_the_start_does_not_hide_the_delay() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    room.run(50);
    let mut recording = room.session.record(MICROPHONE, Beat::ZERO..).unwrap();
    room.session.transport().play(At::NextBlock).unwrap();
    room.miss(8);
    room.run(50);
    // The node starts again with as much in store as before the gap.
    let delay = recording.input_delay().unwrap().get();
    assert!((1_500..=2_600).contains(&delay), "{delay}");
    assert!(!read_all(&mut recording).is_empty());
}

/// The device goes on badly after the end beat, and the app reads only then.
#[test]
fn what_is_lost_after_the_end_does_not_count() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    room.run(50);
    let range = Beat::new(0.5)..Beat::new(1.5);
    let mut recording = room.session.record(MICROPHONE, range).unwrap();
    room.session.transport().play(At::NextBlock).unwrap();
    room.run(100);
    room.miss(100);
    let samples = read_all(&mut recording);
    assert_eq!(samples.len(), BEAT as usize);
    assert!(samples.iter().all(|sample| *sample != 0.0));
    assert_eq!(recording.losses().lost, 0);
}

/// The song plays on before the driver looks at the recording for the first time.
#[test]
fn what_was_lost_before_the_recording_does_not_count() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    room.session.transport().play(At::NextBlock).unwrap();
    room.run(50);
    room.miss(20);
    room.run(50);
    let mut recording = room.session.record(MICROPHONE, ..).unwrap();
    room.speakers.render(BUFFER).unwrap();
    microphone.record(&[0.5; BUFFER]);
    room.run(50);
    assert!(!read_all(&mut recording).is_empty());
    assert_eq!(recording.losses().lost, 0);
}

/// A patch changes nothing about the input, or takes it away and brings it back.
#[test]
fn losses_count_across_patches() {
    for is_removed in [false, true] {
        let microphone = microphone("microphone");
        let mut room = Room::new(&[&microphone]);
        room.patch(ConnectionConfig::new());
        room.run(50);
        let recording = room.session.record(MICROPHONE, Beat::ZERO..).unwrap();
        room.session.transport().play(At::NextBlock).unwrap();
        room.run(50);
        assert_eq!(recording.losses().lost, 0);
        room.miss(10);
        room.run(20);
        let first_loss = recording.losses().lost;
        assert!(first_loss > 2_000, "{first_loss}");
        if is_removed {
            let source = room.session.transport().source();
            room.session.patch(beats(source)).unwrap();
            room.run(5);
        }
        room.patch(ConnectionConfig::new());
        room.run(50);
        assert_eq!(recording.losses().lost, first_loss);
        room.miss(10);
        room.run(20);
        assert!(recording.losses().lost > first_loss + 2_000);
    }
}

#[test]
fn it_ends_with_the_loop_or_the_song() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    room.run(50);
    let transport = room.session.transport();
    let region = LoopRegion::new(Beat::new(0.5), Beat::new(1.5));
    transport.set_loop(region, At::NextBlock).unwrap();
    let mut looped = room.session.record(MICROPHONE, Beat::new(0.5)..).unwrap();
    transport.play(At::NextBlock).unwrap();
    room.run(100);
    assert_eq!(read_all(&mut looped).len(), BEAT as usize);
    assert!(looped.is_finished());
    let mut open = room.session.record(MICROPHONE, ..Beat::new(1.5)).unwrap();
    room.run(10);
    transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    room.run(20);
    let samples = read_all(&mut open);
    assert!(open.is_finished());
    let expected = 10 * BUFFER;
    assert!((expected - 2 * BUFFER..=expected + 2 * BUFFER).contains(&samples.len()));
}

#[test]
fn two_inputs_record_from_their_own_devices() {
    const OTHER: Key<InputControls, TestId> = Key::new(TestId::Level(91));
    let (first, second) = (microphone("first"), microphone("second"));
    let mut room = Room::new(&[&first, &second]);
    let patch = (
        input(MICROPHONE, ConnectionConfig::new().device(first.id())),
        input(OTHER, ConnectionConfig::new().device(second.id())),
    );
    room.session.patch(patch).unwrap();
    room.poll();
    let mut recordings = [MICROPHONE, OTHER].map(|key| room.session.record(key, ..).unwrap());
    room.session.transport().play(At::NextBlock).unwrap();
    for _ in 0..30 {
        room.poll();
        room.speakers.render(BUFFER).unwrap();
        first.record(&[0.25; BUFFER]);
        second.record(&[0.5; BUFFER]);
    }
    room.poll();
    let last = recordings
        .each_mut()
        .map(|recording| *read_all(recording).last().unwrap());
    assert!(
        (last[0] - 0.25).abs() < 1e-3 && (last[1] - 0.5).abs() < 1e-3,
        "{last:?}"
    );
}

/// NaN differs from itself, so the settings would look changed each time.
#[test]
fn an_offset_that_is_not_a_number_does_not_open_the_device_again() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    for _ in 0..3 {
        room.patch(ConnectionConfig::new().latency_offset(Seconds::new(f64::NAN)));
        room.run(2);
    }
    assert_eq!(microphone.open_count(), 1);
}

#[cfg(feature = "serde")]
#[test]
fn the_settings_can_be_saved() {
    let config = ConnectionConfig::new()
        .device(microphone("microphone").id())
        .channels([1, 0])
        .buffer_size(Samples::new(64))
        .latency_offset(Seconds::new(0.002))
        .exact_sample_rate()
        .without_fallback();
    let text = serde_json::to_string(&config).unwrap();
    assert_eq!(
        serde_json::from_str::<ConnectionConfig>(&text).unwrap(),
        config
    );
    let empty: ConnectionConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(empty, ConnectionConfig::new());
}

/// The driver is polled by hand, and stays, after the output has ended the session.
#[test]
fn the_inputs_are_closed_when_the_output_ends_the_session() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(ConnectionConfig::new());
    room.run(3);
    let controls = room.session.controls(MICROPHONE).unwrap().now().clone();
    assert!(matches!(
        controls.state(),
        Some(ConnectionState::Running(_))
    ));
    assert!(microphone.record(&[0.0]));
    room.speakers.keep_callbacks();
    room.speakers.unplug();
    assert_eq!(room.driver.poll(room.now), None);
    assert!(controls.state().is_none(), "{controls:?}");
    assert!(!microphone.record(&[0.0]));
}
