//! A transport that follows a device, with a MIDI system and speakers that the tests control.
//!
//! The tests run on the time of the speakers: what they have rendered. The driver is polled with
//! that time, the clocks are stamped with it, and [`SteadySpeakers`] says that each frame is heard
//! at it. So a test that the machine halts goes on where it was.

use crate::TestSample;
use crate::support::mono_sound;
use crate::support::session_builder;
use std::fmt;
use std::sync::mpsc::channel;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::notes::{counter, press, release};
use tutti_session::MidiConnectionState;
use tutti_session::tutti_audio_device::{
    DeviceError, DeviceId, OutputCallback, OutputDevice, Reporter, Stream, StreamConfig, TestDevice,
};
use tutti_session::tutti_buffers::Float;
use tutti_session::tutti_graph::{Frame, SampleRate, Samples};
use tutti_session::tutti_midi_connection::tutti_midi_os::PortId;
#[cfg(feature = "serde")]
use tutti_session::tutti_midi_connection::tutti_midi_os::SavedPort;
use tutti_session::tutti_sync::{Following, Freewheel};
use tutti_session::tutti_sync_midi::tutti_midi1::system::{
    Common, Message as SystemMessage, RealTime,
};
use tutti_session::tutti_sync_midi::tutti_midi1::{U7, U14};
use tutti_session::tutti_sync_midi::tutti_universal_sysex::mtc::{
    Labels, Message as TimeCodeMessage, Rate, TimeCode,
};
use tutti_session::tutti_sync_midi::tutti_universal_sysex::sample_dump::{
    Handshake, HandshakeFlag, Message as SampleDumpMessage,
};
use tutti_session::tutti_sync_midi::tutti_universal_sysex::universal::{
    NonRealTime, RealTime as UniversalRealTime,
};
use tutti_session::tutti_sync_midi::tutti_universal_sysex::{Addressed, Recipient, Universal};
use tutti_session::tutti_timeline::tutti_music::{MeterChange, MeterMap, TimeSignature};
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::tutti_units::{Beat, Bpm};
use tutti_session::tutti_timeline::{At, Command, LoopRegion, PlayState, Position, StopMode};
use tutti_session::tutti_ump::sysex7::{Packets, Payload};
use tutti_session::tutti_ump::{Group, Message, Ump};
use tutti_units::Losses;

use tutti_session::{
    Applied, ChangeResult, ClipConfig, ClipControls, ClipSound, Driver, Event, FollowConfig,
    FollowedDevice, IntoPatch, Key, MachineControl, MidiOutputConfig, MidiOutputEvent, MidiPorts,
    Session, Speakers, TransportControls, clip, wire,
};

use crate::midi_support::{HeldSend, Keyboard, output_port, port, wait_until};
use crate::support::{DELAY, SPEAKERS, TestId, delay_node, level, level_node, session};

/// The frames of a device's buffer in these tests: 10 ms.
const BUFFER: usize = 480;
const TICK: Duration = Duration::from_millis(10);
/// The tempo of the device, which is not the 120 of a new session.
const TEMPO: f64 = 150.0;
/// The time between two clocks at [`TEMPO`].
const CLOCK_PERIOD: Duration = Duration::from_nanos(16_666_667);
/// The time between two Quarter Frames at 25 frames a second.
const QUARTER_FRAME_PERIOD: Duration = Duration::from_millis(10);

/// What the keyboard sends by itself while the studio runs.
struct Sending {
    /// When the last message that was sent was due.
    last: Option<Instant>,
    /// When the next one is due, from the first look on.
    next: Option<Instant>,
    /// How much later than its time a message is delivered.
    late: Duration,
    /// How much earlier. The test must be that far behind the time of the program.
    early: Duration,
    period: Duration,
    /// By which part of itself the period gets shorter from one message to the next.
    faster: f64,
    /// How far the song goes from one message to the next.
    beats: f64,
    /// How many were sent.
    count: u64,
    packet: fn(u64) -> Ump,
}

impl Sending {
    fn new(period: Duration, beats: f64, packet: fn(u64) -> Ump) -> Self {
        Self {
            last: None,
            next: None,
            late: Duration::ZERO,
            early: Duration::ZERO,
            period,
            faster: 0.0,
            beats,
            count: 0,
            packet,
        }
    }

    /// 24 clocks to a beat.
    fn clocks() -> Self {
        Self::new(CLOCK_PERIOD, 1.0 / 24.0, |_| {
            real_time(RealTime::TimingClock)
        })
    }

    /// Clocks of a device that gets faster, by 4 % in three seconds.
    fn quickening_clocks() -> Self {
        Self {
            faster: 0.000_2,
            ..Self::clocks()
        }
    }

    /// Time code from midnight at 25 frames a second, which is 2 beats a second in a session.
    fn quarter_frames() -> Self {
        Self::new(QUARTER_FRAME_PERIOD, 0.02, |count| {
            let time = TimeCode::from_frame_count(2 * (count / 8), Rate::Fps25);
            let frame = time.quarter_frames().frames()[(count % 8) as usize];
            let message = SystemMessage::Common(Common::QuarterFrame(frame));
            Message::System(Group::MIN, message).into()
        })
    }

    /// Sends what is due at `now`, each with the time at which it was due.
    fn send_due(&mut self, keyboard: &Keyboard, now: Instant) {
        let next = self.next.get_or_insert(now);
        while *next + self.late <= now + self.early {
            keyboard.play_at(*next, (self.packet)(self.count));
            self.count += 1;
            self.last = Some(*next);
            self.period = self.period.mul_f64(1.0 - self.faster);
            *next += self.period;
        }
    }

    /// Returns the beat of the device at `at`.
    fn beat_at(&self, at: Instant) -> f64 {
        let last = self.last.expect("something was sent");
        let since = at.saturating_duration_since(last).as_secs_f64();
        let until = last.saturating_duration_since(at).as_secs_f64();
        let messages = (since - until) / self.period.as_secs_f64();
        ((self.count - 1) as f64 + messages) * self.beats
    }
}

fn real_time(message: RealTime) -> Ump {
    Message::System(Group::MIN, SystemMessage::RealTime(message)).into()
}

fn system_exclusive(message: Universal) -> Vec<Ump> {
    let addressed = Addressed {
        device_id: Recipient::AllCall,
        message,
    };
    let payload = addressed.payload();
    Packets::from_payload(Group::MIN, Payload::from(payload.as_slice())).collect()
}

fn common(message: Common) -> Ump {
    Message::System(Group::MIN, SystemMessage::Common(message)).into()
}

/// A session that plays on speakers of the test, and a keyboard that it can follow.
struct Studio {
    session: Session<TestId, TestSample>,
    driver: Driver<TestId, TestSample>,
    keyboard: Keyboard,
    ports: MidiPorts,
    speakers: TestDevice,
    /// The time of the speakers since `epoch`, which is never ahead of the program's.
    rendered: Duration,
    epoch: Instant,
    /// What the speakers have played.
    heard: Vec<f32>,
}

impl Studio {
    fn new() -> Self {
        let keyboard = Keyboard::default();
        let ports = keyboard.open();
        let speakers = TestDevice::new("speakers");
        let epoch = Instant::now();
        let plugged_in = SteadySpeakers::new(speakers.clone(), epoch);
        let builder = session_builder()
            .speakers(SPEAKERS)
            .output_devices(move || [plugged_in.clone()]);
        let (session, driver) = builder.build().unwrap();
        let mut studio = Self {
            session,
            driver,
            keyboard,
            ports,
            speakers,
            rendered: Duration::ZERO,
            epoch,
            heard: Vec::new(),
        };
        studio.run(5 * TICK, None);
        studio
    }

    fn transport(&self) -> TransportControls {
        self.session.transport()
    }

    fn position(&self) -> Position {
        self.transport().position()
    }

    /// Follows the clock of the keyboard, and waits until it is listened to.
    fn follow_clock(&mut self) -> FollowedDevice {
        self.follow(FollowConfig::midi_clock(&port(1)))
    }

    fn follow(&mut self, config: FollowConfig) -> FollowedDevice {
        let device = self.transport().follow(&self.ports, config);
        wait_until(|| device.open_port().is_some());
        device
    }

    /// The time that the speakers are at.
    fn now(&self) -> Instant {
        self.epoch + self.rendered
    }

    /// Renders one buffer, a little after it was asked for, so that the time of the speakers
    /// stays behind the program's.
    fn render(&mut self) {
        thread::sleep(TICK);
        match self.speakers.render(BUFFER) {
            // The left channel of two.
            Some(played) => self.heard.extend(played.into_iter().step_by(2)),
            // The clock of speakers that are gone goes on all the same.
            None => self.speakers.advance(TICK),
        }
        self.rendered += TICK;
    }

    /// Polls the driver, renders one buffer, and polls it again.
    fn step(&mut self) {
        for _ in 0..3 {
            self.driver.poll(self.now()).unwrap();
        }
        self.render();
        self.driver.poll(self.now()).unwrap();
    }

    /// Lets `duration` pass with nothing rendered.
    fn pass(&mut self, duration: Duration) {
        thread::sleep(duration);
        self.speakers.advance(duration);
        self.rendered += duration;
    }

    /// Plays a message of the keyboard now.
    fn play(&self, message: impl Into<Ump>) {
        self.keyboard.play_at(self.now(), message);
    }

    /// Plays on for `duration`, while the keyboard sends what `sending` says.
    fn run(&mut self, duration: Duration, mut sending: Option<&mut Sending>) {
        let end = self.rendered + duration;
        loop {
            if let Some(sending) = sending.as_deref_mut() {
                sending.send_due(&self.keyboard, self.now());
            }
            if self.rendered >= end {
                return;
            }
            self.step();
        }
    }

