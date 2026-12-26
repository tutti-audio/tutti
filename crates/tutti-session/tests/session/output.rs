//! Playing on a sound card, with a [`Fake`] one and a clock that the test moves.

use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use cpal::{BufferSize, ErrorKind};
use tutti_session::tutti_graph::{ChannelMap, SampleRate, Samples};
use tutti_session::tutti_timeline::{At, tutti_units::Beat};
use tutti_session::web_time::Instant;
use tutti_session::{
    ApplyError, Builder, ChangeResult, Driver, Event, Events, OutputConfig, OutputError,
    OutputState, Session, Speakers, node, wire,
};
use tutti_units::Gain;

use crate::fake::Fake;
use crate::support::{Level, Part, level, level_node};

const SECOND: Duration = Duration::from_secs(1);

/// A session on whatever device is plugged in.
struct Rig {
    session: Option<Session<Part>>,
    driver: Driver<Part>,
    events: Events<Event>,
    plugged: Arc<Mutex<Option<Fake>>>,
    now: Instant,
}

impl Rig {
    fn new(device: Option<&Fake>) -> Self {
        Self::with(
            device,
            Session::builder().speakers(ChannelMap::MONO),
            |config| config,
        )
    }

    fn with(
        device: Option<&Fake>,
        builder: Builder,
        config: fn(OutputConfig) -> OutputConfig,
    ) -> Self {
        let plugged = Arc::new(Mutex::new(device.cloned()));
        let find = Arc::clone(&plugged);
        let builder = builder.output(move || {
            let device = find.lock().unwrap().as_ref()?.device();
            Some(config(OutputConfig::new(device)))
        });
        let (session, driver) = builder.build().unwrap();
        Self {
            events: session.events(),
            session: Some(session),
            driver,
            plugged,
            now: Instant::now(),
        }
    }

    fn session(&self) -> &Session<Part> {
        self.session.as_ref().unwrap()
    }

    fn plug(&self, device: Option<&Fake>) {
        *self.plugged.lock().unwrap() = device.cloned();
    }

    /// Returns how long the driver wants to sleep.
    fn poll(&mut self) -> Option<Duration> {
        let next = self.driver.poll(self.now)?;
        Some(next.saturating_duration_since(self.now))
    }

    fn wait(&mut self, time: Duration) {
        self.now += time;
        self.poll();
    }

    /// Everything reported since the last call.
    fn events(&mut self) -> Vec<Event> {
        std::iter::from_fn(|| self.events.try_next()).collect()
    }

    fn play(&self, value: f64) -> tutti_session::Applied {
        let patch = (level_node(1, value), wire(level(1), Speakers));
        self.session().patch(patch).unwrap()
    }
}

/// The names of what happened, with the device or the reason.
fn names(events: &[Event]) -> Vec<String> {
    let name = |event: &Event| match event {
        Event::OutputOpened { device, .. } => format!("opened {device}"),
        Event::OutputLost { error, .. } => format!("lost: {error}"),
        Event::OutputEnded { error, .. } => format!("ended: {error}"),
        other => format!("{other:?}"),
    };
    events.iter().map(name).collect()
}

#[test]
fn a_patch_is_heard_on_the_device() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    assert_eq!(rig.session().output_state(), OutputState::Opening);
    let applied = rig.play(2.0);
    let next = rig.poll().unwrap();
    assert!(next <= Duration::from_millis(2), "a change is on its way");
    assert_eq!(names(&rig.events()), ["opened speakers"]);
    let state = rig.session().output_state();
    assert!(matches!(state, OutputState::Playing { device, .. } if device == "speakers"));

    // Mono plays on both sides.
    assert_eq!(speakers.ask(100), [2.0; 200]);
    assert!(!applied.is_finished());
    let next = rig.poll().unwrap();
    assert_eq!(applied.wait().unwrap(), ChangeResult::Applied);
    assert!(next > Duration::from_millis(10), "nothing is on its way");
    let controls = rig.session().controls(level(1)).unwrap();
    controls.level.store(Gain::new(3.0));
    assert_eq!(speakers.ask(10), [3.0; 20]);
}

