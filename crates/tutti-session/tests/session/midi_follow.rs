//! A transport that follows a device, with a MIDI system and speakers that the tests control.
//!
//! What is heard goes on in real time, so the tests render and send clocks in real time too.

use std::thread;
use std::time::{Duration, Instant};

use tutti_session::tutti_audio_device::TestDevice;
use tutti_session::tutti_sync::{Following, Freewheel};
use tutti_session::tutti_sync_midi::tutti_midi1::U7;
use tutti_session::tutti_sync_midi::tutti_midi1::system::{
    Common, Message as SystemMessage, RealTime,
};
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
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::tutti_units::{Beat, Bpm};
use tutti_session::tutti_timeline::{At, LoopRegion, PlayState, Position, StopMode};
use tutti_session::tutti_ump::sysex7::{Packets, Payload};
use tutti_session::tutti_ump::{Group, Message, Ump};
use tutti_session::{
    Applied, ChangeResult, Driver, FollowConfig, FollowedDevice, IntoPatch, MidiPorts, Session,
    Speakers, TransportControls, wire,
};

use crate::midi_support::{Keyboard, port, wait_until};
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
    next: Instant,
    period: Duration,
    /// How many were sent.
    count: u64,
    packet: fn(u64) -> Ump,
}

impl Sending {
    fn new(period: Duration, packet: fn(u64) -> Ump) -> Self {
        Self {
            next: Instant::now(),
            period,
            count: 0,
            packet,
        }
    }

    fn clocks() -> Self {
        Self::new(CLOCK_PERIOD, |_| real_time(RealTime::TimingClock))
    }

    /// Time code from midnight at 25 frames a second.
    fn quarter_frames() -> Self {
        Self::new(QUARTER_FRAME_PERIOD, |count| {
            let time = TimeCode::from_frame_count(2 * (count / 8), Rate::Fps25);
            let frame = time.quarter_frames().frames()[(count % 8) as usize];
            let message = SystemMessage::Common(Common::QuarterFrame(frame));
            Message::System(Group::MIN, message).into()
        })
    }