    /// Plays on until `is_reached`.
    #[track_caller]
    fn run_until(&mut self, mut sending: Option<&mut Sending>, is_reached: impl Fn(&Self) -> bool) {
        let start = self.rendered;
        while !is_reached(self) {
            // What it waits for comes within a second or two.
            assert!(
                self.rendered - start < Duration::from_secs(4),
                "it takes long"
            );
            self.run(TICK, sending.as_deref_mut());
        }
    }

    /// Asserts that what is heard is on the beat that the device is at.
    ///
    /// The bound is 0.08 beat, 32 ms at 150 beats per minute. The follower takes away what a
    /// start or a pause leaves by changing the tempo a little, which takes seconds, and the
    /// position is that of speakers that are given 10 ms at a time.
    #[track_caller]
    fn assert_on_beat(&mut self, sending: &mut Sending) {
        self.run(TICK, Some(sending));
        let beat = self.position().beat.get();
        let expected = sending.beat_at(self.now());
        assert!((beat - expected).abs() <= 0.08, "{beat} is not {expected}");
    }

    /// Puts a clip on beat 2 that plays at the speed of its recording, and goes up by the same
    /// step from each frame to the next.
    fn patch_ramp(&mut self) {
        let values: Vec<f32> = (0..480_000)
            .map(|frame| (frame + 1) as f32 * STEP)
            .collect();
        let sound = ClipSound::from(mono_sound(SampleRate::HZ_48000, &values));
        let config = ClipConfig::new(Beat::new(2.0));
        let patch = (clip(CLIP, sound, config), wire(CLIP, Speakers));
        self.session.patch(patch.into_patch()).unwrap();
        self.run(10 * TICK, None);
    }

    /// Plays on for three and a half seconds, and asserts that the ramp, which starts about a
    /// second in, is heard from then on without a jump.
    #[track_caller]
    fn assert_ramp_without_jumps(&mut self, sending: &mut Sending) {
        self.run(Duration::from_millis(3_500), Some(sending));
        let first = self.heard.iter().position(|value| *value != 0.0);
        let first = first.expect("the ramp is heard");
        let frames = self.heard.len() - first;
        assert!(frames > 96_000, "{frames} frames of the ramp");
        // The clip fades in.
        let ramp = &self.heard[first + 1_000..];
        for (frame, pair) in ramp.windows(2).enumerate() {
            let step = (pair[1] - pair[0]) / STEP;
            assert!((0.9..1.1).contains(&step), "{step} steps at frame {frame}");
        }
    }

    /// Follows the clock of the keyboard, which then says to go on from beat 16. What the
    /// follower queues from that waits, as nothing is rendered.
    fn follow_a_device_that_goes_on_from_beat_16(&mut self) -> FollowedDevice {
        let device = self.follow_clock();
        let sixteenths = U14::new(64).unwrap();
        self.play(common(Common::SongPositionPointer(sixteenths)));
        self.play(real_time(RealTime::Continue));
        // It goes on at the next clock.
        self.play(real_time(RealTime::TimingClock));
        wait_until(|| device.status().following == Following::Rolling);
        device
    }

    /// Takes all the room that the queue of the transport has with changes that wait for `beat`,
    /// and returns them.
    fn fill_the_queue(&self, beat: f64) -> Vec<Applied> {
        let transport = self.transport();
        let at = At::Beat(Beat::new(beat));
        let meter = || transport.set_meter(MeterMap::default(), at);
        std::iter::from_fn(|| meter().ok()).collect()
    }

    /// Plays at 100 beats per minute, and then follows the device until it has its tempo.
    fn follow_from_100_to_the_device(&mut self) -> (FollowedDevice, Sending) {
        let transport = self.transport();
        transport
            .set_tempo(constant_tempo(100.0), At::NextBlock)
            .unwrap();
        transport.set_loop(one_beat_loop(), At::NextBlock).unwrap();
        transport.play(At::NextBlock).unwrap();
        self.run(5 * TICK, None);
        let device = self.follow_clock();
        let mut clocks = self.start_clock(60 * TICK);
        self.run_until(Some(&mut clocks), |studio| {
            (studio.position().tempo.get() - TEMPO).abs() < 3.0
        });
        (device, clocks)
    }

    /// Starts the clock of the keyboard, and plays on with it.
    fn start_clock(&mut self, duration: Duration) -> Sending {
        self.play(real_time(RealTime::Start));
        let mut clocks = Sending::clocks();
        self.run(duration, Some(&mut clocks));
        clocks
    }
}

/// Keys struck while the transport follows a clock, into an instrument with latency behind it and
/// a patch that changes the latency: each is on the beat that was shown as it was struck.
#[test]
fn what_is_played_on_a_followed_transport_is_on_the_beat_that_is_shown() {
    use tutti_session::{
        MidiInputConfig, MidiInputControls, MidiPorts, NoControls, Patch, midi_input,
    };

    const PLAYED: Key<MidiInputControls, TestId> = Key::new(TestId::Other(31));
    const NOTES_DOWN: Key<NoControls, TestId> = Key::new(TestId::Other(32));
    fn instrument(ports: &MidiPorts, latency: usize) -> Patch<TestId, TestSample> {
        let keys = midi_input(PLAYED, ports, MidiInputConfig::default());
        let counted = (counter(NOTES_DOWN), wire(PLAYED, NOTES_DOWN));
        let late = (delay_node(latency), wire(NOTES_DOWN, DELAY));
        (keys, counted, late, wire(DELAY, Speakers)).into_patch()
    }

    let mut studio = Studio::new();
    let ports = studio.ports.clone();
    studio.session.patch(instrument(&ports, 4_800)).unwrap();
    wait_until(|| {
        let keys = studio.session.controls(PLAYED).unwrap();
        !keys.now().open_ports().is_empty()
    });
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(Duration::from_millis(1_500));
    studio.run_until(Some(&mut clocks), |_| {
        device.status().following == Following::Rolling
    });
    let mut recording = studio.session.record_events(PLAYED, ..).unwrap();

    let (mut shown, mut recorded) = (Vec::new(), Vec::new());
    for (index, latency) in [4_800, 4_800, 14_400, 14_400, 480, 480]
        .into_iter()
        .enumerate()
    {
        studio.session.patch(instrument(&ports, latency)).unwrap();
        studio.run(Duration::from_millis(300), Some(&mut clocks));
        let number = 60 + index as u8;
        studio.keyboard.play(press(number));
        shown.push(studio.position().beat.get());
        studio.run(Duration::from_millis(100), Some(&mut clocks));
        studio.keyboard.play(release(number));
        studio.run(Duration::from_millis(100), Some(&mut clocks));
        while let Some((beat, message)) = recording.try_next() {
            if (message.words()[0] >> 20) & 0xF == 9 {
                recorded.push(beat.get());
            }
        }
    }
    assert_eq!(recorded.len(), shown.len(), "{recorded:?} and {shown:?}");
    // 0.03 beat is 12 ms at the 150 beats per minute of the clock. Each latency is more.
    for (recorded, shown) in recorded.iter().zip(&shown) {
        assert!((recorded - shown).abs() < 0.03, "{recorded} and {shown}");
    }
}

/// The speakers of the test, on a clock that keeps to what they have rendered: the frame that
/// the test renders `d` after `epoch` is heard at `epoch + d`.
///
/// A device says what time its stream is at, and `tutti-audio-device` takes that for the time of
/// the call. A [`TestDevice`] says how far it has rendered, so a test that is halted would have
/// its sound heard that much later.
#[derive(Clone)]
struct SteadySpeakers {
    device: TestDevice,
    epoch: Instant,
    /// What the clock of `device` said at `epoch`.
    start: Arc<OnceLock<Duration>>,
}

impl SteadySpeakers {
    fn new(device: TestDevice, epoch: Instant) -> Self {
        Self {
            device,
            epoch,
            start: Arc::default(),
        }
    }
}

impl fmt::Display for SteadySpeakers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.device.fmt(f)
    }
}

impl OutputDevice for SteadySpeakers {
    fn output_id(&self) -> Option<DeviceId> {
        self.device.output_id()
    }

    fn output_config(&self, sample_rate: Option<SampleRate>) -> Result<StreamConfig, DeviceError> {
        self.device.output_config(sample_rate)
    }

    fn open_output<F: Float>(
        &self,
        config: StreamConfig,
        callback: OutputCallback<F>,
        reporter: Reporter,
    ) -> Result<Box<dyn Stream>, DeviceError> {
        let stream = self.device.open_output(config, callback, reporter)?;
        // The first opening is before anything is rendered.
        let start = *self.start.get_or_init(|| stream.now());
        Ok(Box::new(SteadyStream {
            stream,
            epoch: self.epoch,
            start,
        }))
    }
}

struct SteadyStream {
    stream: Box<dyn Stream>,
    epoch: Instant,
    start: Duration,
}

impl Stream for SteadyStream {
    fn play(&self) -> Result<(), DeviceError> {
        self.stream.play()
    }

    fn pause(&self) -> Result<(), DeviceError> {
        self.stream.pause()
    }

    fn now(&self) -> Duration {
        self.start + self.epoch.elapsed()
    }

    fn buffer_size(&self) -> Option<Samples> {
        self.stream.buffer_size()
    }
}

const CLIP: Key<ClipControls<TestSample>, TestId> = Key::new(TestId::Other(100));
/// What the ramp goes up from one frame to the next.
const STEP: f32 = 1.0 / 1_048_576.0;

/// The time code at beat 0 of a song that starts at midnight.
fn midnight() -> Labels {
    Labels {
        hours: 0,
        minutes: 0,
        seconds: 0,
        frames: 0,
    }
}

fn constant_tempo(tempo: f64) -> TempoMap {
    TempoMap::constant(Bpm::new(tempo).unwrap())
}

#[track_caller]
fn assert_near(value: f64, expected: f64, tolerance: f64) {
    assert!(
        (value - expected).abs() <= tolerance,
        "{value} is not near {expected}"
    );
}

#[track_caller]
fn assert_left_to_device(applied: Applied) {
    assert!(applied.is_finished());
    assert_eq!(applied.wait().unwrap(), ChangeResult::LeftToDevice);
}

