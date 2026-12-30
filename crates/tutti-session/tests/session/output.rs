//! Playing on a device, with a [`TestDevice`] and a clock that the test moves.

use crate::TestSample;
use crate::support::mono_sound;
use crate::support::session_builder;
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use futures_lite::{Stream, StreamExt};
use tutti_buffers::{ChannelCount, SoundSystem, Speaker, SpeakerArrangement};
use tutti_rt_lock::Mutex;
use tutti_session::tutti_audio_device::{DeviceErrorKind, TestDevice};
use tutti_session::tutti_graph::{
    ChannelMap, Declaration, Frame, Node, PrepareContext, PrepareError, Processor, Readiness,
    SampleRate, Samples, Seconds,
};
use tutti_session::tutti_timeline::tutti_music::{MeterChange, MeterMap, TimeSignature};
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::{
    At, LoopRegion, PlayState, Position, StopMode, tutti_units::Beat,
};
use tutti_session::web_time::Instant;
use tutti_session::{
    Applied, ApplyError, ChangeResult, ClipConfig, ClipControls, ClipSound, ConnectionConfig,
    ConnectionError, DeviceId, Driver, Events, IntoPatch, Key, NoControls, NodeValues, Patch,
    ReadyError, SavedValue, Session, SessionBuilder, Speakers, Task, TransportControls,
    TryWaitError, Uncompared, Values, WaitTimeoutError, clip, node, wire,
};
use tutti_session::{ConnectionEvent, ConnectionState};
use tutti_units::{Bpm, Gain, Losses};

use crate::support::{
    DELAY, Delay, Level, TestId, delay_node, level, level_node, numbers, numbers_node,
};

/// An event of these sessions.
type Event = tutti_session::Event<TestId>;

const SECOND: Duration = Duration::from_secs(1);
/// Long enough to fade out or in.
const FADE: usize = 480;

/// A session on the devices that are plugged in, the default one first.
struct TestSession {
    session: Option<Session<TestId, TestSample>>,
    driver: Driver<TestId, TestSample>,
    events: Events<Event>,
    devices: Arc<Mutex<Vec<TestDevice>>>,
    now: Instant,
}

impl TestSession {
    fn new(devices: &[&TestDevice]) -> Self {
        Self::with_builder(devices, session_builder().speakers(ChannelMap::MONO))
    }

    fn with_builder(devices: &[&TestDevice], builder: SessionBuilder<TestSample>) -> Self {
        let devices: Vec<_> = devices.iter().copied().cloned().collect();
        let devices = Arc::new(Mutex::new(devices));
        let plugged_in = Arc::clone(&devices);
        let builder = builder.output_devices(move || plugged_in.lock().clone());
        let (session, driver) = builder.build().unwrap();
        Self {
            events: session.events(),
            session: Some(session),
            driver,
            devices,
            now: Instant::now(),
        }
    }

    fn session(&self) -> &Session<TestId, TestSample> {
        self.session.as_ref().unwrap()
    }

    fn set_devices(&self, devices: &[&TestDevice]) {
        *self.devices.lock() = devices.iter().copied().cloned().collect();
    }

    /// Returns how long the driver wants to sleep.
    fn poll(&mut self) -> Option<Duration> {
        let next = self.driver.poll(self.now)?;
        Some(next.saturating_duration_since(self.now))
    }

    /// Polls until a device that is there runs, after the loss of another one too. No time passes.
    fn start(&mut self) {
        for _ in 0..3 {
            self.poll();
        }
    }

    /// Lets `time` pass, in which the driver is polled when it asks to be. All devices that play ask
    /// for sound meanwhile.
    fn run(&mut self, time: Duration) {
        let end = self.now + time;
        // Bounded, so that a driver that never waits fails the test.
        for _ in 0..100_000 {
            let Some(sleep) = self.poll() else { return };
            let sleep = sleep.min(end - self.now);
            self.now += sleep;
            let devices = self.devices.lock().clone();
            for device in devices {
                device.render((sleep.as_secs_f64() * 48_000.0) as usize);
            }
            if self.now >= end {
                return;
            }
        }
        panic!("it asks to be polled all the time");
    }

    /// Everything reported since the last call.
    fn take_events(&mut self) -> Vec<Event> {
        std::iter::from_fn(|| self.events.try_next()).collect()
    }

    fn play(&self, value: f64) -> Applied {
        let patch = (level_node(1, value), wire(level(1), Speakers));
        self.session().patch(patch).unwrap().applied
    }
}

fn device(name: &str) -> TestDevice {
    TestDevice::new(name)
}

/// Returns the last frame that `device` plays after the sound has faded in.
#[track_caller]
fn last_frame(device: &TestDevice) -> Vec<f32> {
    let frames = device.render(FADE).expect("the device plays");
    frames[frames.len() - frames.len() / FADE..].to_vec()
}

/// Ends the test if `applied` would wait for ever.
#[track_caller]
fn finished_result(applied: Applied) -> Result<ChangeResult, ApplyError> {
    assert!(applied.is_finished());
    applied.wait()
}

/// Ends the test if there would be no event for ever.
#[track_caller]
fn next_event(events: &mut Events<Event>) -> Option<Event> {
    let end = std::time::Instant::now() + 20 * SECOND;
    while std::time::Instant::now() < end {
        if events.is_closed() {
            return events.wait_next();
        }
        if let Some(event) = events.try_next() {
            return Some(event);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("no event");
}

/// The names of what happened, with the device or the reason. A device that was opened and runs
/// is named once.
fn describe_events(events: &[Event]) -> Vec<String> {
    let mut opened = None;
    let mut names = Vec::new();
    for event in events {
        let Event::Output(event) = event else {
            names.push(format!("{event:?}"));
            continue;
        };
        let name = match event {
            ConnectionEvent::Opened(device) => {
                let instead = if device.is_fallback { " instead" } else { "" };
                opened = Some(format!("{}{instead}", device.name));
                continue;
            }
            ConnectionEvent::Running => match &opened {
                Some(device) => format!("running {device}"),
                None => "running".to_owned(),
            },
            ConnectionEvent::WaitingForUser(device) => format!("waiting {}", device.name),
            ConnectionEvent::NotOpened { name, .. } => format!("not opened {name}"),
            ConnectionEvent::Lost { error, .. } => format!("lost: {error}"),
            ConnectionEvent::Ended { error, .. } => format!("ended: {error}"),
            ConnectionEvent::DevicesChanged => continue,
            other => format!("{other:?}"),
        };
        names.push(name);
    }
    names
}

#[test]
fn a_patch_is_heard_on_the_device() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    assert_eq!(
        test.session().output_state(),
        Some(ConnectionState::Opening)
    );
    let applied = test.play(2.0);
    test.start();
    assert!(test.poll().unwrap() <= Duration::from_millis(2));
    assert_eq!(describe_events(&test.take_events()), ["running speakers"]);
    let Some(ConnectionState::Running(device)) = test.session().output_state() else {
        panic!("{:?}", test.session().output_state());
    };
    assert_eq!(
        (device.name.as_str(), device.is_fallback),
        ("speakers", false)
    );
    assert_eq!(device.id, Some(speakers.id()));

    // Mono plays on both sides.
    assert_eq!(last_frame(&speakers), [2.0; 2]);
    assert!(!applied.is_finished());
    let next = test.poll().unwrap();
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::Applied);
    assert!(next > Duration::from_millis(10), "nothing is on its way");
    let controls = test.session().controls(level(1)).unwrap();
    controls.now().level.store(Gain::new(3.0));
    assert_eq!(speakers.render(10).unwrap(), [3.0; 20]);
}

#[test]
fn a_page_waits_for_a_click_and_then_plays_the_patch() {
    let speakers = device("speakers");
    speakers.set_waiting_for_user(true);
    let mut test = TestSession::new(&[&speakers]);
    let applied = test.play(2.0);
    test.start();
    // Longer than a device may go without asking for sound.
    test.run(Duration::from_secs(5));
    assert_eq!(describe_events(&test.take_events()), ["waiting speakers"]);
    // A patch and a command are pending, and still it is not polled all the time.
    let playing = test.session().transport().play(At::NextBlock).unwrap();
    assert_eq!(test.poll(), Some(Duration::from_millis(50)));
    assert!(matches!(
        test.session().output_state(),
        Some(ConnectionState::WaitingForUser(device)) if device.name == "speakers"
    ));
    test.run(SECOND);
    // An app that waits for them before it asks for the click goes on.
    for change in [applied, playing] {
        assert_eq!(finished_result(change).unwrap(), ChangeResult::NotHeard);
    }

    speakers.set_waiting_for_user(false);
    test.poll();
    assert_eq!(describe_events(&test.take_events()), ["running"]);
    assert!(matches!(
        test.session().output_state(),
        Some(ConnectionState::Running(_))
    ));
    assert_eq!(last_frame(&speakers), [2.0; 2]);
    // The command took effect too.
    speakers.render(4_800);
    let position = test.session().transport().position();
    assert_eq!(position.state, PlayState::Playing);
    let applied = test.play(3.0);
    test.poll();
    speakers.render(480);
    test.poll();
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::Applied);
}

/// The browser needs a moment, for each device that is opened and after the click.
#[test]
fn a_page_that_waits_for_a_moment_ends_no_change() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    speakers.render(480);
    let transport = test.session().transport();
    let later = transport.play(At::Frame(Frame::new(10_000_000))).unwrap();
    // The second time, the change has waited once already.
    for level in [2.0, 3.0] {
        test.run(SECOND);
        speakers.set_waiting_for_user(true);
        test.session().reopen_output();
        // The last device fades out.
        test.run(Duration::from_millis(100));
        let applied = test.play(level);
        test.run(Duration::from_millis(300));
        assert!(matches!(
            test.session().output_state(),
            Some(ConnectionState::WaitingForUser(_))
        ));
        assert!(!applied.is_finished() && !later.is_finished());
        speakers.set_waiting_for_user(false);
        test.run(Duration::from_millis(100));
        assert_eq!(finished_result(applied).unwrap(), ChangeResult::Applied);
    }

    speakers.set_waiting_for_user(true);
    test.session().reopen_output();
    test.run(5 * SECOND);
    // The function that handles the click polls too, before the browser plays.
    let clicked = test.play(4.0);
    test.poll();
    assert!(!clicked.is_finished());
    speakers.set_waiting_for_user(false);
    test.run(Duration::from_millis(100));
    assert_eq!(finished_result(clicked).unwrap(), ChangeResult::Applied);
}

/// The driver polls only now and then, so a command and the position look at the device themselves.
#[test]
fn the_transport_follows_the_device_between_two_polls() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    speakers.render(480);
    test.poll();
    speakers.render(4_800);
    let transport = test.session().transport();
    let playing = transport.play(At::NextBlock).unwrap();
    assert_eq!(transport.position().beat, Beat::new(0.0));
    // The device may ask for one more buffer before the command arrives, here for 4,800 frames.
    speakers.render(4_800);
    assert_eq!(transport.position().beat, Beat::new(0.0));
    speakers.render(24_000);
    assert_eq!(transport.position().beat, Beat::new(1.0));
    assert!(!playing.is_finished());
    test.poll();
    assert_eq!(finished_result(playing).unwrap(), ChangeResult::Applied);
}

/// A change is finished when it is heard, and not before. The position is the one that is heard, so
/// both agree.
#[test]
fn a_change_is_finished_when_it_is_heard() {
    let speakers = device("speakers").with_latency(SECOND);
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    let patched = test.play(2.0);
    let transport = test.session().transport();
    let playing = transport.play(At::NextBlock).unwrap();
    // The block with both is rendered, and heard a second later.
    test.poll();
    speakers.render(480);
    test.poll();
    speakers.render(4_800);
    test.poll();
    assert_eq!(last_frame(&speakers), [2.0; 2]);
    speakers.advance(SECOND / 2);
    let next = test.poll().unwrap();
    // A third of a second before the frame is heard it waits as long as it does when idle, and
    // then until it is heard.
    assert_eq!(next, Duration::from_millis(50));
    speakers.advance(Duration::from_millis(350));
    let next = test.poll().unwrap().as_millis();
    assert!((2..45).contains(&next), "it looks again in {next} ms");
    assert!(!patched.is_finished() && !playing.is_finished());
    assert_eq!(transport.position().state, PlayState::Stopped);

    speakers.advance(SECOND);
    test.poll();
    assert_eq!(finished_result(patched).unwrap(), ChangeResult::Applied);
    assert_eq!(finished_result(playing).unwrap(), ChangeResult::Applied);
    assert_eq!(transport.position().state, PlayState::Playing);
}