/// The driver polls only now and then, so a command and the position look at the device themselves.
#[test]
fn the_transport_follows_the_device_between_two_polls() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    speakers.ask(480);
    rig.poll();
    speakers.ask(4_800);
    let transport = rig.session().transport();
    let playing = transport.play(At::NextBlock).unwrap();
    assert_eq!(transport.position().beat, Beat::new(0.0));
    // The device may ask for one more buffer before the command arrives, here for 4,800 frames.
    speakers.ask(4_800);
    assert_eq!(transport.position().beat, Beat::new(0.0));
    speakers.ask(24_000);
    assert_eq!(transport.position().beat, Beat::new(1.0));
    assert!(!playing.is_finished());
    rig.poll();
    assert_eq!(playing.wait().unwrap(), ChangeResult::Applied);
}

#[test]
fn a_lost_device_is_replaced_and_the_song_goes_on() {
    let headphones = Fake::new("headphones");
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&headphones));
    rig.play(2.0);
    rig.poll();
    headphones.ask(480);
    rig.poll();
    let transport = rig.session().transport();
    transport.play(At::NextBlock).unwrap();
    headphones.ask(480);
    headphones.ask(24_000);
    let before = transport.position();

    rig.plug(Some(&speakers));
    headphones.report(ErrorKind::DeviceNotAvailable);
    rig.poll();
    let lost = "lost: the output device failed";
    assert_eq!(
        names(&rig.events()),
        ["opened headphones", lost, "opened speakers"]
    );
    assert_eq!(headphones.opened(), None);
    assert_eq!(transport.position().beat, before.beat);
    assert_eq!(speakers.ask(24_000), [2.0; 48_000]);
    let beats = transport.position().beat.get() - before.beat.get();
    assert!((beats - 1.0).abs() < 1e-9, "{beats}");
}

#[test]
fn without_a_device_the_session_tries_again_every_second() {
    let mut rig = Rig::new(None);
    let applied = rig.play(2.0);
    let next = rig.poll().unwrap();
    assert!(next <= SECOND && next > Duration::ZERO);
    let lost = "lost: there is no output device";
    assert_eq!(names(&rig.events()), [lost]);
    let state = rig.session().output_state();
    let is_lost =
        matches!(state, OutputState::Lost { error, .. } if error == OutputError::NoDevice);
    assert!(is_lost);

    rig.wait(SECOND);
    assert!(rig.events().is_empty(), "the same reason is reported once");
    let speakers = Fake::new("speakers");
    rig.plug(Some(&speakers));
    rig.wait(SECOND / 2);
    assert_eq!(speakers.opens(), 0);
    rig.wait(SECOND / 2);
    assert_eq!(names(&rig.events()), ["opened speakers"]);
    assert_eq!(speakers.ask(1), [2.0; 2]);
    rig.poll();
    assert_eq!(applied.wait().unwrap(), ChangeResult::Applied);
}

#[test]
fn a_device_that_stops_asking_is_opened_again() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    rig.wait(SECOND);
    speakers.ask(64);
    rig.wait(SECOND);
    rig.wait(SECOND);
    assert_eq!(speakers.opens(), 1);
    rig.wait(SECOND);
    assert_eq!(speakers.opens(), 2);
    let stalled = "lost: the output device has stopped";
    assert_eq!(
        names(&rig.events()),
        ["opened speakers", stalled, "opened speakers"]
    );
}

#[test]
fn a_device_that_closes_by_itself_is_opened_again() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    speakers.close();
    rig.poll();
    let lost = "lost: the output device failed";
    assert_eq!(
        names(&rig.events()),
        ["opened speakers", lost, "opened speakers"]
    );
}