#[test]
fn the_transport_starts_with_the_device_takes_its_tempo_and_stops_with_it() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    assert_eq!(device.status().following, Following::Armed);
    assert_eq!(studio.position().state, PlayState::Stopped);

    let mut clocks = studio.start_clock(Duration::from_millis(1_500));
    studio.run_until(Some(&mut clocks), |_| {
        device.status().following == Following::Rolling
    });
    studio.run_until(Some(&mut clocks), |studio| {
        (studio.position().tempo.get() - TEMPO).abs() < 3.0
    });
    assert_eq!(studio.position().state, PlayState::Playing);
    studio.assert_on_beat(&mut clocks);

    studio.play(real_time(RealTime::Stop));
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().state == PlayState::Stopped
    });
}

/// Behind a node with latency, the commands are placed that much later, and the song is still on
/// the beat of the device.
#[test]
fn the_latency_of_the_graph_is_counted_once() {
    let mut studio = Studio::new();
    let patch = (
        level_node(1, 0.0),
        delay_node(24_000),
        wire(level(1), DELAY),
        wire(DELAY, Speakers),
    );
    studio.session.patch(patch.into_patch()).unwrap();
    studio.run(10 * TICK, None);
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(Duration::from_millis(2_500));
    studio.run_until(Some(&mut clocks), |_| {
        device.status().following == Following::Rolling
    });
    studio.assert_on_beat(&mut clocks);
}

#[test]
fn a_stop_of_the_app_wins_until_it_plays_again() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(60 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().state == PlayState::Playing
    });

    // Its time is never reached: the device may not get there.
    let never = At::Beat(Beat::new(1_000.0));
    let stopped = studio.transport().stop(StopMode::Pause, never).unwrap();
    studio.run_until(Some(&mut clocks), |_| stopped.is_finished());
    assert_eq!(stopped.wait().unwrap(), ChangeResult::Applied);
    assert_eq!(device.status().following, Following::Disarmed);
    studio.play(real_time(RealTime::Start));
    studio.run(30 * TICK, Some(&mut clocks));
    assert_eq!(studio.position().state, PlayState::Stopped);

    assert_left_to_device(studio.transport().play(At::NextBlock).unwrap());
    let seek = studio.transport().seek(Beat::new(64.0), At::NextBlock);
    assert_left_to_device(seek.unwrap());
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().state == PlayState::Playing
    });
    assert!(studio.position().beat < Beat::new(32.0));
}

#[test]
fn a_stop_of_the_app_goes_where_its_mode_says() {
    let mut studio = Studio::new();
    studio
        .transport()
        .seek(Beat::new(8.0), At::NextBlock)
        .unwrap();
    studio.run(5 * TICK, None);
    let _device = studio.follow_clock();
    let mut clocks = studio.start_clock(60 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().beat < Beat::new(8.0)
    });
    let stop = studio
        .transport()
        .stop(StopMode::ReturnToStart, At::NextBlock);
    drop(stop.unwrap());
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().beat == Beat::ZERO
    });
}

#[test]
fn the_tempo_and_loop_of_the_app_are_back_when_the_following_ends() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport
        .set_tempo(constant_tempo(100.0), At::NextBlock)
        .unwrap();
    studio.run(5 * TICK, None);
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(60 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        (studio.position().tempo.get() - TEMPO).abs() < 3.0
    });

    let tempo = transport.set_tempo(constant_tempo(90.0), At::NextBlock);
    assert_left_to_device(tempo.unwrap());
    let bar = LoopRegion::new(Beat::ZERO, Beat::new(1.0));
    assert_left_to_device(transport.set_loop(bar, At::NextBlock).unwrap());
    // What could never take effect is still refused.
    assert!(transport.play(At::Beat(Beat::new(1.0))).is_err());

    drop(device);
    studio.run_until(None, |studio| studio.position().tempo.get() == 90.0);
    assert_eq!(studio.position().state, PlayState::Playing);
    // A beat and a half at 90 beats per minute, in a loop of one beat.
    transport.seek(Beat::ZERO, At::NextBlock).unwrap();
    studio.run(Duration::from_secs(1), None);
    let beat = studio.position().beat.get();
    assert!(beat < 1.0, "{beat}");
}

fn one_beat_loop() -> Option<LoopRegion> {
    LoopRegion::new(Beat::ZERO, Beat::new(1.0))
}

/// Plays on for more than a beat, and says whether the song stayed in a loop of one beat.
fn is_in_a_loop_of_one_beat(studio: &mut Studio) -> bool {
    studio.transport().seek(Beat::ZERO, At::NextBlock).unwrap();
    studio.run(Duration::from_secs(1), None);
    studio.position().beat < Beat::new(1.0)
}

/// The second follow comes while the transport has the device's tempo, and takes the app's from
/// the first.
#[test]
fn a_second_follow_keeps_the_tempo_and_loop_of_the_app() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport
        .set_tempo(constant_tempo(100.0), At::NextBlock)
        .unwrap();
    transport.set_loop(one_beat_loop(), At::NextBlock).unwrap();
    studio.run(5 * TICK, None);
    let first = studio.follow_clock();
    let mut clocks = studio.start_clock(10 * TICK);
    let second = studio.follow_clock();
    studio.run(10 * TICK, Some(&mut clocks));
    transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    drop(second);
    drop(first);
    transport.play(At::NextBlock).unwrap();
    studio.run_until(None, |studio| {
        studio.position().tempo.get() == 100.0 && studio.position().state == PlayState::Playing
    });
    assert!(is_in_a_loop_of_one_beat(&mut studio));
}

/// What the follower still has waiting when it is dropped does not undo what the app does next.
///
/// Nothing is rendered in between, so the tempo that the follower queued from the clocks is for a
/// later frame than what the app gives after the drop.
#[test]
fn a_tempo_given_after_a_drop_during_the_start_stays() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    // The clocks below are of the time since the follow.
    studio.pass(100 * TICK);
    for ago in (0..48).rev() {
        let at = studio.now() - CLOCK_PERIOD * ago;
        studio
            .keyboard
            .play_at(at, real_time(RealTime::TimingClock));
    }
    wait_until(|| device.status().tempo.is_some());
    drop(device);
    let tempo = studio
        .transport()
        .set_tempo(constant_tempo(90.0), At::NextBlock)
        .unwrap();
    studio.run_until(None, |_| tempo.is_finished());
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 90.0);
}

#[test]
fn a_tempo_that_waits_at_the_follow_is_kept() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport.play(At::NextBlock).unwrap();
    studio.run(5 * TICK, None);
    let at = At::Beat(Beat::new(2.0));
    let tempo = transport.set_tempo(constant_tempo(60.0), at).unwrap();
    let seek = transport.seek(Beat::new(16.0), at).unwrap();
    let device = studio.follow_clock();
    assert_left_to_device(tempo);
    assert_left_to_device(seek);
    // Past the beat that they waited for.
    studio.run(120 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 120.0);
    assert!(studio.position().beat < Beat::new(16.0));
    drop(device);
    studio.run_until(None, |studio| studio.position().tempo.get() == 60.0);
}

/// The queue has room for 32 commands. What the app gets back waits for room.
#[test]
fn the_tempo_is_given_back_when_the_queue_has_room() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport
        .set_tempo(constant_tempo(100.0), At::NextBlock)
        .unwrap();
    transport.play(At::NextBlock).unwrap();
    studio.run(5 * TICK, None);
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(60 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        (studio.position().tempo.get() - TEMPO).abs() < 3.0
    });
    // Meter changes wait for a beat three seconds ahead, and take all the room there is.
    let at = At::Beat(Beat::new(studio.position().beat.get() + 7.5));
    let meter = || transport.set_meter(MeterMap::default(), at);
    let waiting: Vec<_> = std::iter::from_fn(|| meter().ok()).collect();
    assert!(waiting.len() >= 28, "{}", waiting.len());
    drop(device);
    studio.run(30 * TICK, None);
    if !waiting[0].is_finished() {
        assert!((studio.position().tempo.get() - TEMPO).abs() < 3.0);
    }
    studio.run_until(None, |studio| studio.position().tempo.get() == 100.0);
}

#[test]
fn a_stop_that_a_full_queue_refuses_does_not_disarm() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let transport = studio.transport();
    let at = At::Beat(Beat::new(1_000.0));
    let meter = || transport.set_meter(MeterMap::default(), at);
    let waiting: Vec<_> = std::iter::from_fn(|| meter().ok()).collect();
    assert!(!waiting.is_empty());
    assert!(transport.stop(StopMode::Pause, At::NextBlock).is_err());
    assert_eq!(device.status().following, Following::Armed);
}

/// A stop of the device reaches the song although the app drops the handle at once.
#[test]
fn a_stop_of_the_device_stays_when_the_handle_is_dropped_at_once() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(30 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().state == PlayState::Playing
    });
    studio.play(real_time(RealTime::Stop));
    wait_until(|| device.status().following == Following::Armed);
    drop(device);
    studio.run_until(None, |studio| studio.position().state == PlayState::Stopped);
}

#[test]
fn a_play_of_the_app_takes_back_a_stop_of_the_follower() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(30 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().state == PlayState::Playing
    });
    studio.play(real_time(RealTime::Stop));
    wait_until(|| device.status().following == Following::Armed);
    drop(device);
    let play = studio.transport().play(At::NextBlock).unwrap();
    studio.run_until(None, |_| play.is_finished());
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().state, PlayState::Playing);
}

/// A frame that is rendered already means the next block too.
#[test]
fn a_play_at_a_passed_frame_takes_back_a_stop_of_the_follower() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(30 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().state == PlayState::Playing
    });
    studio.play(real_time(RealTime::Stop));
    wait_until(|| device.status().following == Following::Armed);
    drop(device);
    let play = studio.transport().play(At::Frame(Frame::ZERO)).unwrap();
    studio.run_until(None, |_| play.is_finished());
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().state, PlayState::Playing);
}