/// A second of the song is on its way to the ear, with a jump, a stop and a new start in it.
#[test]
fn the_position_is_the_one_that_is_heard() {
    // Real time passes between two readings, but not as much as this.
    let assert_beat = |transport: &TransportControls, beat: f64| {
        let heard = transport.position().beat.get();
        assert!((beat..beat + 0.1).contains(&heard), "{heard} at {beat}");
    };
    let speakers = device("speakers").with_latency(SECOND);
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    let transport = test.session().transport();
    speakers.render(4_800);
    // A beat is half a second.
    let play = Frame::new(24_000);
    transport.play(At::Frame(play)).unwrap();
    transport
        .seek(Beat::new(100.0), At::Frame(Frame::new(36_000)))
        .unwrap();
    let stop = At::Frame(Frame::new(48_000));
    transport.stop(StopMode::Pause, stop).unwrap();
    transport.play(At::Frame(Frame::new(60_000))).unwrap();
    for _ in 0..15 {
        test.poll();
        speakers.render(4_800);
    }
    test.poll();
    // The clock is at 76,800 frames, so frame 28,800 is heard.
    assert_beat(&transport, 0.2);
    speakers.advance(SECOND / 5);
    test.poll();
    assert_beat(&transport, 100.1);
    speakers.advance(SECOND / 5);
    assert_beat(&transport, 100.5);
    assert_eq!(transport.position().state, PlayState::Stopped);
    speakers.advance(SECOND / 5);
    test.poll();
    assert_eq!(transport.position().state, PlayState::Stopped);
    speakers.advance(SECOND / 10);
    assert_eq!(transport.position().state, PlayState::Playing);
    assert_beat(&transport, 100.5 + 0.1);
}

#[test]
fn a_lost_device_is_replaced_and_the_song_goes_on() {
    let headphones = device("headphones");
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&headphones, &speakers]);
    test.play(2.0);
    test.start();
    headphones.render(480);
    let transport = test.session().transport();
    transport.play(At::NextBlock).unwrap();
    headphones.render(480);
    headphones.render(24_000);
    let before = transport.position();

    test.set_devices(&[&speakers]);
    headphones.unplug();
    test.start();
    let lost = "lost: the device failed";
    assert_eq!(
        describe_events(&test.take_events()),
        ["running headphones", lost, "running speakers"]
    );
    assert_eq!(headphones.opened_output_config(), None);
    assert_eq!(transport.position().beat, before.beat);
    let heard = speakers.render(24_000).unwrap();
    assert_eq!(heard[2 * FADE..], vec![2.0; 48_000 - 2 * FADE]);
    let beats = transport.position().beat.get() - before.beat.get();
    assert!((beats - 1.0).abs() < 1e-9, "{beats}");
}

#[test]
fn without_a_device_nobody_waits_and_the_patch_is_heard_later() {
    let mut test = TestSession::new(&[]);
    let applied = test.play(2.0);
    let transport = test.session().transport();
    let playing = transport.play(At::NextBlock).unwrap();
    let next = test.poll().unwrap();
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::NotHeard);
    assert_eq!(finished_result(playing).unwrap(), ChangeResult::NotHeard);
    // A command that is given now is answered soon, too.
    assert_eq!(next, Duration::from_millis(50));
    let meter = transport.set_meter(MeterMap::default(), At::Frame(Frame::new(9_999)));
    assert_eq!(
        describe_events(&test.take_events()),
        ["lost: there is no device"]
    );
    let state = test.session().output_state();
    let is_lost = state == Some(ConnectionState::Lost(ConnectionError::NoDevice));
    assert!(is_lost);
    test.run(3 * SECOND);
    assert!(
        test.take_events().is_empty(),
        "the same reason is reported once"
    );
    assert_eq!(
        finished_result(meter.unwrap()).unwrap(),
        ChangeResult::NotHeard
    );

    let speakers = device("speakers");
    test.set_devices(&[&speakers]);
    test.run(3 * SECOND);
    assert_eq!(describe_events(&test.take_events()), ["running speakers"]);
    assert_eq!(last_frame(&speakers), [2.0; 2]);
    let state = transport.position().state;
    assert_eq!(state, PlayState::Playing);
}

/// Of the patches made without a device, only the last one is ever heard.
#[test]
fn the_first_sound_of_a_new_device_is_the_last_patch() {
    let mut test = TestSession::new(&[]);
    let first = test.play(2.0);
    test.poll();
    let last = test.play(3.0);
    test.poll();
    assert_eq!(finished_result(first).unwrap(), ChangeResult::NotHeard);
    assert_eq!(finished_result(last).unwrap(), ChangeResult::NotHeard);
    let speakers = device("speakers");
    test.set_devices(&[&speakers]);
    test.now += 2 * SECOND;
    test.start();
    assert_eq!(last_frame(&speakers), [3.0; 2]);
}

/// It opens, and then no frame is ever rendered.
#[test]
fn a_device_that_never_asks_for_sound_lets_nobody_wait() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    let applied = test.play(2.0);
    let playing = test.session().transport().play(At::NextBlock).unwrap();
    test.start();
    assert!(!applied.is_finished() && !playing.is_finished());
    for _ in 0..3 {
        test.now += SECOND;
        test.poll();
    }
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::NotHeard);
    assert_eq!(finished_result(playing).unwrap(), ChangeResult::NotHeard);
    assert_eq!(
        describe_events(&test.take_events()),
        ["running speakers", "lost: the device has stopped"]
    );
}

/// Plays and pauses, many more times than commands can wait at once.
#[track_caller]
fn play_and_pause_many_times(test: &mut TestSession) {
    for turn in 0..300 {
        let transport = test.session().transport();
        let command = match turn % 2 {
            0 => transport.play(At::NextBlock),
            _ => transport.stop(StopMode::Pause, At::NextBlock),
        };
        assert!(command.is_ok(), "command {turn}: {command:?}");
        test.run(SECOND / 10);
    }
}

#[test]
fn commands_go_on_after_the_only_device_is_lost() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    test.run(SECOND);
    test.set_devices(&[]);
    speakers.unplug();
    test.poll();
    let transport = test.session().transport();
    transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    transport.seek(Beat::new(1.0), At::NextBlock).unwrap();
    play_and_pause_many_times(&mut test);
}

/// What was given while no device played shows until the next one has played up to it.
#[test]
fn what_was_given_without_a_device_stays_shown_when_one_comes() {
    let speakers = device("speakers").with_channels(ChannelMap::MONO);
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    test.run(SECOND);
    test.set_devices(&[]);
    speakers.unplug();
    test.poll();
    // So that the commands take effect some blocks later than where the card was lost.
    test.session().patch(level_node(1, 0.0)).unwrap();
    let transport = test.session().transport();
    transport.seek(Beat::new(8.0), At::NextBlock).unwrap();
    transport.play(At::NextBlock).unwrap();
    let mut shown = vec![transport.position().beat];
    let speakers = device("speakers").with_channels(ChannelMap::MONO);
    test.set_devices(&[&speakers]);
    for _ in 0..200 {
        test.poll();
        shown.push(transport.position().beat);
        speakers.render(512);
        shown.push(transport.position().beat);
    }
    assert_eq!(shown[0], Beat::new(8.0));
    assert!(shown.is_sorted(), "{shown:?}");
    assert!(shown[shown.len() - 1] > Beat::new(8.0), "the song plays on");
}

/// What `position` has to show after the last command that was given, as long as no other is.
#[derive(Clone, Copy, Debug)]
struct Given {
    state: PlayState,
    /// The beat of the last seek. The song is shown there or after it.
    from: Option<f64>,
    /// A device has rendered since that seek, which may have played the song on.
    is_played_on: bool,
}

/// Plays, stops, seeks, loops, patches and devices that come and go, in an order left to chance.
struct Script {
    test: TestSession,
    speakers: Option<TestDevice>,
    random: u64,
    state: PlayState,
    given: Option<Given>,
    latency: usize,
    history: Vec<String>,
}

impl Script {
    fn new(seed: u64) -> Self {
        let speakers = device("speakers").with_channels(ChannelMap::MONO);
        let mut test = TestSession::new(&[&speakers]);
        test.start();
        Self {
            test,
            speakers: Some(speakers),
            random: seed,
            state: PlayState::Stopped,
            given: None,
            latency: 0,
            history: Vec::new(),
        }
    }

    fn below(&mut self, count: u64) -> u64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random % count
    }

    fn poll(&mut self) {
        self.test.now += Duration::from_millis(500);
        self.test.poll();
    }

    /// Checks what `position` shows against the last command.
    #[track_caller]
    fn check(&self) {
        let Some(given) = self.given else {
            return;
        };
        let position = self.test.session().transport().position();
        let beat = position.beat.get();
        let history = &self.history;
        assert_eq!(position.state, given.state, "{history:?}");
        let Some(from) = given.from else {
            return;
        };
        // Half a beat is more than the latencies and the blocks that a patch waits for.
        assert!(beat >= from, "{beat} is before {from}: {history:?}");
        if !given.is_played_on {
            assert!(
                beat < from + 0.5,
                "{beat} is far behind {from}: {history:?}"
            );
        }
    }

    fn step(&mut self) {
        let choice = self.below(11);
        let is_lost = self.speakers.is_none();
        let transport = self.test.session().transport().clone();
        match choice {
            0 => {
                transport.play(At::NextBlock).unwrap();
                self.state = PlayState::Playing;
                self.command(is_lost, self.given.and_then(|given| given.from), "play");
            }
            1 => {
                transport.stop(StopMode::Pause, At::NextBlock).unwrap();
                self.state = PlayState::Stopped;
                // A song that played on was stopped further on.
                self.command(is_lost, self.given.and_then(|given| given.from), "stop");
            }
            2 => {
                let to = 4.0 * (1 + self.below(8)) as f64;
                transport.seek(Beat::new(to), At::NextBlock).unwrap();
                self.command(is_lost, Some(to), &format!("seek {to}"));
            }
            3 => {
                // Far beyond where the song gets to, so that it does not wrap and `from` holds.
                let region = LoopRegion::new(Beat::new(0.0), Beat::new(1_000.0));
                transport.set_loop(region, At::NextBlock).unwrap();
                self.command(is_lost, self.given.and_then(|given| given.from), "loop");
            }
            4 | 5 => {
                let latency = [0, 600, 2_000, 8_000][self.below(4) as usize];
                let patch = (
                    level_node(1, 0.0),
                    delay_node(latency),
                    wire(level(1), DELAY),
                    wire(DELAY, Speakers),
                );
                self.test.session().patch(patch).unwrap();
                self.latency = latency;
                self.history.push(format!("patch {latency}"));
            }
            6 => {
                self.poll();
                self.history.push("poll".to_owned());
            }
            7 => {
                if let Some(speakers) = self.speakers.take() {
                    self.test.set_devices(&[]);
                    speakers.unplug();
                    for _ in 0..4 {
                        self.poll();
                    }
                    // What was given to the card and not heard does not show.
                    self.given = self.given.filter(|given| given.from.is_some());
                    self.history.push("lose".to_owned());
                } else {
                    let speakers = device("speakers").with_channels(ChannelMap::MONO);
                    self.test.set_devices(&[&speakers]);
                    self.speakers = Some(speakers);
                    for _ in 0..2 {
                        self.poll();
                    }
                    self.history.push("find".to_owned());
                }
            }
            8 => {
                // For a beat that the song does not get to: what shows stays as it is.
                let at = At::Beat(Beat::new(900.0));
                match self.below(3) {
                    0 => transport.seek(Beat::new(100.0), at).map(drop),
                    1 => transport.stop(StopMode::Stop, at).map(drop),
                    _ => transport.set_loop(None, at).map(drop),
                }
                .unwrap();
                self.history.push("later".to_owned());
            }
            _ => {
                let blocks = 1 + self.below(12);
                for _ in 0..blocks {
                    if let Some(speakers) = &self.speakers {
                        speakers.render(512);
                        if let Some(given) = &mut self.given {
                            given.is_played_on = true;
                        }
                    }
                    self.test.now += Duration::from_millis(11);
                    self.test.poll();
                    self.check();
                }
                self.history.push(format!("render {blocks}"));
            }
        }
        self.check();
    }

    /// Notes a command. One that is given to a card shows once it is heard, so nothing is known
    /// of the position from then on.
    fn command(&mut self, is_lost: bool, from: Option<f64>, name: &str) {
        let state = self.state;
        // A seek puts the song somewhere new; the others leave it where it has got to.
        let is_played_on =
            !name.starts_with("seek") && self.given.is_some_and(|given| given.is_played_on);
        self.given = is_lost.then_some(Given {
            state,
            from,
            is_played_on,
        });
        self.history.push(name.to_owned());
    }
}

/// While no device plays, the position is where the last command for the next block put the song,
/// whatever is patched; and when a device comes, it does not go back behind that.
#[test]
fn what_was_given_without_a_device_shows_whatever_happens() {
    for seed in 1..=600 {
        let mut script = Script::new(seed);
        for _ in 0..40 {
            script.step();
        }
    }
}

/// A pause is given without a device, and then other commands, patches and follows in an order
/// left to chance: what `position` shows is what the next device plays.
#[cfg(feature = "midi")]
#[test]
fn what_shows_without_a_device_is_what_the_next_one_plays() {
    for seed in 1..=100 {
        show_and_play(seed);
    }
}