    /// Sends what is due, each with the time at which it was due.
    fn send_due(&mut self, keyboard: &Keyboard) {
        let now = Instant::now();
        while self.next <= now {
            keyboard.play_ago(now - self.next, (self.packet)(self.count));
            self.count += 1;
            self.next += self.period;
        }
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

/// A session that plays on speakers of the test, and a keyboard that it can follow.
struct Studio {
    session: Session<TestId>,
    driver: Driver<TestId>,
    keyboard: Keyboard,
    ports: MidiPorts,
    speakers: TestDevice,
}

impl Studio {
    fn new() -> Self {
        let keyboard = Keyboard::default();
        let ports = keyboard.open();
        let speakers = TestDevice::new("speakers");
        let plugged_in = speakers.clone();
        let builder = Session::builder()
            .speakers(SPEAKERS)
            .output_devices(move || [plugged_in.clone()]);
        let (session, driver) = builder.build().unwrap();
        let mut studio = Self {
            session,
            driver,
            keyboard,
            ports,
            speakers,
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
        self.follow(FollowConfig::midi_clock(port(1).identity))
    }

    fn follow(&mut self, config: FollowConfig) -> FollowedDevice {
        let device = self.transport().follow(&self.ports, config);
        wait_until(|| device.open_port().is_some());
        device
    }

    /// Plays on in real time, while the keyboard sends what `sending` says.
    fn run(&mut self, duration: Duration, mut sending: Option<&mut Sending>) {
        let start = Instant::now();
        let mut rendered = Duration::ZERO;
        while rendered < duration {
            if let Some(sending) = sending.as_deref_mut() {
                sending.send_due(&self.keyboard);
            }
            for _ in 0..3 {
                self.driver.poll(Instant::now()).unwrap();
            }
            self.speakers.render(BUFFER).unwrap();
            rendered += TICK;
            thread::sleep((start + rendered).saturating_duration_since(Instant::now()));
        }
        self.driver.poll(Instant::now()).unwrap();
    }

    /// Starts the clock of the keyboard, and plays on with it.
    fn start_clock(&mut self, duration: Duration) -> Sending {
        self.keyboard.play(real_time(RealTime::Start));
        let mut clocks = Sending::clocks();
        self.run(duration, Some(&mut clocks));
        clocks
    }
}

/// The time code at beat 0 of a song that starts at midnight.
fn midnight() -> Labels {
    Labels {
        hours: 0,
        minutes: 0,
        seconds: 0,
        frames: 0,
    }
}

fn constant(tempo: f64) -> TempoMap {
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

    let start = Instant::now();
    let mut clocks = studio.start_clock(Duration::from_millis(1_500));
    let beats = start.elapsed().as_secs_f64() * TEMPO / 60.0;
    assert_eq!(device.status().following, Following::Rolling);
    assert_eq!(studio.position().state, PlayState::Playing);
    assert_near(studio.position().tempo.get(), TEMPO, 3.0);
    assert_near(studio.position().beat.get(), beats, 0.3);

    studio.keyboard.play(real_time(RealTime::Stop));
    studio.run(30 * TICK, Some(&mut clocks));
    assert_eq!(studio.position().state, PlayState::Stopped);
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
    let start = Instant::now();
    let _clocks = studio.start_clock(Duration::from_millis(2_500));
    let beats = start.elapsed().as_secs_f64() * TEMPO / 60.0;
    assert_eq!(device.status().following, Following::Rolling);
    assert_near(studio.position().beat.get(), beats, 0.3);
}

#[test]
fn a_stop_of_the_app_wins_until_it_plays_again() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let mut clocks = studio.start_clock(60 * TICK);
    assert_eq!(studio.position().state, PlayState::Playing);

    // Its time is never reached: the device may not get there.
    let never = At::Beat(Beat::new(1_000.0));
    let stopped = studio.transport().stop(StopMode::Pause, never).unwrap();
    studio.run(20 * TICK, Some(&mut clocks));
    assert!(stopped.is_finished());
    assert_eq!(stopped.wait().unwrap(), ChangeResult::Applied);
    assert_eq!(device.status().following, Following::Disarmed);
    studio.keyboard.play(real_time(RealTime::Start));
    studio.run(30 * TICK, Some(&mut clocks));
    assert_eq!(studio.position().state, PlayState::Stopped);

    assert_left_to_device(studio.transport().play(At::NextBlock).unwrap());
    let seek = studio.transport().seek(Beat::new(64.0), At::NextBlock);
    assert_left_to_device(seek.unwrap());
    studio.run(30 * TICK, Some(&mut clocks));
    assert_eq!(studio.position().state, PlayState::Playing);
    assert!(studio.position().beat < Beat::new(8.0));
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
    assert!(studio.position().beat < Beat::new(8.0));
    let stop = studio
        .transport()
        .stop(StopMode::ReturnToStart, At::NextBlock);
    drop(stop.unwrap());
    studio.run(20 * TICK, Some(&mut clocks));
    assert_eq!(studio.position().beat, Beat::ZERO);
}

#[test]
fn the_tempo_and_loop_of_the_app_are_back_when_the_following_ends() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport.set_tempo(constant(100.0), At::NextBlock).unwrap();
    studio.run(5 * TICK, None);
    let device = studio.follow_clock();
    let _clocks = studio.start_clock(60 * TICK);
    assert_near(studio.position().tempo.get(), TEMPO, 3.0);

    let tempo = transport.set_tempo(constant(90.0), At::NextBlock);
    assert_left_to_device(tempo.unwrap());
    let bar = LoopRegion::new(Beat::ZERO, Beat::new(1.0));
    assert_left_to_device(transport.set_loop(bar, At::NextBlock).unwrap());
    // What could never take effect is still refused.
    assert!(transport.play(At::Beat(Beat::new(1.0))).is_err());

    drop(device);
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 90.0);
    assert_eq!(studio.position().state, PlayState::Playing);
    // A beat and a half at 90 beats per minute, in a loop of one beat.
    transport.seek(Beat::ZERO, At::NextBlock).unwrap();
    studio.run(Duration::from_secs(1), None);
    let beat = studio.position().beat.get();
    assert!(beat < 1.0, "{beat}");
}

#[test]
fn a_silent_device_stops_the_transport_after_the_freewheel() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let _clocks = studio.start_clock(60 * TICK);
    studio.run(50 * TICK, None);
    assert!(matches!(
        device.status().following,
        Following::Freewheeling { .. }
    ));
    assert_eq!(studio.position().state, PlayState::Playing);
    studio.run(120 * TICK, None);
    assert_eq!(studio.position().state, PlayState::Stopped);
    assert_eq!(device.status().following, Following::Armed);
}

#[test]
fn a_device_that_is_back_is_followed_again() {
    let mut studio = Studio::new();
    let device = studio.follow_clock();
    let _clocks = studio.start_clock(50 * TICK);
    studio.keyboard.unplug();
    wait_until(|| device.open_port().is_none());
    studio.run(150 * TICK, None);
    assert_eq!(studio.position().state, PlayState::Stopped);

    studio.keyboard.plug_in();
    wait_until(|| device.open_port().is_some());
    let _clocks = studio.start_clock(50 * TICK);
    assert_eq!(device.status().following, Following::Rolling);
    assert_eq!(studio.position().state, PlayState::Playing);
}