#[test]
fn a_stop_of_the_app_takes_back_a_play_of_the_follower() {
    let mut studio = Studio::new();
    let device = studio.follow_a_device_that_goes_on_from_beat_16();
    drop(device);
    let stop = studio
        .transport()
        .stop(StopMode::Stop, At::NextBlock)
        .unwrap();
    studio.run_until(None, |_| stop.is_finished());
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().state, PlayState::Stopped);
    assert!(studio.position().beat < Beat::new(16.0));
}

#[test]
fn a_seek_of_the_app_takes_back_a_seek_of_the_follower() {
    let mut studio = Studio::new();
    let device = studio.follow_a_device_that_goes_on_from_beat_16();
    drop(device);
    let seek = studio
        .transport()
        .seek(Beat::new(8.0), At::NextBlock)
        .unwrap();
    studio.run_until(None, |_| seek.is_finished());
    studio.run(20 * TICK, None);
    assert!(studio.position().beat < Beat::new(16.0));
    assert_eq!(studio.position().state, PlayState::Playing);
}

#[test]
fn a_stop_of_the_app_while_following_takes_back_a_seek_of_the_follower() {
    let mut studio = Studio::new();
    let _device = studio.follow_a_device_that_goes_on_from_beat_16();
    let stop = studio
        .transport()
        .stop(StopMode::Stop, At::NextBlock)
        .unwrap();
    studio.run_until(None, |_| stop.is_finished());
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().state, PlayState::Stopped);
    assert!(studio.position().beat < Beat::new(16.0));
}

/// A stop for a later beat comes after what the follower has waiting, which it needs to get there.
#[test]
fn a_later_stop_of_the_app_takes_nothing_back() {
    let mut studio = Studio::new();
    let device = studio.follow_a_device_that_goes_on_from_beat_16();
    drop(device);
    let at = At::Beat(Beat::new(16.5));
    let stop = studio.transport().stop(StopMode::Pause, at).unwrap();
    studio.run_until(None, |_| stop.is_finished());
    studio.run(5 * TICK, None);
    assert_eq!(studio.position().state, PlayState::Stopped);
    assert!(studio.position().beat >= Beat::new(16.0));
}

/// What a stop takes back makes room for it.
#[test]
fn a_stop_takes_the_room_of_what_it_takes_back() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    // A start from beat 0, where the transport is: the follower queues a play only.
    studio.play(real_time(RealTime::Start));
    studio.play(real_time(RealTime::TimingClock));
    wait_until(|| device.status().following == Following::Rolling);
    assert!(!studio.fill_the_queue(1_000.0).is_empty());
    studio
        .transport()
        .stop(StopMode::Pause, At::NextBlock)
        .unwrap();
}

/// Of two tempos the app gave, the one given last is the app's, also while the other one still
/// waits for its beat.
#[test]
fn the_tempo_given_last_is_given_back() {
    let later = At::Beat(Beat::new(16.0));
    for (first, second, expected) in [
        ((60.0, later), (90.0, At::NextBlock), 90.0),
        ((90.0, At::NextBlock), (60.0, later), 60.0),
    ] {
        for is_rendered_between in [true, false] {
            let mut studio = Studio::new();
            let transport = studio.transport();
            for (tempo, at) in [first, second] {
                transport.set_tempo(constant_tempo(tempo), at).unwrap();
            }
            if is_rendered_between {
                studio.run(5 * TICK, None);
            }
            let device = studio.follow_clock();
            drop(device);
            studio.run(10 * TICK, None);
            assert_eq!(studio.position().tempo.get(), expected);
        }
    }
}

#[test]
fn the_loop_given_last_is_given_back() {
    let later = At::Beat(Beat::new(16.0));
    for (first, second, expected) in [
        ((one_beat_loop(), later), (None, At::NextBlock), false),
        ((None, At::NextBlock), (one_beat_loop(), later), true),
    ] {
        let mut studio = Studio::new();
        let transport = studio.transport();
        transport.play(At::NextBlock).unwrap();
        for (region, at) in [first, second] {
            transport.set_loop(region, at).unwrap();
        }
        studio.run(5 * TICK, None);
        let device = studio.follow_clock();
        drop(device);
        assert_eq!(is_in_a_loop_of_one_beat(&mut studio), expected);
    }
}

/// A tempo given first, for a beat that has passed, is in force, and so it is the app's.
#[test]
fn a_tempo_that_took_effect_at_its_beat_is_given_back() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    let at = At::Beat(Beat::new(0.5));
    transport.set_tempo(constant_tempo(60.0), at).unwrap();
    transport
        .set_tempo(constant_tempo(90.0), At::NextBlock)
        .unwrap();
    transport.play(At::NextBlock).unwrap();
    studio.run_until(None, |studio| studio.position().tempo.get() == 60.0);
    let device = studio.follow_clock();
    drop(device);
    studio.run(10 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 60.0);
}

/// Nothing ends while the song stops, so there is nothing to try again, and nothing to poll for.
#[test]
fn a_stopped_session_with_a_full_queue_is_not_polled_all_the_time() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    studio.run(5 * TICK, None);
    let waiting = studio.fill_the_queue(1_000.0);
    drop(device);
    studio.run(20 * TICK, None);
    assert!(!waiting[0].is_finished());
    let now = studio.now();
    let next = studio.driver.poll(now).unwrap();
    assert!(next - now > TICK, "{:?}", next - now);
}

/// Sets 30 beats per minute and a loop that is long enough at that tempo, and at no tempo of the
/// device. Then follows the device until it has its tempo.
fn follow_from_a_short_loop(studio: &mut Studio) -> FollowedDevice {
    let transport = studio.transport();
    transport
        .set_tempo(constant_tempo(30.0), At::NextBlock)
        .unwrap();
    studio.run(5 * TICK, None);
    // 960 frames at 30 beats per minute and 192 at 150, with blocks of 512. Far ahead, where
    // the song has the tempo of the device only.
    let short = LoopRegion::new(Beat::new(1_000.0), Beat::new(1_000.01));
    transport.set_loop(short, At::NextBlock).unwrap();
    studio.run(5 * TICK, None);
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(30 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().tempo.get() > 100.0
    });
    device
}

#[test]
fn a_loop_too_short_for_the_tempo_of_the_device_is_given_back_after_the_tempo() {
    let mut studio = Studio::new();
    drop(follow_from_a_short_loop(&mut studio));
    studio.run(30 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 30.0);
    studio
        .transport()
        .seek(Beat::new(1_000.0), At::NextBlock)
        .unwrap();
    studio.run(30 * TICK, None);
    assert!(studio.position().beat <= Beat::new(1_000.01));
}

/// The loop that waits for the tempo does not undo what the app gives meanwhile.
#[test]
fn a_loop_of_the_app_wins_over_the_one_that_waits_to_be_given_back() {
    let mut studio = Studio::new();
    drop(follow_from_a_short_loop(&mut studio));
    studio.transport().set_loop(None, At::NextBlock).unwrap();
    studio.run(30 * TICK, None);
    studio
        .transport()
        .seek(Beat::new(1_000.0), At::NextBlock)
        .unwrap();
    studio.run(30 * TICK, None);
    assert!(studio.position().beat > Beat::new(1_000.02));
}

/// A loop that the app gave while following can be too short at its own tempo. It is refused
/// for good once that tempo is back, and does not come back at a slower one.
#[test]
fn a_loop_too_short_for_the_tempo_of_the_app_is_dropped() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport
        .set_tempo(constant_tempo(300.0), At::NextBlock)
        .unwrap();
    transport.play(At::NextBlock).unwrap();
    studio.run(5 * TICK, None);
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(30 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().tempo.get() < 200.0
    });
    // 768 frames at 150 beats per minute and 384 at 300, with blocks of 512. Far ahead, where
    // the song has the tempo of the device only.
    let start = Beat::new(1_000.0);
    let short = LoopRegion::new(start, Beat::new(1_000.04));
    assert_left_to_device(transport.set_loop(short, At::NextBlock).unwrap());
    drop(device);
    studio.run(30 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 300.0);
    transport
        .set_tempo(constant_tempo(60.0), At::NextBlock)
        .unwrap();
    studio.run(30 * TICK, None);
    transport.seek(start, At::NextBlock).unwrap();
    studio.run(30 * TICK, None);
    assert!(studio.position().beat > Beat::new(1_000.1));
}

/// The restore still waits when the next follower comes, and does not take the song from it.
#[test]
fn a_second_follow_takes_back_what_waits_to_be_given_back() {
    let mut studio = Studio::new();
    let (first, _) = studio.follow_from_100_to_the_device();
    drop(first);
    let second = studio.follow_clock();
    studio.run(10 * TICK, None);
    assert!((studio.position().tempo.get() - TEMPO).abs() < 3.0);
    drop(second);
    studio.run_until(None, |studio| studio.position().tempo.get() == 100.0);
}

/// What the app gives after a drop wins over the restore that it follows, also when a follower
/// takes both.
#[test]
fn a_tempo_given_after_a_restore_wins_at_the_next_follow() {
    let mut studio = Studio::new();
    let (first, _) = studio.follow_from_100_to_the_device();
    drop(first);
    studio
        .transport()
        .set_tempo(constant_tempo(90.0), At::NextBlock)
        .unwrap();
    let second = studio.follow_clock();
    drop(second);
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 90.0);
}