#[cfg(feature = "midi")]
fn show_and_play(seed: u64) {
    let mut script = Script::new(seed);
    let mut history = Vec::new();
    let delayed = |latency| {
        (
            level_node(1, 0.0),
            delay_node(latency),
            wire(level(1), DELAY),
            wire(DELAY, Speakers),
        )
    };
    script.test.session().patch(delayed(8_000)).unwrap();
    let transport = script.test.session().transport();
    transport.play(At::NextBlock).unwrap();
    let speakers = script.speakers.take().unwrap();
    for _ in 0..40 {
        speakers.render(512);
        script.poll();
    }
    script.test.set_devices(&[]);
    speakers.unplug();
    for _ in 0..4 {
        script.poll();
    }

    let ports = crate::midi_support::Keyboard::default().open();
    // A pause waits from the start.
    transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    let mut followed = None;
    for _ in 0..1 + script.below(5) {
        let op = script.below(10);
        history.push(op);
        match op {
            0 => drop(transport.seek(Beat::new(8.0), At::NextBlock).unwrap()),
            1 => drop(transport.play(At::NextBlock).unwrap()),
            2 => drop(transport.stop(StopMode::Pause, At::NextBlock).unwrap()),
            3 => drop(transport.stop(StopMode::Stop, At::NextBlock).unwrap()),
            4 => {
                let region = LoopRegion::new(Beat::ZERO, Beat::new(1_000.0));
                drop(transport.set_loop(region, At::NextBlock).unwrap());
            }
            5 => {
                let map = TempoMap::constant(Bpm::new(90.0).unwrap());
                drop(transport.set_tempo(map, At::NextBlock).unwrap());
            }
            6 => {
                let latency = [0, 2_000, 24_000, 48_000][script.below(4) as usize];
                script.test.session().patch(delayed(latency)).unwrap();
            }
            7 | 8 => {
                let port = crate::midi_support::port(1);
                let config = tutti_session::FollowConfig::midi_clock(&port);
                followed = Some(transport.follow(&ports, config));
            }
            _ => followed = None,
        }
        script.poll();
    }

    let shown = transport.position();
    let speakers = device("speakers").with_channels(ChannelMap::MONO);
    script.test.set_devices(&[&speakers]);
    script.poll();
    script.poll();
    for _ in 0..200 {
        speakers.render(512);
        script.test.now += Duration::from_millis(11);
        script.test.poll();
    }
    let played = transport.position();
    assert!(
        played.beat != shown.beat || played.state == PlayState::Stopped,
        "the card played"
    );
    drop(followed);
    let context = format!("seed {seed}: {history:?}, shown {shown:?}, then {played:?}");
    assert_eq!(shown.state, played.state, "{context}");
    let (shown, played) = (shown.beat.get(), played.beat.get());
    if transport.position().state == PlayState::Stopped {
        assert!((shown - played).abs() < 1e-6, "{context}");
    } else {
        assert!(played >= shown - 0.01, "{context}");
    }
}

/// A patch whose latency is `latency` frames.
fn delayed_tone(latency: usize) -> impl IntoPatch<TestId, TestSample> {
    (
        level_node(1, 0.0),
        delay_node(latency),
        wire(level(1), DELAY),
        wire(DELAY, Speakers),
    )
}

/// A script whose song played on a device behind a node with latency when the device was lost.
fn played_and_lost(latency: usize) -> Script {
    let mut script = Script::new(1);
    let session = script.test.session();
    session.patch(delayed_tone(latency)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    let speakers = script.speakers.take().unwrap();
    for _ in 0..40 {
        speakers.render(512);
        script.poll();
    }
    script.test.set_devices(&[]);
    speakers.unplug();
    for _ in 0..4 {
        script.poll();
    }
    script
}

/// Lets a device play everything out, and returns where the song is then.
fn play_out(script: &mut Script) -> Position {
    let speakers = device("speakers").with_channels(ChannelMap::MONO);
    script.test.set_devices(&[&speakers]);
    script.poll();
    script.poll();
    for _ in 0..200 {
        speakers.render(512);
        script.test.now += Duration::from_millis(11);
        script.test.poll();
    }
    script.test.session().transport().position()
}

/// The follow takes the later command back. The pause before it still waits.
#[cfg(feature = "midi")]
#[test]
fn a_pause_without_a_device_shows_after_a_follow_takes_back_what_came_later() {
    let later: [fn(&TransportControls); 4] = [
        |transport| drop(transport.seek(Beat::new(8.0), At::NextBlock).unwrap()),
        |transport| drop(transport.set_tempo(slow_tempo(), At::NextBlock).unwrap()),
        |transport| {
            let region = LoopRegion::new(Beat::ZERO, Beat::new(1_000.0));
            drop(transport.set_loop(region, At::NextBlock).unwrap());
        },
        |transport| drop(transport.play(At::NextBlock).unwrap()),
    ];
    for give in later {
        let mut script = played_and_lost(8_000);
        let transport = script.test.session().transport();
        transport.stop(StopMode::Pause, At::NextBlock).unwrap();
        give(&transport);
        let ports = crate::midi_support::Keyboard::default().open();
        let config = tutti_session::FollowConfig::midi_clock(&crate::midi_support::port(1));
        let followed = transport.follow(&ports, config);
        let shown = transport.position();
        assert_eq!(shown.state, PlayState::Stopped);
        let played = play_out(&mut script);
        assert_eq!(played.state, PlayState::Stopped);
        assert_eq!(played.beat, shown.beat);
        drop(followed);
    }
}

#[cfg(feature = "midi")]
fn slow_tempo() -> TempoMap {
    TempoMap::constant(Bpm::new(90.0).unwrap())
}

#[test]
fn a_patch_with_the_same_latency_leaves_the_position_without_a_device() {
    for latency in [0, 8_000] {
        let mut script = played_and_lost(latency);
        let transport = script.test.session().transport();
        transport.play(At::NextBlock).unwrap();
        let before = transport.position().beat;
        script.test.session().patch(delayed_tone(latency)).unwrap();
        script.poll();
        assert_eq!(transport.position().beat, before, "latency {latency}");
    }
}

#[test]
fn a_patch_with_more_latency_moves_what_is_shown_without_a_device() {
    let mut script = played_and_lost(2_000);
    let transport = script.test.session().transport();
    transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    transport.seek(Beat::new(8.0), At::NextBlock).unwrap();
    script.test.session().patch(delayed_tone(8_000)).unwrap();
    assert_eq!(transport.position().state, PlayState::Stopped);
    assert_eq!(transport.position().beat, Beat::new(8.0));
    assert_eq!(play_out(&mut script).beat, Beat::new(8.0));
}

#[test]
fn commands_go_on_without_a_device_from_the_start() {
    let mut test = TestSession::new(&[]);
    test.poll();
    play_and_pause_many_times(&mut test);
}

/// A command takes effect behind the latency of the graph, which nothing reaches without a device.
#[test]
fn commands_go_on_without_a_device_behind_latency() {
    for had_device in [false, true] {
        let speakers = device("speakers");
        let devices: &[&TestDevice] = if had_device { &[&speakers] } else { &[] };
        let mut test = TestSession::new(devices);
        test.session()
            .patch((delay_node(4_096), wire(DELAY, Speakers)))
            .unwrap();
        if had_device {
            test.start();
            test.run(SECOND);
            test.set_devices(&[]);
            speakers.unplug();
        }
        test.poll();
        play_and_pause_many_times(&mut test);
    }
}

#[test]
fn a_change_made_while_the_device_is_lost_is_not_applied() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    test.run(SECOND);
    test.set_devices(&[]);
    speakers.unplug();
    test.poll();
    let applied = test.play(2.0);
    let playing = test.session().transport().play(At::NextBlock).unwrap();
    test.run(SECOND);
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::NotHeard);
    assert_eq!(finished_result(playing).unwrap(), ChangeResult::NotHeard);
}

/// The next one may be lost, too, before it plays anything.
#[test]
fn changes_that_a_lost_device_did_not_play_end_even_if_another_one_takes_over() {
    let headphones = device("headphones");
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&headphones, &speakers]);
    let applied = test.play(2.0);
    let playing = test.session().transport().play(At::NextBlock).unwrap();
    test.start();
    test.set_devices(&[&speakers]);
    headphones.unplug();
    test.poll();
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::NotHeard);
    assert_eq!(finished_result(playing).unwrap(), ChangeResult::NotHeard);
    test.start();
    assert_eq!(last_frame(&speakers), [2.0; 2]);
}

/// The driver sees that they were heard only when the device is gone.
#[test]
fn changes_that_a_lost_device_played_were_heard() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    let applied = test.play(2.0);
    let playing = test.session().transport().play(At::NextBlock).unwrap();
    test.start();
    speakers.render(480);
    speakers.render(4_800);
    assert!(!applied.is_finished() && !playing.is_finished());
    test.set_devices(&[]);
    speakers.unplug();
    test.poll();
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::Applied);
    assert_eq!(finished_result(playing).unwrap(), ChangeResult::Applied);
}

/// The device has taken the changes, and is unplugged before they are heard.
#[test]
fn changes_on_their_way_to_the_ear_are_lost_with_the_device() {
    for is_polled_before in [false, true] {
        let speakers = device("speakers").with_latency(SECOND);
        let mut test = TestSession::new(&[&speakers]);
        test.start();
        speakers.render(4_800);
        test.poll();
        let applied = test.play(2.0);
        let transport = test.session().transport();
        let playing = transport.play(At::NextBlock).unwrap();
        test.poll();
        speakers.render(9_600);
        assert_eq!(last_frame(&speakers), [2.0; 2]);
        if is_polled_before {
            test.poll();
        }
        test.set_devices(&[]);
        speakers.unplug();
        // The song does not jump over the sound that nobody hears.
        assert_eq!(transport.position().beat, Beat::ZERO);
        test.poll();
        for change in [applied, playing] {
            assert_eq!(finished_result(change).unwrap(), ChangeResult::NotHeard);
        }
        // It stands where the next device goes on, and what the user does shows.
        let position = transport.position();
        assert_eq!(position.state, PlayState::Playing);
        assert!(position.beat > Beat::ZERO);
        transport.seek(Beat::new(100.0), At::NextBlock).unwrap();
        transport.stop(StopMode::Pause, At::NextBlock).unwrap();
        let position = transport.position();
        assert_eq!(position.state, PlayState::Stopped);
        assert_eq!(position.beat, Beat::new(100.0));
    }
}

/// The user says that the sound takes longer than the device knows.
#[test]
fn the_position_does_not_go_back_when_the_delay_grows() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    let transport = test.session().transport();
    transport.play(At::NextBlock).unwrap();
    test.poll();
    speakers.render(24_000);
    speakers.render(24_000);
    let before = transport.position().beat;
    assert!(before > Beat::new(1.0));
    let config = ConnectionConfig::new().latency_offset(Seconds::new(0.5));
    test.session().set_output(config);
    test.poll();
    speakers.render(4_800);
    let after = transport.position().beat;
    assert!(after >= before, "{after:?} after {before:?}");
    // It waits for the sound, and does not go on from where it was.
    assert!(after < Beat::new(before.get() + 0.1), "{after:?}");
}

/// What waits is heard on the next device, so it does not end in between.
#[test]
fn a_change_of_the_device_ends_no_change() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    speakers.render(FADE);
    test.poll();
    test.session().reopen_output();
    test.poll();
    // The old device fades out.
    speakers.render(FADE);
    let applied = test.play(2.0);
    let transport = test.session().transport();
    let stop = transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    test.start();
    assert_eq!(speakers.open_count(), 2);
    assert!(!applied.is_finished() && !stop.is_finished());
    // Past the blocks that the commands wait for the new graph.
    for _ in 0..6 {
        speakers.render(FADE);
    }
    test.poll();
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::Applied);
    assert_eq!(finished_result(stop).unwrap(), ChangeResult::Applied);
}

/// The session waits for the function that finds the devices, so that one cannot wait for the
/// session.
#[test]
fn a_function_that_waits_for_the_session_finds_nothing_instead() {
    type Wait = Box<dyn FnOnce() + Send>;
    fn poll(future: Pin<&mut dyn Future<Output = ()>>) {
        let _ = future.poll(&mut Context::from_waker(Waker::noop()));
    }
    let waits: Arc<Mutex<Option<Wait>>> = Arc::default();
    let speakers = device("speakers");
    let taken = Arc::clone(&waits);
    // Without a device, so that each poll after a reopening looks for one at once.
    let builder = session_builder().output_devices(move || {
        let wait = taken.lock().take();
        // Lazily, as an iterator may be.
        let mut wait = Some(wait);
        let speakers = speakers.clone();
        std::iter::from_fn(move || {
            let wait = wait.take()??;
            wait();
            Some(speakers.clone())
        })
    });
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    let now = Instant::now();
    let change = || {
        let meter = MeterMap::default();
        let later = At::Frame(Frame::new(9_999_999));
        session.transport().set_meter(meter, later).unwrap()
    };
    let replaced = |session: &Session<TestId, TestSample>| {
        let first = session.patch(level_node(1, 1.0)).unwrap().applied;
        session.patch(level_node(1, 2.0)).unwrap();
        first
    };
    let mut full = session.events();
    let [one, two] = [replaced(&session), replaced(&session)];
    let waits_for_ever: [fn(Applied, Events<Event>); 5] = [
        |applied, _| drop(applied.wait()),
        |mut applied, _| drop(applied.wait_timeout(SECOND)),
        |applied, _| poll(pin!(async { drop(applied.await) })),
        |_, mut events| while events.wait_next().is_some() {},
        |_, mut events| poll(pin!(async { while events.next().await.is_some() {} })),
    ];
    let mut find = |wait: Wait| {
        *waits.lock() = Some(wait);
        session.reopen_output();
        driver.poll(now);
        driver.poll(now);
        session.output_state()
    };
    for wait in waits_for_ever {
        let (applied, events) = (change(), session.events());
        let state = find(Box::new(move || wait(applied, events)));
        let is_none = state == Some(ConnectionState::Lost(ConnectionError::NoDevice));
        assert!(is_none, "{state:?}");
    }
    let mut pending = change();
    let state = find(Box::new(move || {
        // What has no time to block in looks, and returns.
        assert!(matches!(pending.try_wait(), Err(TryWaitError::Pending)));
        let at_once = pending.wait_timeout(Duration::ZERO);
        assert!(matches!(at_once, Err(WaitTimeoutError::Timeout)));
        let passed = pending.wait_deadline(Instant::now());
        assert!(matches!(passed, Err(WaitTimeoutError::Timeout)));
        assert_eq!(one.wait().unwrap(), ChangeResult::Replaced);
        poll(pin!(async { drop(two.await) }));
        assert!(full.wait_next().is_some());
    }));
    assert!(
        matches!(state, Some(ConnectionState::Running(_))),
        "{state:?}"
    );
    // The thread itself may wait again, here for another one that goes on with the driver.
    let applied = session.patch(level_node(1, 1.0)).unwrap().applied;
    let other = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        drop(driver);
    });
    assert!(matches!(applied.wait(), Err(ApplyError::Closed)));
    other.join().unwrap();
}