/// Of the patches made without a device, only the last one is ever heard.
#[test]
fn the_first_sound_of_a_new_device_is_the_last_patch() {
    let mut rig = Rig::new(None);
    let first = rig.play(2.0);
    rig.poll();
    let last = rig.play(3.0);
    rig.poll();
    // Or `wait` would never return.
    assert!(first.is_finished());
    assert_eq!(first.wait().unwrap(), ChangeResult::Replaced);
    assert!(!last.is_finished());
    let speakers = Fake::new("speakers");
    rig.plug(Some(&speakers));
    rig.wait(SECOND);
    assert_eq!(speakers.ask(1), [3.0; 2]);
}

#[test]
fn a_notice_does_not_stop_the_sound() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    rig.events();
    speakers.report(ErrorKind::DeviceChanged);
    rig.poll();
    let events = rig.events();
    assert!(
        matches!(&events[..], [Event::OutputNotice(error)] if error.kind() == ErrorKind::DeviceChanged)
    );
    assert_eq!(speakers.opens(), 1);
}

#[test]
fn the_app_can_choose_another_device() {
    let speakers = Fake::new("speakers");
    let headphones = Fake::new("headphones");
    let mut rig = Rig::new(Some(&speakers));
    rig.play(2.0);
    rig.poll();
    rig.plug(Some(&headphones));
    rig.poll();
    assert_eq!(
        headphones.opens(),
        0,
        "the session stays until the app asks"
    );
    rig.session().reopen_output();
    rig.poll();
    assert_eq!(
        names(&rig.events()),
        ["opened speakers", "opened headphones"]
    );
    assert_eq!(headphones.ask(1), [2.0; 2]);
    assert_eq!(speakers.opened(), None);

    // No device at all is a choice, too.
    rig.plug(None);
    rig.session().reopen_output();
    rig.poll();
    assert_eq!(names(&rig.events()), ["lost: there is no output device"]);
    assert_eq!(headphones.opened(), None);
}

#[test]
fn the_device_plays_at_the_rate_of_the_session() {
    let both = Fake::with("both", vec![44_100, 48_000], 2);
    let mut rig = Rig::new(Some(&both));
    rig.poll();
    let config = both.opened().unwrap();
    assert_eq!((config.sample_rate, config.channels), (48_000, 2));

    let other = Fake::with("other", vec![44_100], 2);
    let mut rig = Rig::new(Some(&other));
    rig.poll();
    let refused = "lost: the device plays at 44100 Hz, and the session at 48000 Hz";
    assert_eq!(names(&rig.events()), [refused]);

    let rate = SampleRate::new(44_100.0).unwrap();
    let builder = Session::builder().sample_rate(rate);
    let mut rig = Rig::with(Some(&other), builder, |config| config);
    rig.poll();
    assert_eq!(names(&rig.events()), ["opened other"]);
}

#[test]
fn the_buffer_is_as_close_as_the_device_allows() {
    let open = |device: &Fake, config| {
        let mut rig = Rig::with(Some(device), Session::builder(), config);
        rig.poll();
        device.opened().unwrap().buffer_size
    };
    let speakers = Fake::new("speakers");
    assert_eq!(open(&speakers, |config| config), BufferSize::Fixed(512));
    let small = open(&speakers, |config| config.buffer(Samples::new(1)));
    assert_eq!(small, BufferSize::Fixed(64));
    let large = open(&speakers, |config| config.buffer(Samples::new(9_999)));
    assert_eq!(large, BufferSize::Fixed(1024));
    speakers.refuse_fixed_buffer();
    assert_eq!(open(&speakers, |config| config), BufferSize::Default);
}