/// Without a sound card the position shows the last command for the next block at once. A seek
/// that is left to the device leaves a stop that still waits shown.
#[test]
fn a_command_left_to_the_device_leaves_a_waiting_stop_shown_without_a_card() {
    let mut studio = Studio::new();
    let patch = (delay_node(24_000), wire(DELAY, Speakers));
    studio.session.patch(patch.into_patch()).unwrap();
    let transport = studio.transport();
    transport.play(At::NextBlock).unwrap();
    studio.run(80 * TICK, None);
    let _device = studio.follow_clock();
    studio.speakers.unplug();
    studio.run(5 * TICK, None);
    assert_eq!(transport.position().state, PlayState::Playing);

    transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    assert_eq!(transport.position().state, PlayState::Stopped);
    let seek = transport.seek(Beat::new(8.0), At::NextBlock).unwrap();
    assert_eq!(seek.wait().unwrap(), ChangeResult::LeftToDevice);
    assert_eq!(transport.position().state, PlayState::Stopped);
}

/// The restore was queued behind more latency than the graph has when the next follower comes.
#[test]
fn a_second_follow_after_a_latency_drop_takes_back_what_waits() {
    let mut studio = Studio::new();
    let patch = (
        level_node(1, 0.0),
        delay_node(24_000),
        wire(level(1), DELAY),
        wire(DELAY, Speakers),
    );
    studio.session.patch(patch.into_patch()).unwrap();
    studio.run(10 * TICK, None);
    let (first, _) = studio.follow_from_100_to_the_device();
    drop(first);
    studio.session.patch(delay_node(0)).unwrap();
    studio.run(5 * TICK, None);
    let second = studio.follow_clock();
    studio.run(10 * TICK, None);
    drop(second);
    studio.run(80 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 100.0);
    studio.transport().play(At::NextBlock).unwrap();
    assert!(is_in_a_loop_of_one_beat(&mut studio));
}

/// The restore is too near to be cancelled at the second follow, and can be again at the third.
#[test]
fn a_tempo_given_while_following_wins_over_an_older_restore() {
    let mut studio = Studio::new();
    let patch = (
        level_node(1, 0.0),
        delay_node(24_000),
        wire(level(1), DELAY),
        wire(DELAY, Speakers),
    );
    studio.session.patch(patch.into_patch()).unwrap();
    studio.run(10 * TICK, None);
    let (first, _) = studio.follow_from_100_to_the_device();
    drop(first);
    studio.run(5 * TICK, None);
    let second = studio.follow_clock();
    let transport = studio.transport();
    assert_left_to_device(
        transport
            .set_tempo(constant_tempo(90.0), At::NextBlock)
            .unwrap(),
    );
    studio.session.patch(delay_node(0)).unwrap();
    studio.run(5 * TICK, None);
    let third = studio.follow_clock();
    drop((second, third));
    studio.run(80 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 90.0);
}

/// The queue has no room for the restore when the next follower comes.
#[test]
fn a_second_follow_keeps_what_could_not_be_given_back_yet() {
    let mut studio = Studio::new();
    let (first, _) = studio.follow_from_100_to_the_device();
    // Three seconds ahead.
    let waiting = studio.fill_the_queue(studio.position().beat.get() + 7.5);
    drop(first);
    let second = studio.follow_clock();
    studio.run_until(None, |_| waiting[0].is_finished());
    drop(second);
    studio.run_until(None, |studio| studio.position().tempo.get() == 100.0);
    assert!(is_in_a_loop_of_one_beat(&mut studio));
}

/// A stop can take back more than it takes room for. A tempo that the app gives into that room is
/// not undone by the one that waits to be given back.
#[test]
fn a_tempo_of_the_app_wins_over_the_one_that_waits_for_room() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport
        .set_tempo(constant_tempo(100.0), At::NextBlock)
        .unwrap();
    studio.run(5 * TICK, None);
    let device = studio.follow_a_device_that_goes_on_from_beat_16();
    assert!(!studio.fill_the_queue(1_000.0).is_empty());
    drop(device);
    transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    transport
        .set_tempo(constant_tempo(90.0), At::NextBlock)
        .unwrap();
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 90.0);
}

#[test]
fn a_silent_device_stops_the_transport_after_the_freewheel() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(60 * TICK);
    studio.run_until(Some(&mut clocks), |_| {
        device.status().following == Following::Rolling
    });
    studio.run(50 * TICK, None);
    let following = device.status().following;
    let state = studio.position().state;
    // Half a second of silence, and the freewheel is a second long.
    assert!(matches!(following, Following::Freewheeling { .. }));
    assert_eq!(state, PlayState::Playing);
    studio.run_until(None, |studio| studio.position().state == PlayState::Stopped);
    assert_eq!(device.status().following, Following::Armed);
}

#[test]
fn a_device_that_is_back_is_followed_again() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let _clocks = studio.start_clock(50 * TICK);
    studio.keyboard.unplug();
    wait_until(|| device.open_port().is_none());
    studio.run_until(None, |studio| studio.position().state == PlayState::Stopped);

    studio.keyboard.plug_in();
    wait_until(|| device.open_port().is_some());
    let mut clocks = studio.start_clock(50 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        device.status().following == Following::Rolling
            && studio.position().state == PlayState::Playing
    });
}

/// A port that closed loses the device at once, and what it sends once it is back has no place
/// in the song until it starts again.
#[test]
fn clocks_with_no_start_after_the_port_came_back_are_not_followed() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(60 * TICK);
    studio.run_until(Some(&mut clocks), |_| {
        device.status().following == Following::Rolling
    });
    studio.keyboard.unplug();
    wait_until(|| device.open_port().is_none());
    studio.keyboard.plug_in();
    wait_until(|| device.open_port().is_some());
    let mut clocks = Sending::clocks();
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().state == PlayState::Stopped
    });
    assert_eq!(device.status().following, Following::Armed);
}

#[test]
fn the_newest_follow_wins() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport
        .set_tempo(constant_tempo(100.0), At::NextBlock)
        .unwrap();
    studio.run(5 * TICK, None);
    let first = studio.follow_clock();
    let _clocks = studio.start_clock(50 * TICK);
    let second = studio.follow_clock();
    assert_eq!(first.status().following, Following::Disarmed);
    let mut clocks = studio.start_clock(50 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        second.status().following == Following::Rolling
            && (studio.position().tempo.get() - TEMPO).abs() < 3.0
    });
    // The first one, which still listens, is not heard twice.
    studio.run(20 * TICK, Some(&mut clocks));
    assert_near(studio.position().tempo.get(), TEMPO, 3.0);

    drop(first);
    assert_eq!(second.status().following, Following::Rolling);
    assert_left_to_device(transport.seek(Beat::ZERO, At::NextBlock).unwrap());
    drop(second);
    studio.run_until(None, |studio| studio.position().tempo.get() == 100.0);
}

/// The message itself steps, so that a start does not wait for the next poll of the driver.
#[test]
fn a_message_reaches_the_transport_before_the_driver_is_polled() {
    let mut studio = Studio::new();
    let _device = studio.follow(FollowConfig::time_code(&port(1), midnight()));
    studio.run(10 * TICK, None);
    let time = TimeCode::from_frame_count(50, Rate::Fps25);
    let message = UniversalRealTime::MidiTimeCode(TimeCodeMessage::FullMessage(time));
    for packet in system_exclusive(Universal::RealTime(message)) {
        studio.play(packet);
    }
    // Only the speakers render from here on.
    let mut buffers = 0;
    while (studio.position().beat.get() - 4.0).abs() > 0.001 {
        assert!(buffers < 300, "no command came");
        studio.render();
        buffers += 1;
    }
}

#[test]
fn the_driver_is_polled_every_10_ms_while_following() {
    let mut studio = Studio::new();
    studio.run(20 * TICK, None);
    let next_poll_is_soon = |studio: &mut Studio| {
        let now = studio.now();
        let next = studio.driver.poll(now).unwrap();
        next - now <= TICK
    };
    assert!(!next_poll_is_soon(&mut studio));
    let device = studio.follow_clock();
    assert!(next_poll_is_soon(&mut studio));
    drop(device);
    studio.run(20 * TICK, None);
    assert!(!next_poll_is_soon(&mut studio));
}

/// Equal devices have the same identity. One of them is listened to, so that their clocks are not
/// mixed, and the other takes over when it is gone.
#[test]
fn one_of_two_equal_devices_is_followed() {
    let mut studio = Studio::new();
    let equal = |number| {
        let mut equal = port(1);
        equal.id = PortId::from(number);
        equal
    };
    studio.keyboard.list(vec![equal(1), equal(2)]);
    let device = studio.follow_clock();
    studio.run(10 * TICK, None);
    assert_eq!(studio.keyboard.inputs().len(), 1);

    let first = device.open_port().unwrap().id;
    let other = if first == PortId::from(1) { 2 } else { 1 };
    studio.keyboard.list(vec![equal(other)]);
    wait_until(|| device.open_port().is_some_and(|port| port.id != first));
    assert_eq!(studio.keyboard.inputs().len(), 1);
    let mut clocks = studio.start_clock(50 * TICK);
    studio.run_until(Some(&mut clocks), |_| {
        device.status().following == Following::Rolling
    });
}

#[test]
fn a_port_that_cannot_be_opened_is_reported() {
    let mut studio = Studio::new();
    studio.keyboard.0.lock().busy = Some(port(1).id);
    let config = FollowConfig::midi_clock(&port(1));
    let device = studio.transport().follow(&studio.ports, config);
    wait_until(|| !device.ports_not_opened().is_empty());
    assert!(device.open_port().is_none());
    assert!(!matches!(
        device.state(),
        Some(MidiConnectionState::Ended(_))
    ));
    studio.run(5 * TICK, None);
}

#[test]
fn time_code_places_the_song() {
    let mut studio = Studio::new();
    let start = Labels {
        hours: 0,
        minutes: 0,
        seconds: 1,
        frames: 0,
    };
    let _device = studio.follow(FollowConfig::time_code(&port(1), start));
    // Three seconds, so two seconds into the song: four beats at 120 beats per minute.
    let time = TimeCode::from_frame_count(75, Rate::Fps25);
    let message = UniversalRealTime::MidiTimeCode(TimeCodeMessage::FullMessage(time));
    for packet in system_exclusive(Universal::RealTime(message)) {
        studio.play(packet);
    }
    studio.run_until(None, |studio| {
        (studio.position().beat.get() - 4.0).abs() < 0.001
    });
    assert_eq!(studio.position().state, PlayState::Stopped);
}