#[test]
fn the_newest_follow_wins() {
    let mut studio = Studio::new();
    let transport = studio.transport();
    transport.set_tempo(constant(100.0), At::NextBlock).unwrap();
    studio.run(5 * TICK, None);
    let first = studio.follow_clock();
    let _clocks = studio.start_clock(50 * TICK);
    let second = studio.follow_clock();
    assert_eq!(first.status().following, Following::Disarmed);
    let _clocks = studio.start_clock(50 * TICK);
    assert_eq!(second.status().following, Following::Rolling);
    // The first one, which still listens, is not heard twice.
    assert_near(studio.position().tempo.get(), TEMPO, 3.0);

    drop(first);
    assert_eq!(second.status().following, Following::Rolling);
    assert_left_to_device(transport.seek(Beat::ZERO, At::NextBlock).unwrap());
    drop(second);
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 100.0);
}

#[test]
fn a_port_that_cannot_be_opened_is_reported() {
    let mut studio = Studio::new();
    studio.keyboard.0.lock().busy = Some(port(1).id);
    let config = FollowConfig::midi_clock(port(1).identity);
    let device = studio.transport().follow(&studio.ports, config);
    wait_until(|| !device.refused_ports().is_empty());
    assert!(device.open_port().is_none());
    assert!(device.error().is_none());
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
    let _device = studio.follow(FollowConfig::time_code(port(1).identity, start));
    // Three seconds, so two seconds into the song: four beats at 120 beats per minute.
    let time = TimeCode::from_frame_count(75, Rate::Fps25);
    let message = UniversalRealTime::MidiTimeCode(TimeCodeMessage::FullMessage(time));
    for packet in system_exclusive(Universal::RealTime(message)) {
        studio.keyboard.play(packet);
    }
    studio.run(20 * TICK, None);
    assert_near(studio.position().beat.get(), 4.0, 0.001);
    assert_eq!(studio.position().state, PlayState::Stopped);
}

#[test]
fn a_tempo_is_heard_while_time_code_is_followed() {
    let mut studio = Studio::new();
    let device = studio.follow(FollowConfig::time_code(port(1).identity, midnight()));
    let time = TimeCode::from_frame_count(50, Rate::Fps25);
    let message = UniversalRealTime::MidiTimeCode(TimeCodeMessage::FullMessage(time));
    for packet in system_exclusive(Universal::RealTime(message)) {
        studio.keyboard.play(packet);
    }
    studio.run(20 * TICK, None);
    assert_near(studio.position().beat.get(), 4.0, 0.001);

    // Two seconds are two beats at 60 beats per minute. Its time is never reached.
    let never = At::Beat(Beat::new(1_000.0));
    let tempo = studio.transport().set_tempo(constant(60.0), never).unwrap();
    studio.run(20 * TICK, None);
    assert!(tempo.is_finished());
    assert_eq!(tempo.wait().unwrap(), ChangeResult::Applied);
    assert_eq!(studio.position().tempo.get(), 60.0);
    assert_near(studio.position().beat.get(), 2.0, 0.001);

    drop(device);
    studio.run(10 * TICK, None);
    assert_eq!(studio.position().tempo.get(), 60.0);
}

#[test]
fn time_code_rolls_until_a_nak_says_it_stopped() {
    let mut studio = Studio::new();
    let mut config = FollowConfig::time_code(port(1).identity, midnight());
    config.settings.freewheel = Freewheel::Unlimited;
    let device = studio.follow(config);
    let start = Instant::now();
    let mut quarter_frames = Sending::quarter_frames();
    studio.run(100 * TICK, Some(&mut quarter_frames));
    assert_eq!(device.status().following, Following::Rolling);
    assert_eq!(studio.position().state, PlayState::Playing);
    let beats = start.elapsed().as_secs_f64() * 2.0;
    assert_near(studio.position().beat.get(), beats, 0.3);

    let nak = Handshake {
        flag: HandshakeFlag::Nak,
        packet: U7::new(0).unwrap(),
    };
    let nak = NonRealTime::SampleDump(SampleDumpMessage::Handshake(nak));
    for packet in system_exclusive(Universal::NonRealTime(nak)) {
        studio.keyboard.play(packet);
    }
    studio.run(20 * TICK, None);
    assert_eq!(studio.position().state, PlayState::Stopped);
}

#[test]
fn an_offline_session_follows_nothing() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let (session, mut offline) = session();
    let config = FollowConfig::midi_clock(port(1).identity);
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
    let config = FollowConfig::midi_clock(port(1).identity);
    let late = session.transport().follow(&ports, config);
    assert_eq!(late.status().following, Following::Disarmed);
    assert!(late.open_port().is_none());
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
    let mut config = FollowConfig::time_code(port(1).identity, start);
    config.settings.freewheel = Freewheel::Unlimited;
    for config in [config, FollowConfig::midi_clock(port(2).identity)] {
        let saved = serde_json::to_string(&config).unwrap();
        let loaded: FollowConfig = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded, config);
    }
}