#[test]
fn more_channels_than_the_speakers_stay_silent() {
    let wide = Fake::with("wide", vec![48_000], 4);
    let mut rig = Rig::new(Some(&wide));
    rig.play(2.0);
    rig.poll();
    assert_eq!(wide.ask(2), [2.0, 2.0, 0.0, 0.0, 2.0, 2.0, 0.0, 0.0]);
    let narrow = Fake::with("narrow", vec![48_000], 1);
    rig.plug(Some(&narrow));
    rig.session().reopen_output();
    rig.poll();
    assert_eq!(narrow.ask(2), [2.0; 2]);
}

#[test]
fn the_sound_ends_with_the_last_session() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    let second = rig.session().clone();
    rig.session = None;
    assert!(rig.poll().is_some());
    drop(second);
    assert_eq!(rig.poll(), None);
    drop(rig.driver);
    assert_eq!(speakers.opened(), None);
    assert!(rig.events.is_closed());
    assert_eq!(names(&[rig.events.wait().unwrap()]), ["opened speakers"]);
    assert_eq!(rig.events.wait(), None);
}

#[test]
fn a_session_whose_driver_is_dropped_is_closed() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    let applied = rig.play(2.0);
    let session = rig.session.take().unwrap();
    drop(rig.driver);
    assert!(matches!(applied.wait(), Err(ApplyError::Closed)));
    assert_eq!(session.output_state(), OutputState::Closed);
    assert!(session.events().is_closed());
    let late = session.patch(level_node(1, 1.0)).unwrap();
    assert!(matches!(late.wait(), Err(ApplyError::Closed)));
    assert_eq!(session.transport().position().beat, Beat::new(0.0));
}

/// `tutti-cpal` waits five seconds for the callbacks, and so does this test.
#[test]
fn a_device_that_is_never_closed_ends_the_session() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    speakers.keep_callbacks();
    rig.session().reopen_output();
    assert_eq!(rig.poll(), None);
    let ended = "ended: the system did not close the output device";
    assert_eq!(names(&rig.events()), ["opened speakers", ended]);
    assert!(rig.events.is_closed());
    let state = rig.session().output_state();
    assert!(matches!(state, OutputState::Ended { .. }));
    let late = rig.play(2.0);
    assert!(matches!(late.wait(), Err(ApplyError::Closed)));
}

#[test]
fn every_listener_has_its_own_events_and_counts_the_lost_ones() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    let mut late = rig.session().events();
    assert_eq!(late.try_next(), None, "it starts empty");
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    assert!(pin!(late.next()).poll(&mut context).is_pending());
    for _ in 0..Events::<Event>::CAPACITY {
        rig.session().reopen_output();
        rig.poll();
    }
    // The first list has the first `opened` on top.
    assert_eq!((rig.events.lost(), late.lost()), (1, 0));
    assert_eq!(rig.events().len(), Events::<Event>::CAPACITY);
    let next = pin!(late.next()).poll(&mut context);
    assert!(matches!(
        next,
        Poll::Ready(Some(Event::OutputOpened { .. }))
    ));
}

/// The thread of the session does what the other tests do by hand.
#[test]
fn a_started_session_runs_by_itself() {
    let speakers = Fake::new("speakers");
    let device = speakers.clone();
    let builder = Session::builder().speakers(ChannelMap::MONO);
    let builder = builder.output(move || Some(OutputConfig::new(device.device())));
    let session = builder.start::<Part>().unwrap();
    let mut events = session.events();
    if !matches!(session.output_state(), OutputState::Playing { .. }) {
        assert!(matches!(events.wait(), Some(Event::OutputOpened { .. })));
    }
    let build = |(): &()| Level::new(2.0);
    let patch = (node(level(1), (), build), wire(level(1), Speakers));
    let applied = session.patch(patch).unwrap();
    while !applied.is_finished() {
        speakers.ask(64);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(applied.wait().unwrap(), ChangeResult::Applied);
    assert_eq!(speakers.ask(1), [2.0; 2]);
    let mut events = session.events();
    drop(session);
    assert_eq!(events.wait(), None);
}