#[test]
fn a_tempo_is_heard_while_time_code_is_followed() {
    let mut studio = Studio::new();
    let device = studio.follow(FollowConfig::time_code(&port(1), midnight()));
    let time = TimeCode::from_frame_count(50, Rate::Fps25);
    let message = UniversalRealTime::MidiTimeCode(TimeCodeMessage::FullMessage(time));
    for packet in system_exclusive(Universal::RealTime(message)) {
        studio.play(packet);
    }
    studio.run_until(None, |studio| {
        (studio.position().beat.get() - 4.0).abs() < 0.001
    });

    // Two seconds are two beats at 60 beats per minute. Its time is never reached.
    let never = At::Beat(Beat::new(1_000.0));
    let tempo = studio
        .transport()
        .set_tempo(constant_tempo(60.0), never)
        .unwrap();
    studio.run_until(None, |_| tempo.is_finished());
    assert_eq!(tempo.wait().unwrap(), ChangeResult::Applied);
    assert_eq!(studio.position().tempo.get(), 60.0);
    // The move to the new beat is the follower's next step.
    studio.run_until(None, |studio| {
        (studio.position().beat.get() - 2.0).abs() < 0.001
    });

    drop(device);
    studio.run(10 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 60.0);
}

#[test]
fn time_code_rolls_until_a_nak_says_it_stopped() {
    let mut studio = Studio::new();
    let mut config = FollowConfig::time_code(&port(1), midnight());
    config.follow.settings.freewheel = Freewheel::Unlimited;
    let device = studio.follow(config);
    let mut quarter_frames = Sending::quarter_frames();
    studio.run(100 * TICK, Some(&mut quarter_frames));
    studio.run_until(Some(&mut quarter_frames), |studio| {
        device.status().following == Following::Rolling
            && studio.position().state == PlayState::Playing
    });
    studio.assert_on_beat(&mut quarter_frames);

    let nak = Handshake {
        flag: HandshakeFlag::Nak,
        packet: U7::new(0).unwrap(),
    };
    let nak = NonRealTime::SampleDump(SampleDumpMessage::Handshake(nak));
    for packet in system_exclusive(Universal::NonRealTime(nak)) {
        studio.play(packet);
    }
    studio.run_until(None, |studio| studio.position().state == PlayState::Stopped);
}

#[test]
fn an_offline_session_follows_nothing() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let (session, mut offline) = session();
    let config = FollowConfig::midi_clock(&port(1));
    let device = session.transport().follow(&ports, config);
    assert_eq!(device.status().following, Following::Disarmed);
    assert!(device.open_port().is_none());
    assert!(keyboard.inputs().is_empty());
    let played = session.transport().play(At::NextBlock).unwrap();
    offline.render(tutti_session::tutti_graph::Samples::new(64), |_| {});
    assert_eq!(played.wait().unwrap(), ChangeResult::Applied);
}

#[test]
fn a_closed_session_follows_nothing() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let Studio {
        session,
        driver,
        keyboard: _keyboard,
        ports,
        ..
    } = studio;
    drop(driver);
    assert!(device.open_port().is_none());
    assert_eq!(device.status().following, Following::Disarmed);
    let config = FollowConfig::midi_clock(&port(1));
    let late = session.transport().follow(&ports, config);
    assert_eq!(late.status().following, Following::Disarmed);
    assert!(late.open_port().is_none());
}

#[test]
fn a_closed_session_reports_no_refused_port() {
    let studio = Studio::new();
    studio.keyboard.0.lock().busy = Some(port(1).id);
    let config = FollowConfig::midi_clock(&port(1));
    let device = studio.transport().follow(&studio.ports, config);
    wait_until(|| !device.ports_not_opened().is_empty());
    drop(studio.driver);
    assert!(device.ports_not_opened().is_empty());
}

#[test]
fn a_clip_has_no_jump_under_a_steady_clock() {
    let mut studio = Studio::new();
    studio.patch_ramp();
    let _device = studio.follow_clock();
    let mut clocks = studio.start_clock(10 * TICK);
    studio.assert_ramp_without_jumps(&mut clocks);
}

#[test]
fn a_clip_has_no_jump_under_a_clock_that_gets_faster() {
    let mut studio = Studio::new();
    studio.patch_ramp();
    let device = studio.follow_clock();
    studio.play(real_time(RealTime::Start));
    let mut clocks = Sending::quickening_clocks();
    studio.assert_ramp_without_jumps(&mut clocks);
    assert_eq!(device.status().following, Following::Rolling);
    assert!(studio.position().tempo.get() > TEMPO + 3.0);
    studio.assert_on_beat(&mut clocks);
}

/// A packet says when it came, and the follower steps at that time. The driver, which has its own
/// steps, may have been polled with a later time by then, or not yet with that one.
#[test]
fn packets_that_step_out_of_order_with_the_driver_do_no_harm() {
    let delivered = [(3 * TICK, Duration::ZERO), (Duration::ZERO, 3 * TICK)];
    for (late, early) in delivered {
        let mut studio = Studio::new();
        studio.patch_ramp();
        // So far behind the program that a packet can be of a time that is still to come.
        thread::sleep(early);
        let device = follow_and_control(&mut studio, controlling());
        assert_left_to_device(studio.transport().play(At::NextBlock).unwrap());
        run_until_sent(&mut studio, &[DEFERRED_PLAY]);
        studio.play(real_time(RealTime::Start));
        let mut clocks = Sending::clocks();
        clocks.late = late;
        clocks.early = early;
        studio.run(50 * TICK, Some(&mut clocks));
        studio.assert_ramp_without_jumps(&mut clocks);
        let status = device.status();
        assert_eq!(status.following, Following::Rolling);
        assert_eq!(status.slips, 0);
        studio.assert_on_beat(&mut clocks);
        assert_eq!(sent(&studio), [Ump::masked(DEFERRED_PLAY)]);
    }
}

#[test]
fn a_clip_has_no_jump_under_time_code() {
    let mut studio = Studio::new();
    studio.patch_ramp();
    let _device = studio.follow(FollowConfig::time_code(&port(1), midnight()));
    let mut quarter_frames = Sending::quarter_frames();
    studio.assert_ramp_without_jumps(&mut quarter_frames);
}

#[test]
fn the_device_is_followed_again_after_the_sound_card_was_lost() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(60 * TICK);
    studio.run_until(Some(&mut clocks), |_| {
        device.status().following == Following::Rolling
    });
    studio.speakers.unplug();
    studio.run(100 * TICK, Some(&mut clocks));
    studio.speakers.plug_in();
    let played = studio.heard.len();
    studio.run_until(Some(&mut clocks), |studio| studio.heard.len() > played);
    // Time to find the place again.
    studio.run(150 * TICK, Some(&mut clocks));
    assert_eq!(device.status().following, Following::Rolling);
    assert_eq!(studio.position().state, PlayState::Playing);
    studio.assert_on_beat(&mut clocks);
}

/// MIDI Machine Control of all devices: Deferred Play and Stop, each in one packet.
const DEFERRED_PLAY: [u32; 4] = [0x3004_7F7F, 0x0603_0000, 0, 0];
const STOP: [u32; 4] = [0x3004_7F7F, 0x0601_0000, 0, 0];

/// What to follow the clock of the keyboard with, and to send it commands.
fn controlling() -> FollowConfig {
    let mut config = FollowConfig::midi_clock(&port(1));
    config.follow.control = Some(MachineControl::new(
        Recipient::AllCall,
        Group::MIN,
        Rate::Fps25,
    ));
    config
}

/// What the outputs of the keyboard were sent.
fn sent(studio: &Studio) -> Vec<Ump> {
    let received = studio.keyboard.received();
    received.into_iter().map(|(_, packet)| packet).collect()
}

#[track_caller]
fn run_until_sent(studio: &mut Studio, words: &[[u32; 4]]) {
    let packets: Vec<_> = words.iter().map(|words| Ump::masked(*words)).collect();
    studio.run_until(None, |studio| sent(studio).len() >= packets.len());
    assert_eq!(sent(studio), packets);
}

/// Follows the keyboard, which has an output, as `config` says, and waits until both are open.
fn follow_and_control(studio: &mut Studio, config: FollowConfig) -> FollowedDevice {
    studio.keyboard.list(vec![port(1), output_port(1)]);
    let device = studio.follow(config);
    wait_until(|| device.open_control_port().is_some());
    device
}

#[test]
fn the_device_is_asked_to_play_stop_and_locate() {
    let mut studio = Studio::new();
    let _device = follow_and_control(&mut studio, controlling());
    let transport = studio.transport();
    assert_left_to_device(transport.play(At::NextBlock).unwrap());
    run_until_sent(&mut studio, &[DEFERRED_PLAY]);
    drop(transport.stop(StopMode::Pause, At::NextBlock).unwrap());
    run_until_sent(&mut studio, &[DEFERRED_PLAY, STOP]);
    // Beat 4 is 16 sixteenths: a Song Position Pointer.
    assert_left_to_device(transport.seek(Beat::new(4.0), At::NextBlock).unwrap());
    let pointer = [0x10F2_1000, 0, 0, 0];
    run_until_sent(&mut studio, &[DEFERRED_PLAY, STOP, pointer]);
}

