//! Microphones as nodes, with devices that the tests control.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tutti_session::tutti_audio_device::TestDevice;
use tutti_session::tutti_graph::{ChannelMap, SampleRate, Samples};
use tutti_session::tutti_timeline::At;
use tutti_session::web_time::Instant;
use tutti_session::{
    Driver, Events, InputConfig, InputControls, InputState, Key, Recording, Session, Speakers,
    input, wire,
};
use tutti_units::{Beat, Seconds};

use crate::support::{TestId, session};
use crate::transport::{BEAT, BEATS, beats};

type Event = tutti_session::Event<TestId>;

const MICROPHONE: Key<InputControls, TestId> = Key::new(TestId::Level(90));
/// The frames of a device's buffer in these tests: 10 ms.
const BUFFER: usize = 480;

/// A room, in which the microphone hears what the speakers play.
struct Room {
    session: Session<TestId>,
    driver: Driver<TestId>,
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
    fn with_latency(microphones: &[&TestDevice], output: u64, input: u64) -> Self {
        let speakers = TestDevice::new("speakers").with_latency(Duration::from_millis(output));
        let plugged_in = speakers.clone();
        let microphones: Vec<_> = microphones.iter().copied().cloned().collect();
        let microphones = Arc::new(Mutex::new(microphones));
        let found = Arc::clone(&microphones);
        let builder = Session::builder()
            .speakers(ChannelMap::MONO)
            .output_devices(move || [plugged_in.clone()])
            .input_devices(move || found.lock().unwrap().clone());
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
    fn patch(&self, config: InputConfig) {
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
    fn run(&mut self, buffers: usize) {
        for _ in 0..buffers {
            self.poll();
            self.now += Duration::from_millis(10);
            let frames = self.speakers.render(BUFFER).unwrap();
            self.air.extend(frames.iter().step_by(2));
            let heard: Vec<f32> = self.air.drain(..BUFFER).collect();
            for microphone in self.microphones.lock().unwrap().iter() {
                microphone.record(&heard);
            }
        }
        self.poll();
    }

    fn state(&self) -> InputState {
        self.session.controls(MICROPHONE).unwrap().now().state()
    }

    fn running_name(&self) -> Option<String> {
        match self.state() {
            InputState::Running { device, .. } => Some(device.name),
            _ => None,
        }
    }

    fn take_input_events(&mut self) -> Vec<Event> {
        let events = std::iter::from_fn(|| self.events.try_next());
        events
            .filter(|event| !matches!(event, Event::OutputRunning { .. }))
            .collect()
    }
}

fn microphone(name: &str) -> TestDevice {
    TestDevice::new(name).with_channels(ChannelMap::MONO)
}

fn read_all(recording: &mut Recording) -> Vec<f32> {
    let blocks = std::iter::from_fn(|| recording.try_next());
    blocks.flat_map(|block| block.into_vec()).collect()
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

/// Someone who sings with beat 1 as they hear it is recorded on beat 1.
#[test]
fn a_recording_has_what_was_sung_to_the_beat() {
    for (output, input) in [(0, 0), (5, 7), (40, 23)] {
        let microphone = microphone("microphone").with_latency(Duration::from_millis(input));
        let mut room = Room::with_latency(&[&microphone], output, input);
        room.patch(InputConfig::default());
        room.run(50);
        let range = Beat::new(1.0)..Beat::new(2.0);
        let mut recording = room.session.record(MICROPHONE, range).unwrap();
        room.session.transport().play(At::NextBlock).unwrap();
        room.run(150);
        let samples = read_all(&mut recording);
        assert_eq!(samples.len(), BEAT as usize);
        assert_beats(&samples, 1.0, 2.0);
        assert!(recording.is_finished());
        assert_eq!(recording.losses().lost, 0);
        let delay = recording.input_delay().unwrap().get() as u64;
        assert!(delay >= (output + input) * 48, "{delay}");
    }
}

#[test]
fn an_input_is_heard_when_it_is_wired() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    let patch = (
        input(MICROPHONE, InputConfig::default()),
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
    room.patch(InputConfig::device(first.id()));
    assert_eq!(room.state(), InputState::Opening);
    room.run(3);
    assert_eq!(room.running_name().as_deref(), Some("first"));
    let events = room.take_input_events();
    let [Event::InputChanged { input, state, .. }] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!((input, state), (MICROPHONE.id(), &room.state()));

    first.unplug();
    room.run(1);
    let InputState::Running {
        device,
        is_fallback,
        ..
    } = room.state()
    else {
        panic!("{:?}", room.state());
    };
    assert_eq!((device.name.as_str(), is_fallback), ("second", true));

    second.unplug();
    room.microphones.lock().unwrap().clear();
    room.run(1);
    assert!(matches!(room.state(), InputState::Lost { .. }));
    let last = room.take_input_events().pop();
    assert!(
        matches!(
            last,
            Some(Event::InputChanged {
                state: InputState::Lost { .. },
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
    room.patch(InputConfig::default());
    room.run(3);
    assert!(microphone.record(&[0.0; BUFFER]));
    // The same settings keep it open.
    room.patch(InputConfig::default());
    room.run(3);
    assert_eq!(microphone.open_count(), 1);
    room.session
        .patch(beats(room.session.transport().source()))
        .unwrap();
    room.run(3);
    assert!(!microphone.record(&[0.0; BUFFER]));
}

#[test]
fn other_settings_open_the_other_device() {
    let (first, second) = (microphone("first"), microphone("second"));
    let mut room = Room::new(&[&first, &second]);
    room.patch(InputConfig::default());
    room.run(3);
    assert_eq!(room.running_name().as_deref(), Some("first"));
    room.patch(InputConfig::device(second.id()));
    room.run(3);
    assert_eq!(room.running_name().as_deref(), Some("second"));
    assert!(!first.record(&[0.0; BUFFER]));
}

#[test]
fn it_records_the_channels_that_were_chosen() {
    let interface = TestDevice::new("interface").with_channels(ChannelMap::from(
        tutti_session::tutti_buffers::SoundSystem::Quad,
    ));
    let mut room = Room::new(&[]);
    room.microphones.lock().unwrap().push(interface.clone());
    room.patch(InputConfig::default().channels([3, 1]));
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
    room.patch(InputConfig::default());
    room.run(50);
    let mut recording = room.session.record(MICROPHONE, Beat::ZERO..).unwrap();
    room.session.transport().play(At::NextBlock).unwrap();
    room.run(50);
    assert!(!read_all(&mut recording).is_empty());
    assert_eq!(recording.losses().lost, 0);
    for _ in 0..10 {
        room.poll();
        room.speakers.render(BUFFER).unwrap();
    }
    room.run(50);
    read_all(&mut recording);
    let lost = recording.losses().lost;
    // Less by what the node had kept, and more by what it keeps again before it goes on.
    assert!((4_800 - 2_048..=4_800 + 2_048).contains(&lost), "{lost}");
}

/// There is no microphone. The recording is silent, as long as asked, and says that it is not moved.
#[test]
fn a_recording_without_a_device_is_silent() {
    let mut room = Room::new(&[]);
    room.patch(InputConfig::default());
    room.run(3);
    let range = Beat::ZERO..Beat::new(1.0);
    let mut recording = room.session.record(MICROPHONE, range).unwrap();
    room.session.transport().play(At::NextBlock).unwrap();
    room.run(200);
    let samples = read_all(&mut recording);
    assert_eq!(samples, vec![0.0; BEAT as usize]);
    assert!(recording.is_finished());
    assert_eq!(recording.input_delay(), None);
    assert!(matches!(room.state(), InputState::Lost { .. }));
}

#[test]
fn it_is_silent_in_an_offline_session() {
    let (session, mut offline) = session();
    let patch = (
        input(MICROPHONE, InputConfig::default()),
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
    assert_eq!(state, InputState::Opening);
}

#[test]
fn a_device_with_another_rate_is_converted_or_refused() {
    let other = microphone("other").with_sample_rates([SampleRate::HZ_44100]);
    let mut room = Room::new(&[&other]);
    room.patch(InputConfig::default());
    room.run(2);
    assert_eq!(room.running_name().as_deref(), Some("other"));
    room.patch(InputConfig::default().exact_sample_rate());
    room.run(2);
    assert!(matches!(room.state(), InputState::Lost { .. }));
}

/// The offset moves the recording back by as much more.
#[test]
fn a_latency_offset_moves_the_recording() {
    let microphone = microphone("microphone");
    let mut room = Room::new(&[&microphone]);
    room.patch(InputConfig::default().latency_offset(Seconds::new(0.01)));
    room.run(50);
    let range = Beat::new(1.0)..Beat::new(2.0);
    let mut recording = room.session.record(MICROPHONE, range).unwrap();
    room.session.transport().play(At::NextBlock).unwrap();
    room.run(150);
    let samples = read_all(&mut recording);
    assert_beats(&samples, 1.0 + 480.0 / BEAT as f64, 2.0);
}

#[cfg(feature = "serde")]
#[test]
fn the_settings_can_be_saved() {
    let config = InputConfig::device(microphone("microphone").id())
        .channels([1, 0])
        .buffer_size(Samples::new(64))
        .latency_offset(Seconds::new(0.002))
        .exact_sample_rate()
        .without_fallback();
    let text = serde_json::to_string(&config).unwrap();
    assert_eq!(serde_json::from_str::<InputConfig>(&text).unwrap(), config);
    let empty: InputConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(empty, InputConfig::default());
}