#[test]
fn a_function_that_panics_does_not_end_the_session() {
    let panics = Arc::new(AtomicBool::new(true));
    let speakers = device("speakers");
    let (is_panicking, found) = (Arc::clone(&panics), speakers.clone());
    let builder = session_builder().output_devices(move || {
        assert!(
            !is_panicking.load(Ordering::Relaxed),
            "in the function of the app"
        );
        [found.clone()]
    });
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    let now = Instant::now();
    driver.poll(now);
    let state = session.output_state();
    let error = ConnectionError::NoDevice;
    assert!(state == Some(ConnectionState::Lost(error)));
    panics.store(false, Ordering::Relaxed);
    driver.poll(now + 2 * SECOND);
    assert!(speakers.opened_output_config().is_some());
}

#[test]
fn a_notice_does_not_stop_the_sound() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    test.take_events();
    speakers.report_error(DeviceErrorKind::Moved);
    test.poll();
    let events = test.take_events();
    assert!(
        matches!(&events[..], [Event::Output(ConnectionEvent::Notice(error))] if error.kind() == DeviceErrorKind::Moved)
    );
    assert_eq!(speakers.open_count(), 1);
}

#[test]
fn the_user_can_choose_another_device() {
    let speakers = device("speakers");
    let headphones = device("headphones");
    let mut test = TestSession::new(&[&speakers, &headphones]);
    test.play(2.0);
    test.run(SECOND);
    assert_eq!(test.session().output_config(), ConnectionConfig::new());
    let choice = ConnectionConfig::new().device(headphones.id());
    test.session().set_output(choice.clone());
    assert_eq!(test.session().output_config(), choice);
    test.run(SECOND);
    assert_eq!(
        describe_events(&test.take_events()),
        ["running speakers", "running headphones"]
    );
    assert_eq!(last_frame(&headphones), [2.0; 2]);
    assert_eq!(speakers.opened_output_config(), None);

    // The same one again interrupts nothing.
    test.session().set_output(choice);
    test.run(SECOND);
    assert_eq!(headphones.open_count(), 1);
    test.session().set_output(ConnectionConfig::new());
    test.run(SECOND);
    assert_eq!(describe_events(&test.take_events()), ["running speakers"]);
}

#[test]
fn another_device_plays_while_the_chosen_one_is_missing() {
    let speakers = device("speakers");
    let headphones = device("headphones");
    let choice = ConnectionConfig::new().device(headphones.id());
    let mut test =
        TestSession::with_builder(&[&speakers], session_builder().output(choice.clone()));
    test.run(SECOND);
    let state = test.session().output_state();
    let is_instead = matches!(state, Some(ConnectionState::Running(device)) if device.is_fallback);
    assert!(is_instead);
    test.set_devices(&[&speakers, &headphones]);
    test.run(3 * SECOND);
    test.set_devices(&[&speakers]);
    headphones.unplug();
    test.run(SECOND);
    let events = describe_events(&test.take_events());
    let lost = "lost: the device failed";
    let instead = "running speakers instead";
    assert_eq!(events, [instead, "running headphones", lost, instead]);
    assert_eq!(test.session().output_config(), choice, "the choice stays");
}

#[test]
fn the_reason_is_reported_when_the_chosen_device_does_not_open() {
    let speakers = device("speakers");
    let headphones = device("headphones");
    headphones.refuse_to_open(DeviceErrorKind::Busy);
    let choice = ConnectionConfig::new().device(headphones.id());
    let builder = session_builder().output(choice);
    let mut test = TestSession::with_builder(&[&speakers, &headphones], builder);
    test.run(SECOND);
    let events = test.take_events();
    assert_eq!(
        describe_events(&events),
        ["not opened headphones", "running speakers instead"]
    );
    let Event::Output(ConnectionEvent::NotOpened { id, error, .. }) = &events[0] else {
        panic!("{events:?}");
    };
    assert_eq!(*id, Some(headphones.id()));
    let is_busy =
        matches!(error, ConnectionError::Device(error) if error.kind() == DeviceErrorKind::Busy);
    assert!(is_busy);
    // The user closed the other program, and tries again.
    headphones.refuse_to_open(None);
    test.session().reopen_output();
    test.run(SECOND);
    assert_eq!(describe_events(&test.take_events()), ["running headphones"]);
}

#[test]
fn without_a_fallback_only_the_chosen_device_plays() {
    let speakers = device("speakers");
    let headphones = device("headphones");
    let choice = ConnectionConfig::new().device(headphones.id());
    let mut test = TestSession::new(&[&speakers]);
    test.session().set_output(choice.clone());
    test.run(SECOND);
    assert_eq!(
        describe_events(&test.take_events()),
        ["running speakers instead"]
    );
    test.session().set_output(choice.without_fallback());
    test.run(SECOND);
    assert_eq!(
        describe_events(&test.take_events()),
        ["lost: there is no device"]
    );
    assert_eq!(speakers.opened_output_config(), None);
    test.set_devices(&[&speakers, &headphones]);
    test.run(3 * SECOND);
    assert_eq!(describe_events(&test.take_events()), ["running headphones"]);
}

#[test]
fn the_device_plays_at_the_rate_of_the_session() {
    let low = SampleRate::new(44_100.0).unwrap();
    let both = device("both").with_sample_rates([low, SampleRate::HZ_48000]);
    let mut test = TestSession::new(&[&both]);
    test.start();
    let opened = both.opened_output_config().unwrap();
    assert_eq!(opened.sample_rate, SampleRate::HZ_48000);
    assert_eq!(opened.channels, ChannelMap::STEREO);
    // The largest block of the session.
    assert_eq!(opened.buffer_size, Some(Samples::new(512)));
}

#[test]
fn a_device_without_the_rate_of_the_session_plays_the_same() {
    let low = SampleRate::new(44_100.0).unwrap();
    let other = device("other").with_sample_rates([low]);
    let mut test = TestSession::new(&[&other]);
    test.play(2.0);
    test.start();
    let events = test.take_events();
    let [
        Event::Output(ConnectionEvent::Opened(device)),
        Event::Output(ConnectionEvent::Running),
    ] = &events[..]
    else {
        panic!("{events:?}")
    };
    assert_eq!(device.config.sample_rate, low);

    let transport = test.session().transport();
    transport.play(At::NextBlock).unwrap();
    // A reading of the position looks at the real clock twice. If the thread pauses in between, the
    // position is late by that time.
    let read_beat = || {
        let start = Instant::now();
        (transport.position().beat.get(), start.elapsed())
    };
    other.render(4_410);
    let (start, start_delay) = read_beat();
    assert!(start > 0.0);
    let heard = other.render(22_050).unwrap();
    let (end, end_delay) = read_beat();
    assert!(
        heard[2_000..]
            .iter()
            .all(|value| (value - 2.0).abs() < 1e-3)
    );
    // Half a second is a beat, at whichever rate. The place that is heard is known to a frame.
    let delay = start_delay.max(end_delay);
    let tolerance = (2.0 / 48_000.0 + delay.as_secs_f64()) / 0.5;
    let beats = end - start;
    assert!((beats - 1.0).abs() < tolerance, "{beats}, {delay:?}");

    let exact = ConnectionConfig::new().exact_sample_rate();
    test.session().set_output(exact.clone());
    test.run(SECOND);
    assert_eq!(
        describe_events(&test.take_events()),
        ["lost: the device has 44100 Hz, and the graph 48000 Hz"]
    );
    // A session with the rate of the device needs no conversion.
    let builder = session_builder().sample_rate(low).output(exact);
    let mut test = TestSession::with_builder(&[&other], builder);
    test.start();
    assert_eq!(describe_events(&test.take_events()), ["running other"]);
}

#[test]
fn the_app_can_choose_the_buffer_size_and_the_channels() {
    let numbered = ChannelMap::Discrete(ChannelCount::from_count(4));
    let interface = device("interface").with_channels(numbered);
    let config = ConnectionConfig::new()
        .buffer_size(Samples::new(64))
        .channels([2, 3]);
    let mut test = TestSession::with_builder(&[&interface], session_builder().output(config));
    let patch = (
        numbers_node(1, ChannelMap::STEREO),
        wire(numbers(1), Speakers),
    );
    test.session().patch(patch).unwrap();
    test.start();
    let buffer_size = interface.opened_output_config().unwrap().buffer_size;
    assert_eq!(buffer_size, Some(Samples::new(64)));
    assert_eq!(last_frame(&interface), [0.0, 0.0, 1.0, 2.0]);

    let max_block = tutti_session::tutti_graph::MaxBlock::new(Samples::new(128)).unwrap();
    let mut test = TestSession::with_builder(&[&interface], session_builder().max_block(max_block));
    test.start();
    let buffer_size = interface.opened_output_config().unwrap().buffer_size;
    assert_eq!(buffer_size, Some(Samples::new(128)));
}

/// What may play instead of the chosen device does not matter while that one plays, or if none is
/// chosen.
#[test]
fn another_fallback_does_not_interrupt_the_sound() {
    let speakers = device("speakers");
    for choice in [
        ConnectionConfig::new(),
        ConnectionConfig::new().device(speakers.id()),
    ] {
        let mut test =
            TestSession::with_builder(&[&speakers], session_builder().output(choice.clone()));
        test.run(SECOND);
        let open_count = speakers.open_count();
        test.session().set_output(choice.clone().without_fallback());
        test.run(SECOND);
        test.session().set_output(choice);
        test.run(SECOND);
        assert_eq!(speakers.open_count(), open_count);
        assert_eq!(describe_events(&test.take_events()), ["running speakers"]);
    }
}

/// NaN differs from itself, so it could be a new configuration each time.
#[test]
fn an_offset_that_is_no_number_is_left_out() {
    let speakers = device("speakers");
    let invalid = ConnectionConfig::new().latency_offset(Seconds::new(f64::NAN));
    let mut test =
        TestSession::with_builder(&[&speakers], session_builder().output(invalid.clone()));
    test.session().set_output(invalid);
    test.run(SECOND);
    assert_eq!(speakers.open_count(), 1);
    assert_eq!(test.session().output_config(), ConnectionConfig::new());
}

/// The system can list the default device twice: as the default one, and by its own name.
#[test]
fn a_device_that_is_listed_twice_is_one() {
    let speakers = device("speakers");
    let headphones = device("headphones");
    let choice = ConnectionConfig::new().device(speakers.id());
    let devices = [&headphones, &speakers, &headphones, &speakers];
    let mut test = TestSession::with_builder(&devices, session_builder().output(choice));
    test.run(5 * SECOND);
    assert_eq!(describe_events(&test.take_events()), ["running speakers"]);
    test.session().set_output(ConnectionConfig::new());
    test.run(5 * SECOND);
    assert_eq!(describe_events(&test.take_events()), ["running headphones"]);
    assert_eq!((speakers.open_count(), headphones.open_count()), (1, 1));
}

/// The user changes their mind while the sound fades out.
#[test]
fn the_last_of_two_choices_counts() {
    let speakers = device("speakers");
    let headphones = device("headphones");
    let mut test = TestSession::new(&[&speakers, &headphones]);
    test.run(SECOND);
    test.session()
        .set_output(ConnectionConfig::new().device(headphones.id()));
    test.poll();
    test.session()
        .set_output(ConnectionConfig::new().device(speakers.id()));
    test.run(SECOND);
    let events = describe_events(&test.take_events());
    assert_eq!(events, ["running speakers", "running speakers"]);
    assert_eq!(headphones.open_count(), 0);
}