/// With time code the device is told the time that the app's tempo map has at the beat.
#[test]
fn the_device_is_told_where_to_go_in_time_code() {
    let mut studio = Studio::new();
    let mut config = FollowConfig::time_code(&port(1), midnight());
    config.follow.control = controlling().follow.control;
    let _device = follow_and_control(&mut studio, config);
    // The rate of the device is read from its time code.
    let mut quarter_frames = Sending::quarter_frames();
    studio.run(30 * TICK, Some(&mut quarter_frames));
    drop(
        studio
            .transport()
            .stop(StopMode::Pause, At::NextBlock)
            .unwrap(),
    );
    let seek = studio.transport().seek(Beat::new(4.0), At::NextBlock);
    assert_left_to_device(seek.unwrap());
    // Locate to 00:00:02:00 at 25 frames a second: beat 4 at the app's 120 beats per minute.
    let locate = [
        [0x3016_7F7F, 0x0644_0601, 0, 0],
        [0x3035_2000, 0x0200_0000, 0, 0],
    ];
    run_until_sent(&mut studio, &[STOP, locate[0], locate[1]]);
}

#[test]
fn the_port_for_commands_can_be_chosen() {
    let mut studio = Studio::new();
    studio
        .keyboard
        .list(vec![port(1), output_port(1), output_port(2)]);
    let mut config = controlling();
    config.control_output = Some(MidiOutputConfig::port(&output_port(2)));
    let device = studio.follow(config);
    wait_until(|| device.open_control_port().is_some());
    assert_left_to_device(studio.transport().play(At::NextBlock).unwrap());
    studio.run_until(None, |studio| !studio.keyboard.received().is_empty());
    let play = (PortId::from(102), Ump::masked(DEFERRED_PLAY));
    assert_eq!(studio.keyboard.received(), [play]);
}

#[test]
fn a_device_with_no_output_says_that_the_port_for_commands_is_missing() {
    let mut studio = Studio::new();
    let mut events = studio.session.events();
    let device = studio.follow(controlling());
    let start = Instant::now();
    let mut is_missing = false;
    while !is_missing {
        // It only guards a hang.
        assert!(start.elapsed() < Duration::from_secs(30), "it takes long");
        is_missing = std::iter::from_fn(|| events.try_next())
            .any(|event| matches!(event, Event::ControlledDevice(MidiOutputEvent::Missing)));
        thread::sleep(Duration::from_millis(1));
    }
    assert!(device.open_control_port().is_none());
    assert!(matches!(
        device.control_state(),
        Some(MidiConnectionState::Lost(_))
    ));
}

/// An app may drop the handle as soon as it has given its stop.
#[test]
fn what_is_due_when_the_handle_is_dropped_is_still_sent() {
    let mut studio = Studio::new();
    let device = follow_and_control(&mut studio, controlling());
    drop(
        studio
            .transport()
            .stop(StopMode::Pause, At::NextBlock)
            .unwrap(),
    );
    drop(device);
    run_until_sent(&mut studio, &[STOP]);
}

/// The app's loop polls the driver, so nothing is sent between the command and the next
/// `follow`.
#[test]
fn what_is_due_when_the_app_follows_again_is_sent_first() {
    let commands: [fn(&TransportControls); 2] = [
        |transport| drop(transport.stop(StopMode::Pause, At::NextBlock).unwrap()),
        |transport| drop(transport.play(At::NextBlock).unwrap()),
    ];
    for (command, words) in commands.into_iter().zip([STOP, DEFERRED_PLAY]) {
        for is_dropped_first in [true, false] {
            let mut studio = Studio::new();
            let first = follow_and_control(&mut studio, controlling());
            command(&studio.transport());
            // Kept, or dropped before the next `follow`.
            let kept = if is_dropped_first {
                drop(first);
                None
            } else {
                Some(first)
            };
            let _second = studio.transport().follow(&studio.ports, controlling());
            run_until_sent(&mut studio, &[words]);
            drop(kept);
        }
    }
}

/// Each message goes to the output that it was asked on, in the order of the app, and the output
/// is closed once it has its message.
#[test]
fn what_was_asked_of_an_earlier_follow_goes_to_its_output() {
    let mut studio = Studio::new();
    studio.keyboard.list(vec![
        port(1),
        output_port(1),
        output_port(2),
        output_port(3),
    ]);
    let choose = |number| {
        let mut config = controlling();
        config.control_output = Some(MidiOutputConfig::port(&output_port(number)));
        config
    };
    let follow = |studio: &mut Studio, number| {
        let device = studio.follow(choose(number));
        wait_until(|| device.open_control_port().is_some());
        device
    };
    let transport = studio.transport();
    let first = follow(&mut studio, 1);
    assert_left_to_device(transport.play(At::NextBlock).unwrap());
    drop(first);
    // Without a poll of the driver, which `Studio::follow` does not make either.
    let second = follow(&mut studio, 2);
    drop(transport.stop(StopMode::Pause, At::NextBlock).unwrap());
    drop(second);
    let _third = follow(&mut studio, 3);
    assert_left_to_device(transport.play(At::NextBlock).unwrap());
    studio.run_until(None, |studio| studio.keyboard.received().len() >= 3);
    let sent_to = |number: u64, words| (PortId::from(100 + number), Ump::masked(words));
    assert_eq!(
        studio.keyboard.received(),
        [
            sent_to(1, DEFERRED_PLAY),
            sent_to(2, STOP),
            sent_to(3, DEFERRED_PLAY)
        ]
    );
    let closings = |number| studio.keyboard.closings(output_port(number).id);
    wait_until(|| closings(1) == 1 && closings(2) == 1);
    assert_eq!(closings(3), 0);
}

/// The earlier output is not waited for: what it refuses is lost, and counted.
#[test]
fn a_port_of_an_earlier_follow_that_takes_nothing_holds_nothing_up() {
    let mut studio = Studio::new();
    studio
        .keyboard
        .list(vec![port(1), output_port(1), output_port(2)]);
    let choose = |number| {
        let mut config = controlling();
        config.control_output = Some(MidiOutputConfig::port(&output_port(number)));
        config
    };
    let first = studio.follow(choose(1));
    wait_until(|| first.open_control_port().is_some());
    studio.keyboard.0.lock().full = Some(output_port(1).id);
    let transport = studio.transport();
    assert_left_to_device(transport.play(At::NextBlock).unwrap());
    let second = studio.follow(choose(2));
    wait_until(|| second.open_control_port().is_some());
    drop(transport.stop(StopMode::Pause, At::NextBlock).unwrap());
    run_until_sent(&mut studio, &[STOP]);
    assert_eq!(second.follower_losses().messages, Losses::refused(1));
}

/// The app's tempo and loop come back only once something is rendered, but the device has been
/// told all by then.
#[test]
fn the_port_for_commands_is_closed_without_a_sound_card() {
    let mut studio = Studio::new();
    let device = follow_and_control(&mut studio, controlling());
    studio.speakers.unplug();
    studio.run(5 * TICK, None);
    drop(
        studio
            .transport()
            .stop(StopMode::Pause, At::NextBlock)
            .unwrap(),
    );
    let output = output_port(1).id;
    assert_eq!(studio.keyboard.closings(output), 0);
    drop(device);
    run_until_sent(&mut studio, &[STOP]);
    studio.run_until(None, |studio| studio.keyboard.closings(output) == 1);
}

/// The driver has not yet said that the message is sent, so the newer `follow` would take it for
/// one that is still due.
#[test]
fn a_follow_while_a_message_is_being_sent_does_not_send_it_again() {
    let mut studio = Studio::new();
    let _first = follow_and_control(&mut studio, controlling());
    let transport = studio.transport();
    let (has_begun, begun) = channel();
    let (go_on, waits) = channel();
    studio.keyboard.0.lock().held_send = Some(HeldSend {
        has_begun,
        go_on: waits,
    });
    assert_left_to_device(transport.play(At::NextBlock).unwrap());
    let ports = studio.ports.clone();
    let second = thread::scope(|scope| {
        let following = scope.spawn(move || {
            begun.recv().unwrap();
            let (is_done, done) = channel();
            let following = thread::spawn(move || {
                let device = transport.follow(&ports, controlling());
                let _ = is_done.send(());
                device
            });
            // It waits for the driver, which waits here: after a while the send goes on.
            let _ = done.recv_timeout(Duration::from_millis(200));
            drop(go_on);
            following.join().unwrap()
        });
        studio.run(TICK, None);
        following.join().unwrap()
    });
    wait_until(|| second.open_control_port().is_some());
    studio.run(5 * TICK, None);
    assert_eq!(sent(&studio), [Ump::masked(DEFERRED_PLAY)]);
}

/// The port is not missing then, so what is due waits for it.
#[test]
fn a_play_asked_while_the_port_for_commands_is_opening_is_sent_once_it_is_open() {
    let mut studio = Studio::new();
    studio.keyboard.list(vec![port(1), output_port(1)]);
    let outputs = Arc::clone(&studio.keyboard.1);
    let held = outputs.lock();
    let device = studio.transport().follow(&studio.ports, controlling());
    assert_left_to_device(studio.transport().play(At::NextBlock).unwrap());
    studio.run(5 * TICK, None);
    assert!(device.open_control_port().is_none());
    drop(held);
    run_until_sent(&mut studio, &[DEFERRED_PLAY]);
    assert_eq!(device.follower_losses().messages, Losses::ZERO);
}

/// A device does not start when its port has room again long after the app let it go.
#[test]
fn what_the_port_refuses_when_the_following_ends_is_lost_and_counted() {
    let mut studio = Studio::new();
    // It has no output, and goes on counting.
    let earlier = studio.follow(FollowConfig::midi_clock(&port(1)));
    let device = follow_and_control(&mut studio, controlling());
    studio.speakers.unplug();
    studio.run(5 * TICK, None);
    let output = output_port(1).id;
    studio.keyboard.0.lock().full = Some(output);
    drop(studio.transport().play(At::NextBlock).unwrap());
    drop(device);
    studio.run_until(None, |studio| studio.keyboard.closings(output) == 1);
    assert_eq!(earlier.follower_losses().messages, Losses::refused(1));
    studio.keyboard.0.lock().full = None;
    studio.run(50 * TICK, None);
    assert_eq!(sent(&studio), []);
}

#[test]
fn what_is_due_when_the_driver_ends_is_still_sent() {
    let mut studio = Studio::new();
    let device = follow_and_control(&mut studio, controlling());
    drop(
        studio
            .transport()
            .stop(StopMode::Pause, At::NextBlock)
            .unwrap(),
    );
    let Studio {
        driver,
        keyboard,
        session: _session,
        ports: _ports,
        ..
    } = studio;
    drop(driver);
    drop(device);
    wait_until(|| !keyboard.received().is_empty());
    let stop = (PortId::from(101), Ump::masked(STOP));
    assert_eq!(keyboard.received(), [stop]);
}

#[test]
fn a_loop_that_cannot_be_given_back_is_an_event() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport
        .set_tempo(constant_tempo(300.0), At::NextBlock)
        .unwrap();
    transport.play(At::NextBlock).unwrap();
    studio.run(5 * TICK, None);
    let mut events = studio.session.events();
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(30 * TICK);
    studio.run_until(Some(&mut clocks), |studio| {
        studio.position().tempo.get() < 200.0
    });
    // Long enough at the tempo of the device, and too short at the app's 300 beats per minute.
    let short = LoopRegion::new(Beat::new(1_000.0), Beat::new(1_000.04));
    assert_left_to_device(transport.set_loop(short, At::NextBlock).unwrap());
    drop(device);
    let mut refused = None;
    let start = studio.rendered;
    while refused.is_none() {
        assert!(
            studio.rendered - start < Duration::from_secs(4),
            "it takes long"
        );
        studio.run(TICK, None);
        refused = std::iter::from_fn(|| events.try_next()).find_map(|event| match event {
            Event::RestoreRefused(error) => Some(error),
            _ => None,
        });
    }
    let command = refused.unwrap().into_command();
    assert!(matches!(command, Command::Loop { region, .. } if region == short));
}

/// A move that MIDI Clock cannot state is counted. A handle counts from its `follow` on, also
/// what a newer one loses, and keeps the count when the follower of the session is gone.
#[test]
fn the_losses_of_the_follower_are_counted_from_the_follow_on() {
    let mut studio = Studio::new();
    let first = follow_and_control(&mut studio, controlling());
    let transport = studio.transport();
    // Past the last sixteenth that a Song Position Pointer has.
    let far = Beat::new(5_000.0);
    assert_left_to_device(transport.seek(far, At::NextBlock).unwrap());
    assert_eq!(first.follower_losses().messages, Losses::refused(1));
    let second = studio.follow(controlling());
    assert_eq!(second.follower_losses().messages, Losses::ZERO);
    assert_left_to_device(transport.seek(far, At::NextBlock).unwrap());
    assert_left_to_device(transport.seek(far, At::NextBlock).unwrap());
    assert_eq!(second.follower_losses().messages, Losses::refused(2));
    assert_eq!(first.follower_losses().messages, Losses::refused(3));
    drop(second);
    // The follower is done and gone, and the count stays.
    studio.run(20 * TICK, None);
    assert_eq!(first.follower_losses().messages, Losses::refused(3));
    let third = studio.follow(controlling());
    assert_eq!(third.follower_losses().messages, Losses::ZERO);
    assert_left_to_device(transport.seek(far, At::NextBlock).unwrap());
    assert_eq!(first.follower_losses().messages, Losses::refused(4));
}

#[test]
fn the_handle_has_the_tempo_of_the_app_while_following() {
    let mut studio = Studio::new();
    let (device, mut clocks) = studio.follow_from_100_to_the_device();
    let transport = studio.transport();
    let saved = device.app_transport().unwrap();
    assert_eq!(saved.tempo_map, constant_tempo(100.0));
    assert_eq!(saved.loop_region, one_beat_loop());
    assert_ne!(transport.tempo(), constant_tempo(100.0));

    let tempo = transport.set_tempo(constant_tempo(90.0), At::NextBlock);
    assert_left_to_device(tempo.unwrap());
    studio.run(5 * TICK, Some(&mut clocks));
    let saved = device.app_transport().unwrap();
    assert_eq!(saved.tempo_map, constant_tempo(90.0));

    let newer = studio.follow_clock();
    assert!(device.app_transport().is_none());
    assert_eq!(
        newer.app_transport().unwrap().tempo_map,
        constant_tempo(90.0)
    );
}

/// The saved form with everything set.
#[cfg(feature = "serde")]
#[test]
fn what_to_control_can_be_saved() {
    let mut config = controlling();
    config.control_output = Some(MidiOutputConfig::port(SavedPort::from(&output_port(2))));
    let saved = serde_json::to_string(&config).unwrap();
    assert!(saved.contains(r#""control":{"to":"#), "{saved}");
    let loaded: FollowConfig = serde_json::from_str(&saved).unwrap();
    assert_eq!(loaded, config);
}

#[cfg(feature = "serde")]
#[test]
fn what_to_follow_can_be_saved() {
    let start = Labels {
        hours: 1,
        minutes: 2,
        seconds: 3,
        frames: 4,
    };
    let mut config = FollowConfig::time_code(&port(1), start);
    config.follow.settings.freewheel = Freewheel::Unlimited;
    for config in [config, FollowConfig::midi_clock(&port(2))] {
        let saved = serde_json::to_string(&config).unwrap();
        let loaded: FollowConfig = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded, config);
    }
}

/// The saved form of what to follow, which an app has in its files.
#[cfg(feature = "serde")]
#[test]
fn what_to_follow_is_saved_in_this_form() {
    let start = Labels {
        hours: 1,
        minutes: 2,
        seconds: 3,
        frames: 4,
    };
    let time_code = FollowConfig::time_code(&port(1), start);
    let mut clock = FollowConfig::midi_clock(&port(2));
    clock.follow.settings.freewheel = Freewheel::Unlimited;
    let time_code_saved = concat!(
        r#"{"port":{"identity":{"Other":"keyboard 1"},"name":"Keyboard"},"#,
        r#""accepts_same_name":false,"#,
        r#""follow":{"source":{"TimeCode":{"start":{"hours":1,"minutes":2,"seconds":3,"frames":4}}},"#,
        r#""settings":{"offset":0.0,"freewheel":{"For":0.25}},"control":null},"#,
        r#""control_output":null}"#,
    );
    let clock_saved = concat!(
        r#"{"port":{"identity":{"Other":"keyboard 2"},"name":"Keyboard"},"#,
        r#""accepts_same_name":false,"#,
        r#""follow":{"source":"MidiClock","settings":{"offset":0.0,"freewheel":"Unlimited"},"#,
        r#""control":null},"#,
        r#""control_output":null}"#,
    );
    for (config, saved) in [(time_code, time_code_saved), (clock, clock_saved)] {
        assert_eq!(serde_json::to_string(&config).unwrap(), saved);
        let loaded: FollowConfig = serde_json::from_str(saved).unwrap();
        assert_eq!(loaded, config);
        // A format without names needs each field, also one that is not set.
        let binary = postcard::to_allocvec(&config).unwrap();
        assert_eq!(
            postcard::from_bytes::<FollowConfig>(&binary).unwrap(),
            config
        );
    }
}

#[test]
fn a_play_given_after_an_ended_follow_does_not_overtake_a_waiting_pause() {
    let mut studio = Studio::new();
    let patch = (delay_node(24_000), wire(DELAY, Speakers));
    studio.session.patch(patch.into_patch()).unwrap();
    studio.transport().play(At::NextBlock).unwrap();
    studio.run(80 * TICK, None);
    studio.speakers.unplug();
    studio.run(TICK, None);
    let device = studio.follow_clock();
    drop(device);
    studio
        .transport()
        .stop(StopMode::Pause, At::NextBlock)
        .unwrap();
    let patch = (delay_node(48_000), wire(DELAY, Speakers));
    studio.session.patch(patch.into_patch()).unwrap();
    studio.transport().play(At::NextBlock).unwrap();
    let played = studio.heard.len();
    studio.speakers.plug_in();
    // The driver takes a moment to open the card again.
    studio.run_until(None, |studio| studio.heard.len() > played);
    // Past the latency, so that all that was given is heard.
    studio.run(200 * TICK, None);
    assert_eq!(studio.position().state, PlayState::Playing);
}

fn signature(beats: u32) -> MeterMap {
    let signature = TimeSignature::from_numbers(beats, 4).unwrap();
    MeterMap::new([MeterChange::new(Beat::ZERO, signature)]).unwrap()
}

#[test]
fn a_meter_given_while_following_does_not_overtake_a_waiting_one() {
    let mut studio = Studio::new();
    studio.run(20 * TICK, None);
    studio.speakers.unplug();
    studio.run(TICK, None);
    studio
        .transport()
        .set_meter(signature(3), At::NextBlock)
        .unwrap();
    let patch = (delay_node(48_000), wire(DELAY, Speakers));
    studio.session.patch(patch.into_patch()).unwrap();
    let device = studio.follow_clock();
    studio
        .transport()
        .set_meter(signature(5), At::NextBlock)
        .unwrap();
    studio.speakers.plug_in();
    studio.run(20 * TICK, None);
    assert_eq!(studio.transport().meter(), signature(5));
    drop(device);
}

/// The user asks to try again: both ports are opened anew, and the device is followed as before.
#[test]
fn reopening_the_followed_device_opens_both_ports_again() {
    let mut studio = Studio::new();
    let device = follow_and_control(&mut studio, controlling());
    let (input, output) = (port(1).id, output_port(1).id);
    device.reopen();
    wait_until(|| studio.keyboard.openings(input) == 2 && studio.keyboard.openings(output) == 2);
    wait_until(|| device.open_port().is_some() && device.open_control_port().is_some());
    assert_left_to_device(studio.transport().play(At::NextBlock).unwrap());
    run_until_sent(&mut studio, &[DEFERRED_PLAY]);
    let mut clocks = studio.start_clock(30 * TICK);
    studio.run_until(Some(&mut clocks), |_| {
        device.status().following == Following::Rolling
    });
}