/// Opening a device can take seconds, in which the state must not say that the last one plays.
#[test]
fn the_state_says_that_the_next_device_is_being_opened() {
    let speakers = device("speakers");
    let states = Arc::new(Mutex::new(Vec::new()));
    let session_for_search: Arc<Mutex<Option<Session<TestId, TestSample>>>> = Arc::default();
    let (found, seen, session) = (
        speakers.clone(),
        Arc::clone(&states),
        Arc::clone(&session_for_search),
    );
    let builder = session_builder().output_devices(move || {
        if let Some(session) = &*session.lock() {
            seen.lock().push(session.output_state());
        }
        [found.clone()]
    });
    let (session, mut driver) = builder.build().unwrap();
    let now = Instant::now();
    *session_for_search.lock() = Some(session.clone());
    driver.poll(now);
    driver.poll(now);
    speakers.render(FADE);
    session.reopen_output();
    driver.poll(now);
    speakers.render(FADE);
    states.lock().clear();
    driver.poll(now);
    driver.poll(now);
    assert_eq!(*states.lock(), [Some(ConnectionState::Opening)]);
    speakers.report_error(DeviceErrorKind::Invalidated);
    states.lock().clear();
    for _ in 0..3 {
        driver.poll(now);
    }
    let states = states.lock();
    assert!(
        matches!(states[0], Some(ConnectionState::Lost(_))),
        "{states:?}"
    );
    *session_for_search.lock() = None;
}

/// It corrects only a number, so the sound need not stop.
#[test]
fn another_latency_offset_does_not_interrupt_the_sound() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.run(SECOND);
    let offset = ConnectionConfig::new().latency_offset(Seconds::new(0.01));
    test.session().set_output(offset);
    test.run(SECOND);
    assert_eq!(speakers.open_count(), 1);
    let small_buffer = ConnectionConfig::new().buffer_size(Samples::new(64));
    test.session().set_output(small_buffer);
    test.run(SECOND);
    assert_eq!(speakers.open_count(), 2);
}

#[test]
fn more_channels_than_the_speakers_stay_silent() {
    let wide = device("wide").with_channels(SoundSystem::Quad.into());
    let mut test = TestSession::new(&[&wide]);
    test.play(2.0);
    test.start();
    assert_eq!(last_frame(&wide), [2.0, 2.0, 0.0, 0.0]);
    let narrow = device("narrow").with_channels(ChannelMap::MONO);
    test.set_devices(&[&narrow]);
    wide.unplug();
    test.start();
    assert_eq!(last_frame(&narrow), [2.0]);
}

#[test]
fn the_sound_ends_with_the_last_session() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    let second = test.session().clone();
    test.session = None;
    assert!(test.poll().is_some());
    drop(second);
    assert_eq!(test.poll(), None);
    drop(test.driver);
    assert_eq!(speakers.opened_output_config(), None);
    assert!(test.events.is_closed());
    let left = [(); 2].map(|()| test.events.wait_next().unwrap());
    assert_eq!(describe_events(&left), ["running speakers"]);
    assert!(test.events.wait_next().is_none());
}

#[test]
fn a_session_whose_driver_is_dropped_is_closed() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    let transport = test.session().transport();
    transport.play(At::NextBlock).unwrap();
    speakers.render(24_000);
    speakers.render(24_000);
    let position = transport.position();
    assert!(position.beat > Beat::new(0.0));
    let applied = test.play(2.0);
    let session = test.session.take().unwrap();
    drop(test.driver);
    assert_eq!(speakers.opened_output_config(), None);
    assert!(matches!(finished_result(applied), Err(ApplyError::Closed)));
    assert_eq!(session.output_state(), None);
    assert!(session.events().is_closed());
    let late = session.patch(level_node(1, 1.0)).unwrap().applied;
    assert!(matches!(finished_result(late), Err(ApplyError::Closed)));
    assert_eq!(transport.position().beat, position.beat);
}

/// `tutti-audio-device` waits five seconds for the callbacks, and so does this test.
#[test]
fn a_device_that_is_never_closed_ends_the_session() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    speakers.keep_callbacks();
    speakers.unplug();
    assert_eq!(test.poll(), None);
    let ended = "ended: the system did not close the device";
    assert_eq!(
        describe_events(&test.take_events()),
        ["running speakers", ended]
    );
    assert!(test.events.is_closed());
    test.session().reopen_output();
    assert_eq!(test.poll(), None);
    let state = test.session().output_state();
    assert!(matches!(state, Some(ConnectionState::Ended(_))));
    let late = test.play(2.0);
    assert!(matches!(finished_result(late), Err(ApplyError::Closed)));
}

#[test]
fn the_first_listener_hears_what_happened_since_the_start() {
    let speakers = device("speakers");
    let builder = session_builder().output_devices({
        let speakers = speakers.clone();
        move || [speakers.clone()]
    });
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    // The device opens, and starts with the next poll.
    driver.poll(Instant::now());
    driver.poll(Instant::now());
    let mut events = session.events();
    let mut later_events = session.events();
    let first: Vec<_> = std::iter::from_fn(|| events.try_next()).collect();
    assert_eq!(describe_events(&first), ["running speakers"]);
    assert!(later_events.try_next().is_none());
    drop(driver);
    assert!(events.is_closed() && later_events.is_closed());
}

#[test]
fn every_listener_has_its_own_events_and_counts_the_lost_ones() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    let mut late = test.session().events();
    assert!(late.try_next().is_none(), "it starts empty");
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    assert!(pin!(late.next()).poll(&mut context).is_pending());
    for _ in 0..Events::<Event>::CAPACITY {
        speakers.report_error(DeviceErrorKind::Moved);
        test.poll();
    }
    // The first list has the start of the device on top: that it was opened, and that it runs.
    assert_eq!(test.events.losses(), Losses::evicted(2));
    assert_eq!(late.losses(), Losses::ZERO);
    assert_eq!(test.take_events().len(), Events::<Event>::CAPACITY);
    let next = pin!(late.next()).poll(&mut context);
    assert!(matches!(
        next,
        Poll::Ready(Some(Event::Output(ConnectionEvent::Notice(_))))
    ));
}

#[test]
fn the_events_are_a_stream_that_ends_with_the_session() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    let mut events = test.session().events();
    assert_eq!(events.size_hint(), (0, None));
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    let waker = Waker::from(Arc::new(RunInWake(move || {
        count.fetch_add(1, Ordering::Relaxed);
    })));
    let mut context = Context::from_waker(&waker);
    assert!(events.poll_next(&mut context).is_pending());

    speakers.report_error(DeviceErrorKind::Moved);
    test.poll();
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert_eq!(events.size_hint(), (1, None));
    let event = events.poll_next(&mut context);
    assert!(matches!(
        event,
        Poll::Ready(Some(Event::Output(ConnectionEvent::Notice(_))))
    ));
    assert!(events.poll_next(&mut context).is_pending());

    drop(test);
    assert_eq!(wakes.load(Ordering::Relaxed), 2);
    assert_eq!(events.size_hint(), (0, Some(0)));
    assert!(matches!(events.poll_next(&mut context), Poll::Ready(None)));
    assert!(matches!(events.poll_next(&mut context), Poll::Ready(None)));
}

#[test]
fn a_change_of_the_list_of_devices_is_forwarded() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.run(SECOND);
    test.take_events();
    test.set_devices(&[&speakers, &device("headphones")]);
    test.run(3 * SECOND);
    let events = test.take_events();
    assert!(
        matches!(
            &events[..],
            [Event::Output(ConnectionEvent::DevicesChanged)]
        ),
        "{events:?}"
    );
}

#[test]
fn the_devices_are_listed_to_choose_from() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    assert_eq!(test.session().output_devices(), []);
    test.run(SECOND);
    let headphones = device("headphones");
    test.set_devices(&[&speakers, &headphones]);
    test.run(3 * SECOND);
    let listed = test.session().output_devices();
    let ids: Vec<_> = listed.iter().map(|listed| listed.id.clone()).collect();
    assert_eq!(ids, [Some(speakers.id()), Some(headphones.id())]);
    let session = test.session.take().unwrap();
    drop(test.driver);
    assert_eq!(session.output_devices(), []);
}

/// The waker is code of the app, and runs on the thread of the driver.
#[test]
fn a_waker_that_panics_ends_nothing_and_keeps_no_event_from_the_others() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    let mut panics = test.session().events();
    let mut other = test.session().events();
    let waker = Waker::from(Arc::new(RunInWake(|| panic!("in the waker of the app"))));
    assert!(
        panics
            .poll_next(&mut Context::from_waker(&waker))
            .is_pending()
    );
    speakers.report_error(DeviceErrorKind::Moved);
    test.poll();
    assert!(matches!(
        other.try_next(),
        Some(Event::Output(ConnectionEvent::Notice(_)))
    ));
}

/// The thread of the session does what the other tests do by hand.
#[test]
fn a_started_session_runs_by_itself() {
    let speakers = device("speakers");
    let found = speakers.clone();
    let builder = session_builder().speakers(ChannelMap::MONO);
    let builder = builder.output_devices(move || [found.clone()]);
    let session = builder.start::<TestId>().unwrap();
    let mut events = session.events();
    if !matches!(session.output_state(), Some(ConnectionState::Running(_))) {
        assert!(matches!(next_event(&mut events), Some(Event::Output(_))));
    }
    let build = |(): &()| Level::new(2.0);
    let patch = (node(level(1), (), build), wire(level(1), Speakers));
    let applied = session.patch(patch).unwrap().applied;
    let start = std::time::Instant::now();
    while !applied.is_finished() && start.elapsed() < 20 * SECOND {
        speakers.render(64);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::Applied);
    assert_eq!(last_frame(&speakers), [2.0; 2]);
    let mut events = session.events();
    drop(session);
    assert!(next_event(&mut events).is_none());
}

struct RunInWake<F>(F);

impl<F: Fn() + Send + Sync> Wake for RunInWake<F> {
    fn wake(self: Arc<Self>) {
        (self.0)();
    }
}

/// An executor may run the task inside `wake`, and the task may use the session.
#[test]
fn code_of_the_app_in_a_wake_can_use_the_session() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    let mut events = test.session().events();
    let transport = test.session().transport();
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    let waker = Waker::from(Arc::new(RunInWake(move || {
        let _ = transport.position();
        count.fetch_add(1, Ordering::Relaxed);
    })));
    assert!(
        pin!(events.next())
            .poll(&mut Context::from_waker(&waker))
            .is_pending()
    );
    speakers.report_error(DeviceErrorKind::Moved);
    // On a thread, so that a deadlock fails.
    let mut driver = test.driver;
    let thread = std::thread::spawn(move || {
        driver.poll(test.now);
        driver
    });
    let start = std::time::Instant::now();
    while !thread.is_finished() && start.elapsed() < 20 * SECOND {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(thread.is_finished(), "a deadlock");
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    drop(thread.join().unwrap());
}

/// The device renders until it is closed, however long ago the driver looked at it.
#[test]
fn a_command_during_a_change_of_the_device_starts_at_the_next_frame() {
    let speakers = device("speakers");
    let transport_for_search = Arc::new(Mutex::new(None::<TransportControls>));
    let (found, search_transport) = (speakers.clone(), Arc::clone(&transport_for_search));
    let builder = session_builder().output_devices(move || {
        if let Some(transport) = search_transport.lock().take() {
            transport.play(At::NextBlock).unwrap();
        }
        [found.clone()]
    });
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    let now = Instant::now();
    driver.poll(now);
    driver.poll(now);
    speakers.render(48_000);
    *transport_for_search.lock() = Some(session.transport());
    speakers.report_error(DeviceErrorKind::Invalidated);
    for _ in 0..3 {
        driver.poll(now);
    }
    assert_eq!(session.transport().position().beat, Beat::new(0.0));
    speakers.render(24_000);
    assert_eq!(session.transport().position().beat, Beat::new(1.0));
}

#[test]
fn a_device_that_does_not_play_is_tried_again() {
    let speakers = device("speakers");
    speakers.refuse_to_play(DeviceErrorKind::Busy);
    let mut test = TestSession::new(&[&speakers]);
    let applied = test.play(2.0);
    test.start();
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::NotHeard);
    assert_eq!(
        describe_events(&test.take_events()),
        ["lost: the device failed"]
    );
    assert_eq!(speakers.opened_output_config(), None);
    speakers.refuse_to_play(None);
    test.now += SECOND;
    test.start();
    assert_eq!(describe_events(&test.take_events()), ["running speakers"]);
    assert_eq!(last_frame(&speakers), [2.0; 2]);
}

/// A device that is not in the list, by an id from an old file.
#[test]
fn an_unknown_id_plays_on_the_default_device() {
    let speakers = device("speakers");
    let choice = ConnectionConfig::new().device(DeviceId::new("gone"));
    let mut test = TestSession::with_builder(&[&speakers], session_builder().output(choice));
    test.start();
    assert_eq!(
        describe_events(&test.take_events()),
        ["running speakers instead"]
    );
}

/// Speakers in this order.
fn speaker_map<const N: usize>(list: [Speaker; N]) -> ChannelMap {
    SpeakerArrangement::new(list).unwrap().into()
}

/// Opens a device with the channels `of_device` for speakers with `channels`, which have the values 1, 2
/// and so on, and returns one frame of it.
fn play_one_frame(channels: ChannelMap, of_device: ChannelMap) -> Vec<f32> {
    let device = device("device").with_channels(of_device);
    let mut test = TestSession::with_builder(&[&device], session_builder().speakers(channels));
    let patch = (numbers_node(1, channels), wire(numbers(1), Speakers));
    test.session().patch(patch).unwrap();
    test.start();
    assert_eq!(describe_events(&test.take_events()), ["running device"]);
    last_frame(&device)
}

fn assert_close(frame: &[f32], expected: &[f32]) {
    let mut pairs = frame.iter().zip(expected);
    let is_close = pairs.all(|(a, b)| (a - b).abs() < 1e-5);
    assert!(
        is_close && frame.len() == expected.len(),
        "{frame:?} {expected:?}"
    );
}

/// The level at which BS.775 adds a channel to another one.
const MINUS_3_DB: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[test]
fn a_device_with_the_same_speakers_plays_them_straight() {
    assert_eq!(
        play_one_frame(ChannelMap::STEREO, ChannelMap::STEREO),
        [1.0, 2.0]
    );
    let surround = SoundSystem::Surround51.into();
    assert_eq!(
        play_one_frame(surround, surround),
        [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
    );
}

/// Not by their numbers: the third channel is the centre on one system, and the back left on another.
#[test]
fn each_channel_finds_its_speaker() {
    use Speaker::{
        BackLeft, BackRight, FrontCenter, FrontLeft, FrontRight, LowFrequency, SideLeft, SideRight,
    };
    let alsa = [
        FrontLeft,
        FrontRight,
        BackLeft,
        BackRight,
        FrontCenter,
        LowFrequency,
    ];
    let alsa = speaker_map(alsa);
    let quad = SoundSystem::Quad.into();
    let surround = SoundSystem::Surround51.into();
    // The sides are the back where a device has only one of the two pairs.
    assert_eq!(
        play_one_frame(surround, alsa),
        [1.0, 2.0, 5.0, 6.0, 3.0, 4.0]
    );
    assert_eq!(play_one_frame(quad, alsa), [1.0, 2.0, 3.0, 4.0, 0.0, 0.0]);
    assert_eq!(
        play_one_frame(quad, surround),
        [1.0, 2.0, 0.0, 0.0, 3.0, 4.0]
    );
    let without_low = SoundSystem::Surround50.into();
    assert_eq!(
        play_one_frame(without_low, surround),
        [1.0, 2.0, 3.0, 0.0, 4.0, 5.0]
    );

    // Windows with 7.1 has the back before the sides.
    let eight = [
        FrontLeft,
        FrontRight,
        FrontCenter,
        LowFrequency,
        BackLeft,
        BackRight,
        SideLeft,
        SideRight,
    ];
    let found = play_one_frame(SoundSystem::Surround71.into(), speaker_map(eight));
    assert_eq!(found, [1.0, 2.0, 3.0, 4.0, 7.0, 8.0, 5.0, 6.0]);

    // As many channels, in another order.
    let swapped = speaker_map([FrontRight, FrontLeft]);
    assert_eq!(play_one_frame(swapped, ChannelMap::STEREO), [2.0, 1.0]);
    assert_eq!(play_one_frame(ChannelMap::STEREO, swapped), [2.0, 1.0]);

    // Mono plays on both front speakers, wherever they are.
    let centre_first = speaker_map([FrontCenter, FrontLeft, FrontRight]);
    assert_eq!(
        play_one_frame(ChannelMap::MONO, centre_first),
        [0.0, 1.0, 1.0]
    );
}

/// A speaker that the device does not have plays on others, even if the device has as many channels.
#[test]
fn a_missing_speaker_is_mixed_into_the_others() {
    use Speaker::{BackCenter, FrontCenter, FrontLeft, FrontRight};
    let quad = SoundSystem::Quad.into();
    let front = speaker_map([FrontLeft, FrontRight, FrontCenter]);
    let centre = MINUS_3_DB * 3.0;
    assert_close(
        &play_one_frame(front, quad),
        &[1.0 + centre, 2.0 + centre, 0.0, 0.0],
    );
    // Left, centre and right, and one at the back.
    let around = speaker_map([FrontLeft, FrontRight, FrontCenter, BackCenter]);
    let back = MINUS_3_DB * 4.0;
    let expected = [1.0 + centre, 2.0 + centre, back, back];
    assert_close(&play_one_frame(around, quad), &expected);
    // On a wider device, only the one at the back is missing.
    let expected = [1.0, 2.0, 3.0, 0.0, back, back];
    assert_close(
        &play_one_frame(around, SoundSystem::Surround51.into()),
        &expected,
    );
}

#[test]
fn a_device_with_fewer_channels_plays_all_of_the_sound() {
    assert_eq!(play_one_frame(ChannelMap::STEREO, ChannelMap::MONO), [1.5]);
    // Left, right, centre, low frequencies, and the sides, by ITU-R BS.775.
    let surround = SoundSystem::Surround51.into();
    let (left, right) = (
        1.0 + MINUS_3_DB * (3.0 + 5.0),
        2.0 + MINUS_3_DB * (3.0 + 6.0),
    );
    assert_close(
        &play_one_frame(surround, ChannelMap::STEREO),
        &[left, right],
    );
    assert_close(
        &play_one_frame(surround, ChannelMap::MONO),
        &[MINUS_3_DB * (left + right)],
    );
    // The sides of 5.1 are the back of quad.
    assert_close(
        &play_one_frame(surround, SoundSystem::Quad.into()),
        &[1.0 + MINUS_3_DB * 3.0, 2.0 + MINUS_3_DB * 3.0, 5.0, 6.0],
    );
    // From 7.1, the front stays as it is, and the back goes to the sides.
    let found = play_one_frame(SoundSystem::Surround71.into(), surround);
    assert_close(&found[..4], &[1.0, 2.0, 3.0, 4.0]);
    assert!(found[4] > 5.0 && found[5] > 6.0, "{found:?}");
}

/// Nothing says where these belong, and playing only some of them would lose the others.
#[test]
fn numbered_channels_play_in_order_and_are_not_mixed() {
    let numbered = |count| ChannelMap::Discrete(ChannelCount::from_count(count));
    assert_eq!(
        play_one_frame(numbered(4), numbered(4)),
        [1.0, 2.0, 3.0, 4.0]
    );
    let surround = SoundSystem::Surround51.into();
    assert_eq!(
        play_one_frame(numbered(3), surround),
        [1.0, 2.0, 3.0, 0.0, 0.0, 0.0]
    );
    let quad = SoundSystem::Quad.into();
    assert_eq!(play_one_frame(quad, numbered(5)), [1.0, 2.0, 3.0, 4.0, 0.0]);
    assert_eq!(
        play_one_frame(ChannelMap::MONO, numbered(3)),
        [1.0, 1.0, 0.0]
    );
    // Speakers with names can be mixed for it all the same.
    assert_eq!(play_one_frame(surround, numbered(4)).len(), 4);

    let narrow = device("narrow");
    let mut test = TestSession::with_builder(&[&narrow], session_builder().speakers(numbered(4)));
    test.poll();
    let refused = "lost: the device has 2 channels, which do not fit the graph's 4";
    assert_eq!(describe_events(&test.take_events()), [refused]);
}

/// The speakers of a layout.
fn speaker_list(channels: &ChannelMap) -> &[Speaker] {
    let ChannelMap::Speakers(speakers) = channels else {
        panic!("{channels:?} has no speakers");
    };
    speakers.as_slice()
}

/// Whether sound with `channels` has something for `speaker`, on any device that has it.
fn is_filled(channels: ChannelMap, speaker: Speaker) -> bool {
    // Mono plays on these two, and not in the centre.
    let is_front = matches!(speaker, Speaker::FrontLeft | Speaker::FrontRight);
    is_front || (channels != ChannelMap::MONO && speaker_list(&channels).contains(&speaker))
}

/// A mono signal takes its own way to the speakers, which has to end in the mix too.
#[test]
fn a_mono_signal_is_mixed_down_too() {
    let device = device("device").with_channels(ChannelMap::MONO);
    let mut test = TestSession::with_builder(&[&device], session_builder());
    let patch = (
        numbers_node(1, ChannelMap::MONO),
        wire(numbers(1), Speakers),
    );
    test.session().patch(patch).unwrap();
    test.start();
    assert_close(&last_frame(&device), &[1.0]);
}

/// Several channels can be of no speaker, and none of them is another one's.
#[test]
fn channels_without_a_speaker_play_in_order() {
    let unassigned = speaker_map([Speaker::Unassigned, Speaker::Unassigned]);
    assert_eq!(play_one_frame(unassigned, unassigned), [1.0, 2.0]);
    assert_eq!(play_one_frame(ChannelMap::STEREO, unassigned), [1.0, 2.0]);
    assert_eq!(play_one_frame(ChannelMap::MONO, unassigned), [1.0, 1.0]);
}

/// Only what the device has no speaker for is mixed: the two pairs stay apart.
#[test]
fn the_top_is_mixed_into_the_floor() {
    let found = play_one_frame(
        SoundSystem::Surround714.into(),
        SoundSystem::Surround71.into(),
    );
    assert_eq!(found[2..4], [3.0, 4.0]);
    assert!(found.iter().all(|&value| value > 0.0), "{found:?}");
}

#[test]
fn every_layout_plays_on_every_device() {
    let systems = [
        SoundSystem::Mono,
        SoundSystem::Stereo,
        SoundSystem::Quad,
        SoundSystem::Surround50,
        SoundSystem::Surround51,
        SoundSystem::Surround70,
        SoundSystem::Surround71,
        SoundSystem::Surround512,
        SoundSystem::Surround514,
        SoundSystem::Surround712,
        SoundSystem::Surround714,
    ];
    let maps = systems.map(ChannelMap::from);
    for channels in maps {
        for device in maps {
            let found = play_one_frame(channels, device);
            // What the sound has none for may be silent, and nothing else.
            let expected = |&(speaker, _): &(&Speaker, _)| is_filled(channels, *speaker);
            let speakers = speaker_list(&device).iter().zip(&found);
            let silent = speakers.filter(expected).any(|(_, &value)| value <= 0.0);
            let is_heard = found.iter().any(|&value| value > 0.0);
            assert!(
                is_heard && !silent && found.len() == device.channels().count(),
                "{channels:?} {device:?} {found:?}"
            );
        }
    }
}

/// The driver wakes up for a command that takes effect before it would look again.
#[test]
fn the_driver_wakes_up_for_the_next_command() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    speakers.render(64);
    test.poll();
    assert_eq!(test.poll().unwrap(), Duration::from_millis(50));
    let transport = test.session().transport();
    transport.play(At::Frame(Frame::new(1_024))).unwrap();
    assert_eq!(test.poll().unwrap(), Duration::from_millis(20));
}

#[cfg(feature = "serde")]
#[test]
fn the_choice_of_the_user_can_be_saved() {
    let config = ConnectionConfig::new()
        .device(DeviceId::new("alsa:hw:CARD=Audio,DEV=0"))
        .without_fallback()
        .buffer_size(Samples::new(256))
        .channels([2, 3])
        .latency_offset(Seconds::new(0.01))
        .exact_sample_rate();
    let saved = serde_json::to_string(&config).unwrap();
    let expected = r#"{"device":"alsa:hw:CARD=Audio,DEV=0","has_fallback":false,"buffer_size":256,"channels":[2,3],"latency_offset":0.01,"is_sample_rate_exact":true}"#;
    assert_eq!(saved, expected);
    let loaded: ConnectionConfig = serde_json::from_str(&saved).unwrap();
    assert_eq!(loaded, config);
    // A file from before there were settings for it.
    let loaded: ConnectionConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(loaded, ConnectionConfig::new());
}

/// Frame `n` of a ramp is `(n + 1) / 65536`, so what is heard tells which frame of a clip it is.
fn ramp_value(frame: usize) -> f32 {
    (frame + 1) as f32 / 65_536.0
}

/// A clip that plays the ramp from `beat` on, at `level(id)` of the ids.
fn ramp_clip(id: u32, beat: f64) -> Patch<TestId, TestSample> {
    let key: Key<ClipControls<TestSample>, TestId> = Key::new(TestId::Level(id));
    let ramp: Vec<f32> = (0..48_000).map(ramp_value).collect();
    let ramp = ClipSound::from(mono_sound(SampleRate::HZ_48000, &ramp));
    let config = ClipConfig::new(Beat::new(beat));
    (clip(key, ramp, config), wire(key, Speakers)).into_patch()
}

/// A session on speakers of one channel that have played for a while, so that the callbacks are
/// of one block and the driver has nothing left to do.
fn running_session() -> (TestSession, TestDevice) {
    let speakers = device("speakers").with_channels(ChannelMap::MONO);
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    for _ in 0..10 {
        render_block(&speakers);
        test.poll();
    }
    (test, speakers)
}

/// Asks the speakers for one block, without a turn of the driver.
fn render_block(speakers: &TestDevice) -> Vec<f32> {
    speakers.render(512).expect("the speakers play")
}

/// Returns what two blocks are with no turn of the driver, and six after it.
///
/// A command takes effect one callback ahead, and a play or a seek after a patch up to three blocks
/// after that, so it takes five to get to it.
fn render_around_a_poll(test: &mut TestSession, speakers: &TestDevice) -> (Vec<f32>, Vec<f32>) {
    let before: Vec<f32> = (0..2).flat_map(|_| render_block(speakers)).collect();
    let mut after = Vec::new();
    for _ in 0..6 {
        test.poll();
        after.extend(render_block(speakers));
    }
    (before, after)
}

/// Returns the first frame that is not silent, which is the first that a clip plays.
#[track_caller]
fn first_sound(frames: &[f32]) -> f32 {
    let first = frames.iter().copied().find(|&value| value != 0.0);
    first.expect("the clip is heard")
}

fn is_silent(frames: &[f32]) -> bool {
    frames.iter().all(|&value| value == 0.0)
}

#[test]
fn a_play_after_a_patch_starts_with_the_first_frame_of_the_new_clip() {
    let (mut test, speakers) = running_session();
    test.session().patch(ramp_clip(90, 0.0)).unwrap();
    let transport = test.session().transport();
    transport.play(At::NextBlock).unwrap();
    // What was asked for reads at once, also while it waits for the graph of the patch.
    let slow = TempoMap::constant(Bpm::new(60.0).unwrap());
    transport.set_tempo(slow.clone(), At::NextBlock).unwrap();
    assert_eq!(transport.tempo(), slow);

    let (before, after) = render_around_a_poll(&mut test, &speakers);
    assert_eq!(first_sound(&[before, after].concat()), ramp_value(0));
    assert_eq!(test.session().transport().tempo(), slow);
}

/// The empty first graph is still on its way to the renderer then, and the patch replaces it.
#[test]
fn a_play_after_a_patch_before_the_first_block_starts_with_its_first_frame() {
    let speakers = device("speakers").with_channels(ChannelMap::MONO);
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    test.session().patch(ramp_clip(90, 0.0)).unwrap();
    test.session().transport().play(At::NextBlock).unwrap();
    let (before, after) = render_around_a_poll(&mut test, &speakers);
    assert_eq!(first_sound(&[before, after].concat()), ramp_value(0));
}

/// Each patch takes the clip of the one before it out and puts another in. Only the last one is at
/// the start of the song, so one of the others is not heard there.
#[test]
fn a_play_after_many_patches_starts_with_the_clip_of_the_last() {
    let (mut test, speakers) = running_session();
    for id in 90..110 {
        let beat = if id == 109 { 0.0 } else { 8.0 };
        test.session().patch(ramp_clip(id, beat)).unwrap();
        // Some are taken by the renderer, and most are replaced before that.
        if id % 7 == 0 {
            render_block(&speakers);
            test.poll();
        }
    }
    test.session().transport().play(At::NextBlock).unwrap();
    let (before, after) = render_around_a_poll(&mut test, &speakers);
    assert_eq!(first_sound(&[before, after].concat()), ramp_value(0));
}

#[test]
fn a_play_after_a_patch_with_latency_loses_no_frame() {
    let (mut test, speakers) = running_session();
    let clip_key: Key<ClipControls<TestSample>, TestId> = Key::new(TestId::Level(90));
    let ramp: Vec<f32> = (0..48_000).map(ramp_value).collect();
    let ramp = ClipSound::from(mono_sound(SampleRate::HZ_48000, &ramp));
    let patch = (
        clip(clip_key, ramp, ClipConfig::new(Beat::ZERO)),
        delay_node(600),
        wire(clip_key, DELAY),
        wire(DELAY, Speakers),
    );
    test.session().patch(patch).unwrap();
    test.session().transport().play(At::NextBlock).unwrap();
    let (before, after) = render_around_a_poll(&mut test, &speakers);
    assert_eq!(first_sound(&[before, after].concat()), ramp_value(0));
}

/// Every command waits for the graph of a patch before it, a stop too.
#[test]
fn a_stop_after_a_patch_waits_for_its_graph() {
    let (mut test, speakers) = running_session();
    test.session().patch(ramp_clip(90, 0.0)).unwrap();
    test.session().transport().play(At::NextBlock).unwrap();
    render_around_a_poll(&mut test, &speakers);

    let and_more = (ramp_clip(90, 0.0), level_node(1, 0.0));
    test.session().patch(and_more).unwrap();
    let transport = test.session().transport();
    transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    let blocks: Vec<f32> = (0..6).flat_map(|_| render_block(&speakers)).collect();
    // One callback ahead and three blocks for the graph: it still plays in the fourth block.
    assert!(
        !is_silent(&blocks[3 * 512..4 * 512]),
        "it stopped before the graph"
    );
    // And the clip fades out.
    assert!(is_silent(&blocks[5 * 512..]), "it plays on");
}

#[test]
fn a_seek_while_playing_waits_for_the_patch_before_it() {
    let (mut test, speakers) = running_session();
    test.session().transport().play(At::NextBlock).unwrap();
    render_around_a_poll(&mut test, &speakers);

    // Nothing of the song is here yet, but the clip on beat 4.
    test.session().patch(ramp_clip(90, 4.0)).unwrap();
    let transport = test.session().transport();
    transport.seek(Beat::new(4.0), At::NextBlock).unwrap();
    let (before, after) = render_around_a_poll(&mut test, &speakers);
    assert_eq!(first_sound(&[before, after].concat()), ramp_value(0));
}

#[test]
fn a_play_waits_for_the_second_of_two_patches() {
    let (mut test, speakers) = running_session();
    test.session().patch(level_node(1, 0.0)).unwrap();
    // The renderer has not taken the first one: the second replaces it.
    test.poll();
    test.session().patch(ramp_clip(90, 0.0)).unwrap();
    test.session().transport().play(At::NextBlock).unwrap();
    test.poll();
    let (before, after) = render_around_a_poll(&mut test, &speakers);
    assert_eq!(first_sound(&[before, after].concat()), ramp_value(0));
}

#[test]
fn a_session_that_closes_ends_the_play_that_waits_for_a_patch() {
    let (test, _speakers) = running_session();
    let patched = test.session().patch(ramp_clip(90, 0.0)).unwrap().applied;
    let play = test.session().transport().play(At::NextBlock).unwrap();
    drop(test.driver);
    assert!(matches!(finished_result(patched), Err(ApplyError::Closed)));
    assert!(matches!(finished_result(play), Err(ApplyError::Closed)));
}

/// No graph is taken without a device. What waits for one must not fill the queue.
#[test]
fn commands_after_a_patch_show_and_never_fill_the_queue_without_a_device() {
    let mut test = TestSession::new(&[]);
    test.start();
    test.session().patch(ramp_clip(90, 0.0)).unwrap();
    let transport = test.session().transport();
    for beat in 0..100 {
        let at = Beat::new(f64::from(beat));
        transport.seek(at, At::NextBlock).expect("there is room");
        assert_eq!(transport.position().beat, at);
        test.poll();
    }
    let slow = TempoMap::constant(Bpm::new(60.0).unwrap());
    let transport = test.session().transport();
    transport.set_tempo(slow, At::NextBlock).unwrap();
    assert_eq!(transport.position().tempo.get(), 60.0);
}

/// What was patched is heard without any turn of the driver.
#[test]
fn a_patch_is_heard_without_a_turn_of_the_driver() {
    let (test, speakers) = running_session();
    test.session().patch(ramp_clip(90, 0.0)).unwrap();
    test.session().transport().play(At::NextBlock).unwrap();
    let blocks: Vec<f32> = (0..6).flat_map(|_| render_block(&speakers)).collect();
    assert_eq!(first_sound(&blocks), ramp_value(0));
}

/// Gives a tempo, a loop and a meter, and checks that each reads back.
#[track_caller]
fn assert_the_song_reads_what_is_given(transport: &TransportControls) {
    let slow = TempoMap::constant(Bpm::new(60.0).unwrap());
    transport.set_tempo(slow.clone(), At::NextBlock).unwrap();
    assert_eq!(transport.tempo(), slow);
    let region = LoopRegion::new(Beat::new(0.0), Beat::new(8.0));
    transport.set_loop(region, At::NextBlock).unwrap();
    assert_eq!(transport.loop_region(), region);
    let waltz = TimeSignature::from_numbers(3, 4).unwrap();
    let meter = MeterMap::new([MeterChange::new(Beat::ZERO, waltz)]).unwrap();
    transport.set_meter(meter.clone(), At::NextBlock).unwrap();
    assert_eq!(transport.meter(), meter);
}

#[test]
fn what_is_given_after_a_patch_reads_at_once() {
    let (test, speakers) = running_session();
    test.session().patch(ramp_clip(90, 0.0)).unwrap();
    let transport = test.session().transport();
    transport.play(At::NextBlock).unwrap();
    assert_the_song_reads_what_is_given(&transport);
    // The position is what is heard.
    assert_eq!(transport.position().state, PlayState::Stopped);
    for _ in 0..6 {
        render_block(&speakers);
    }
    assert_eq!(transport.position().state, PlayState::Playing);
}

#[test]
fn what_is_given_after_a_patch_reads_at_once_before_the_first_block() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    test.session().patch(ramp_clip(90, 0.0)).unwrap();
    let transport = test.session().transport();
    transport.play(At::NextBlock).unwrap();
    assert_the_song_reads_what_is_given(&transport);
}

#[test]
fn what_is_given_after_a_patch_shows_at_once_without_a_device() {
    for latency in [0, 600] {
        let (mut test, speakers) = running_session();
        test.set_devices(&[]);
        speakers.unplug();
        test.poll();
        let patch = (ramp_clip(90, 0.0), delay_node(latency));
        test.session().patch(patch).unwrap();
        let transport = test.session().transport();
        assert_eq!(transport.position().state, PlayState::Stopped);
        transport.play(At::NextBlock).unwrap();
        assert_eq!(transport.position().state, PlayState::Playing);
        assert_the_song_reads_what_is_given(&transport);
        assert_eq!(transport.position().tempo.get(), 60.0);
        transport.seek(Beat::new(5.0), At::NextBlock).unwrap();
        assert_eq!(transport.position().beat, Beat::new(5.0));
        transport.stop(StopMode::Pause, At::NextBlock).unwrap();
        assert_eq!(transport.position().state, PlayState::Stopped);
    }
}

/// The commands wait behind the blocks that the graph of the patch may take, which nothing renders.
#[test]
fn commands_go_on_after_a_patch_without_a_device() {
    let (mut test, speakers) = running_session();
    test.set_devices(&[]);
    speakers.unplug();
    test.poll();
    test.session().patch(ramp_clip(90, 0.0)).unwrap();
    play_and_pause_many_times(&mut test);
    let transport = test.session().transport();
    transport.seek(Beat::new(5.0), At::NextBlock).unwrap();
    assert_eq!(transport.position().beat, Beat::new(5.0));
}

/// A second of the delayed tone, stopped, on a device that hears a frame `device_latency` after
/// it is rendered.
fn settled_tone(device_latency: Duration) -> (TestSession, TestDevice) {
    let speakers = device("speakers")
        .with_channels(ChannelMap::MONO)
        .with_latency(device_latency);
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    test.session().patch(delayed_tone(0)).unwrap();
    play_on(&mut test, &speakers, 80);
    (test, speakers)
}

/// Renders `blocks` blocks of 512 frames, with a poll after each.
fn play_on(test: &mut TestSession, speakers: &TestDevice, blocks: usize) {
    for _ in 0..blocks {
        speakers.render(512);
        test.poll();
    }
}

/// Unplugs the only device, and polls until it is lost.
fn unplug_and_poll(test: &mut TestSession, speakers: &TestDevice) {
    test.set_devices(&[]);
    speakers.unplug();
    for _ in 0..4 {
        test.now += Duration::from_millis(500);
        test.poll();
    }
}

#[test]
fn a_change_heard_but_not_polled_before_the_card_is_lost_is_applied() {
    let (mut test, speakers) = settled_tone(Duration::from_millis(100));
    let applied = test.session().transport().play(At::NextBlock).unwrap();
    // A fifth of a second more than the card's latency, and nobody polls.
    for _ in 0..40 {
        speakers.render(512);
    }
    unplug_and_poll(&mut test, &speakers);
    assert_eq!(finished_result(applied).unwrap(), ChangeResult::Applied);
}

#[test]
fn a_pause_that_the_lost_card_never_played_is_not_applied_and_shows() {
    let (mut test, speakers) = settled_tone(SECOND);
    let transport = test.session().transport().clone();
    transport.play(At::NextBlock).unwrap();
    play_on(&mut test, &speakers, 200);
    let pause = transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    play_on(&mut test, &speakers, 1);
    unplug_and_poll(&mut test, &speakers);
    assert_eq!(finished_result(pause).unwrap(), ChangeResult::NotHeard);
    assert_eq!(transport.position().state, PlayState::Stopped);
}

#[test]
fn a_card_that_hangs_as_it_is_changed_says_what_it_played() {
    let (mut test, speakers) = settled_tone(Duration::from_millis(100));
    let transport = test.session().transport().clone();
    let play = transport.play(At::NextBlock).unwrap();
    play_on(&mut test, &speakers, 80);
    let pause = transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    speakers.render(512);
    let other = device("other").with_channels(ChannelMap::MONO);
    test.set_devices(&[&other]);
    // The old card asks for no more sound while it should fade out.
    for _ in 0..10 {
        test.now += Duration::from_millis(400);
        test.poll();
    }
    assert_eq!(finished_result(play).unwrap(), ChangeResult::Applied);
    assert_eq!(finished_result(pause).unwrap(), ChangeResult::NotHeard);
}

#[test]
fn with_no_card_ever_nothing_is_applied() {
    let mut test = TestSession::new(&[]);
    test.start();
    let patched = test.play(2.0);
    let transport = test.session().transport().clone();
    let at_beat = transport
        .stop(StopMode::Pause, At::Beat(Beat::new(8.0)))
        .unwrap();
    let next = transport.play(At::NextBlock).unwrap();
    for _ in 0..4 {
        test.now += Duration::from_millis(500);
        test.poll();
    }
    for applied in [patched, at_beat, next] {
        assert_eq!(finished_result(applied).unwrap(), ChangeResult::NotHeard);
    }
}

#[test]
fn while_a_card_is_opened_commands_wait_and_show() {
    let speakers = device("speakers");
    let mut test = TestSession::new(&[&speakers]);
    assert_eq!(
        test.session().output_state(),
        Some(ConnectionState::Opening)
    );
    let patched = test.play(2.0);
    let transport = test.session().transport().clone();
    let at_beat = transport
        .seek(Beat::new(7.0), At::Beat(Beat::new(1.0)))
        .unwrap();
    let seek = transport.seek(Beat::new(5.0), At::NextBlock).unwrap();
    // The one for the next block shows, the one for a beat does not.
    assert_eq!(transport.position().beat, Beat::new(5.0));
    assert!(!patched.is_finished() && !seek.is_finished() && !at_beat.is_finished());
    test.start();
    play_on(&mut test, &speakers, 10);
    assert_eq!(finished_result(patched).unwrap(), ChangeResult::Applied);
    assert_eq!(finished_result(seek).unwrap(), ChangeResult::Applied);
    assert!(!at_beat.is_finished(), "the song is stopped");
    assert_eq!(transport.position().beat, Beat::new(5.0));
}

/// Renders until `applied` has ended, as `Applied`, and returns how many frames that took and
/// whether a frame of `value` came out before.
#[track_caller]
fn render_until_applied(
    test: &mut TestSession,
    speakers: &TestDevice,
    applied: Applied,
    value: f32,
) -> (usize, bool) {
    let (mut frames, mut is_heard) = (0, false);
    loop {
        test.poll();
        if applied.is_finished() {
            assert_eq!(applied.wait().unwrap(), ChangeResult::Applied);
            return (frames, is_heard);
        }
        is_heard |= speakers.render(64).unwrap().contains(&value);
        frames += 64;
        assert!(frames < 100_000, "it never ends");
    }
}

/// The delayed tone at a level of 2 on a device without latency, with all of it finished.
fn level_behind(latency: usize) -> (TestSession, TestDevice) {
    let speakers = device("speakers").with_channels(ChannelMap::MONO);
    let mut test = TestSession::new(&[&speakers]);
    test.start();
    test.session().patch(delayed_level(latency, 2.0)).unwrap();
    play_on(&mut test, &speakers, 200);
    (test, speakers)
}

fn delayed_level(latency: usize, value: f64) -> impl IntoPatch<TestId, TestSample> {
    (
        level_node(1, value),
        delay_node(latency),
        wire(level(1), DELAY),
        wire(DELAY, Speakers),
    )
}

#[test]
fn a_patch_that_only_sets_values_is_applied_once_they_are_heard() {
    for latency in [0, 4_800] {
        let (mut test, speakers) = level_behind(latency);
        let value = ("level".to_owned(), SavedValue::Number(5.0));
        let values: NodeValues = [value].into_iter().collect();
        let values: Values<TestId> = [(*level(1).id(), values)].into_iter().collect();
        let patch = (delayed_level(latency, 2.0), values);
        let applied = test.session().patch(patch).unwrap().applied;
        let (_, is_heard) = render_until_applied(&mut test, &speakers, applied, 5.0);
        assert!(is_heard, "latency {latency}");
    }
}

#[test]
fn a_patch_that_changes_nothing_is_applied_after_a_block_and_the_latency() {
    for latency in [0, 4_800] {
        let (mut test, speakers) = level_behind(latency);
        let patch = delayed_level(latency, 2.0);
        let applied = test.session().patch(patch).unwrap().applied;
        let (frames, _) = render_until_applied(&mut test, &speakers, applied, 5.0);
        assert!(frames > latency, "latency {latency}: after {frames} frames");
    }
}

/// Returns after how many blocks of 512 frames each of the two ended, and how.
fn ends_of(
    test: &mut TestSession,
    speakers: &TestDevice,
    first: Applied,
    second: Applied,
) -> [(usize, ChangeResult); 2] {
    let mut ends = [None, None];
    let mut changes = [Some(first), Some(second)];
    for block in 0..400 {
        for (change, end) in changes.iter_mut().zip(&mut ends) {
            if change.as_ref().is_some_and(Applied::is_finished) {
                let result = change.take().unwrap().wait().unwrap();
                *end = Some((block, result));
            }
        }
        speakers.render(512);
        test.poll();
    }
    ends.map(|end| end.expect("it ended"))
}

/// What a patch does that is made before the one before it is heard.
#[derive(Clone, Copy, Debug)]
enum SecondPatch {
    SetsValues,
    AddsNodes,
    BuildsADelayAgain,
    AddsALaterPath,
    RemovesANode,
}

/// A level behind a delay of 4800 frames, and one more node that nothing reads, unless `second`
/// takes it out.
fn delayed_song(value: f64, second: Option<SecondPatch>) -> Patch<TestId, TestSample> {
    let latency = match second {
        Some(SecondPatch::BuildsADelayAgain) => 9_600,
        _ => 4_800,
    };
    let mut song = (
        level_node(1, value),
        delay_node(latency),
        wire(level(1), DELAY),
        wire(DELAY, Speakers),
    )
        .into_patch();
    if !matches!(second, Some(SecondPatch::RemovesANode)) {
        song = (song, level_node(2, 0.0)).into_patch();
    }
    if matches!(second, Some(SecondPatch::AddsNodes)) {
        song = (song, level_node(3, 0.0), wire(level(3), Speakers)).into_patch();
    }
    if matches!(second, Some(SecondPatch::AddsALaterPath)) {
        const LATER: Key<NoControls, TestId> = Key::new(TestId::Other(8));
        let later = node(LATER, 9_600, |latency| (Delay(*latency), NoControls));
        song = (song, level_node(3, 0.0), later).into_patch();
        song = (song, wire(level(3), LATER), wire(LATER, Speakers)).into_patch();
    }
    song
}

/// A graph that removes or builds a node again, or delays a wire longer, loses or holds back what
/// is on its way: a patch that is not heard by then is not heard as it was made.
#[test]
fn a_patch_ends_as_replaced_when_a_later_one_interrupts_its_sound() {
    use SecondPatch::*;
    for second_patch in [
        SetsValues,
        AddsNodes,
        BuildsADelayAgain,
        AddsALaterPath,
        RemovesANode,
    ] {
        for is_heard_first in [false, true] {
            let speakers = device("speakers").with_channels(ChannelMap::MONO);
            let mut test = TestSession::new(&[&speakers]);
            test.start();
            test.session().patch(delayed_song(0.0, None)).unwrap();
            play_on(&mut test, &speakers, 80);
            let first = test.session().patch(delayed_song(0.5, None)).unwrap();
            play_on(&mut test, &speakers, if is_heard_first { 40 } else { 2 });
            let second = delayed_song(0.5, Some(second_patch));
            let second = test.session().patch(second).unwrap();
            let [(_, first), (_, second)] =
                ends_of(&mut test, &speakers, first.applied, second.applied);
            let is_kept = matches!(second_patch, SetsValues | AddsNodes) || is_heard_first;
            let expected = if is_kept {
                ChangeResult::Applied
            } else {
                ChangeResult::Replaced
            };
            assert_eq!(
                (first, second),
                (expected, ChangeResult::Applied),
                "{second_patch:?}, heard first {is_heard_first}"
            );
        }
    }
}

/// The same without a sound card.
#[test]
fn an_offline_patch_ends_as_replaced_when_a_later_one_interrupts_its_sound() {
    use SecondPatch::*;
    for second_patch in [SetsValues, BuildsADelayAgain] {
        let (session, mut offline) = crate::support::session();
        session.patch(delayed_song(0.0, None)).unwrap();
        offline.render(Samples::new(9_600), |_| {});
        let first = session.patch(delayed_song(0.5, None)).unwrap().applied;
        offline.render(Samples::new(64), |_| {});
        assert!(!first.is_finished());
        let second = delayed_song(0.5, Some(second_patch));
        let second = session.patch(second).unwrap().applied;
        offline.render(Samples::new(19_200), |_| {});
        let expected = match second_patch {
            SetsValues => ChangeResult::Applied,
            _ => ChangeResult::Replaced,
        };
        assert_eq!(finished_result(first).unwrap(), expected);
        assert_eq!(finished_result(second).unwrap(), ChangeResult::Applied);
    }
}

/// The graph of the second comes out before the first one's would.
#[test]
fn a_patch_that_takes_latency_out_ends_the_one_it_overtakes() {
    for polls_between in [true, false] {
        let (mut test, speakers) = settled_tone(Duration::ZERO);
        let first = test.session().patch(delayed_tone(48_000)).unwrap().applied;
        play_on(&mut test, &speakers, 1);
        speakers.render(512);
        if polls_between {
            test.poll();
        }
        let second = test.session().patch(delayed_tone(0)).unwrap().applied;
        let [(first_block, first), (second_block, second)] =
            ends_of(&mut test, &speakers, first, second);
        assert_eq!(first, ChangeResult::Replaced, "polls {polls_between}");
        assert_eq!(second, ChangeResult::Applied);
        assert!(first_block <= second_block, "{first_block} {second_block}");
        assert!(first_block < 10, "it does not wait for its own latency");
    }
}

#[test]
fn a_patch_that_has_come_out_is_applied_when_a_later_one_takes_latency_out() {
    let (mut test, speakers) = settled_tone(Duration::ZERO);
    let first = test.session().patch(delayed_tone(4_800)).unwrap().applied;
    // Its graph has come out, and nobody has polled.
    for _ in 0..40 {
        speakers.render(512);
    }
    let second = test.session().patch(delayed_tone(0)).unwrap().applied;
    let [(_, first), (_, second)] = ends_of(&mut test, &speakers, first, second);
    assert_eq!(
        (first, second),
        (ChangeResult::Applied, ChangeResult::Applied)
    );
}

/// A node that is ready once its flag says so.
#[derive(Clone, Default)]
struct Waiting {
    is_ready: Arc<AtomicBool>,
}

impl Readiness for Waiting {
    fn is_ready(&self) -> bool {
        self.is_ready.load(Ordering::SeqCst)
    }
}

struct WaitingNode(Waiting);

impl Node<TestSample> for WaitingNode {
    fn prepare(
        &mut self,
        context: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        Delay(0).prepare(context)
    }

    fn readiness(&self) -> Option<Box<dyn Readiness>> {
        Some(Box::new(self.0.clone()))
    }
}

/// Returns a session on `speakers` that plays one node, which is ready when `Waiting` says so.
fn session_that_waits(speakers: &TestDevice) -> (TestSession, Waiting) {
    let waiting = Waiting::default();
    let mut test = TestSession::new(&[speakers]);
    test.start();
    speakers.render(480);
    const WAITING: Key<NoControls, TestId> = Key::new(TestId::Other(9));
    let patch = node(WAITING, Uncompared(waiting.clone()), |waiting| {
        (WaitingNode(waiting.0.clone()), NoControls)
    });
    test.session().patch(patch).unwrap();
    test.run(SECOND);
    (test, waiting)
}

fn is_pending(ready: &mut Task<(), ReadyError>) -> bool {
    matches!(ready.try_wait(), Err(TryWaitError::Pending))
}

#[test]
fn a_wait_for_readiness_ends_where_a_page_waits_for_a_click() {
    let speakers = device("speakers");
    let (mut test, waiting) = session_that_waits(&speakers);
    speakers.set_waiting_for_user(true);
    test.session().reopen_output();
    test.run(Duration::from_millis(100));
    let mut ready = test.session().ready();
    test.run(Duration::from_millis(300));
    assert!(is_pending(&mut ready), "a page also waits for a moment");
    test.run(SECOND);
    assert!(ready.is_finished(), "it waits for no click for ever");
    assert_eq!(ready.wait(), Err(ReadyError::NotRendered));

    // Asked again after the click, it waits for the node.
    speakers.set_waiting_for_user(false);
    let mut ready = test.session().ready();
    test.run(SECOND);
    assert!(is_pending(&mut ready));
    waiting.is_ready.store(true, Ordering::SeqCst);
    test.run(SECOND);
    assert!(ready.is_finished());
    assert_eq!(ready.wait(), Ok(()));
}

#[test]
fn one_who_waits_until_ready_is_looked_for_every_ten_milliseconds() {
    let speakers = device("speakers");
    let (mut test, waiting) = session_that_waits(&speakers);
    let idle = Duration::from_millis(50);
    assert_eq!(test.poll(), Some(idle));
    let mut ready = test.session().ready();
    for _ in 0..20 {
        assert_eq!(test.poll(), Some(Duration::from_millis(10)));
        test.now += Duration::from_millis(10);
        speakers.render(480);
    }
    assert!(is_pending(&mut ready));
    waiting.is_ready.store(true, Ordering::SeqCst);
    test.poll();
    assert!(ready.is_finished());
    assert_eq!(test.poll(), Some(idle));
}
