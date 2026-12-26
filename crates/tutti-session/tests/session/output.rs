//! Playing on a sound card, with a [`Fake`] one and a clock that the test moves.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use tutti_buffers::{ChannelCount, SoundSystem, Speaker, SpeakerArrangement};
use tutti_session::tutti_audio_device::DeviceErrorKind;
use tutti_session::tutti_graph::{ChannelMap, Frame, SampleRate, Samples};
use tutti_session::tutti_timeline::tutti_music::MeterMap;
use tutti_session::tutti_timeline::{At, PlayState, StopMode, tutti_units::Beat};
use tutti_session::web_time::Instant;
use tutti_session::{
    Applied, ApplyError, ChangeResult, Driver, Event, Events, OutputConfig, OutputError,
    OutputState, Session, SessionBuilder, Speakers, TransportControls, node, wire,
};
use tutti_units::Gain;

use crate::fake::Fake;
use crate::support::{Level, Part, level, level_node, numbers, numbers_node};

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
        builder: SessionBuilder,
        config: fn(OutputConfig) -> OutputConfig,
    ) -> Self {
        let plugged = Arc::new(Mutex::new(device.cloned()));
        let find = Arc::clone(&plugged);
        let builder = builder.output(move || {
            let device = find.lock().unwrap().clone()?;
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

    fn play(&self, value: f64) -> Applied {
        let patch = (level_node(1, value), wire(level(1), Speakers));
        self.session().patch(patch).unwrap().applied
    }
}

/// Ends the test if `applied` would wait for ever.
#[track_caller]
fn end(applied: Applied) -> Result<ChangeResult, ApplyError> {
    assert!(applied.is_finished());
    applied.wait()
}

/// Ends the test if there would be no event for ever.
#[track_caller]
fn wait(events: &mut Events<Event>) -> Option<Event> {
    let end = std::time::Instant::now() + 20 * SECOND;
    while std::time::Instant::now() < end {
        if events.is_closed() {
            return events.wait();
        }
        if let Some(event) = events.try_next() {
            return Some(event);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("no event");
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
    assert_eq!(end(applied).unwrap(), ChangeResult::Applied);
    assert!(next > Duration::from_millis(10), "nothing is on its way");
    let controls = rig.session().controls(level(1)).unwrap();
    controls.now().level.store(Gain::new(3.0));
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
    assert_eq!(end(playing).unwrap(), ChangeResult::Applied);
}

#[test]
fn a_lost_device_is_replaced_and_the_song_goes_on() {
    let headphones = Fake::new("headphones");
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&headphones));
    rig.play(2.0);
    rig.poll();
    headphones.ask(480);
    rig.wait(SECOND);
    let transport = rig.session().transport();
    transport.play(At::NextBlock).unwrap();
    headphones.ask(480);
    headphones.ask(24_000);
    let before = transport.position();

    rig.plug(Some(&speakers));
    headphones.report(DeviceErrorKind::NotAvailable);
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
    let transport = rig.session().transport();
    let playing = transport.play(At::NextBlock).unwrap();
    let next = rig.poll().unwrap();
    // Nobody waits for a device that may never come.
    assert_eq!(end(applied).unwrap(), ChangeResult::NotHeard);
    assert_eq!(end(playing).unwrap(), ChangeResult::NotHeard);
    let meter = transport.set_meter(MeterMap::default(), At::Frame(Frame::new(9_999)));
    assert!(next <= SECOND && next > Duration::ZERO);
    let lost = "lost: there is no output device, or the app gave none";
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
    assert_eq!(speakers.ask(1), [2.0; 2], "the patch is made all the same");
    rig.poll();
    assert_eq!(end(meter.unwrap()).unwrap(), ChangeResult::NotHeard);
    let state = transport.position().state;
    assert_eq!(state, PlayState::Playing);
}

/// It opens, and then no frame is ever rendered.
#[test]
fn a_device_that_never_asks_for_sound_lets_nobody_wait() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    let applied = rig.play(2.0);
    let playing = rig.session().transport().play(At::NextBlock).unwrap();
    rig.poll();
    assert!(!applied.is_finished() && !playing.is_finished());
    rig.wait(SECOND);
    rig.wait(2 * SECOND);
    assert_eq!(speakers.opens(), 2, "it is opened again at once");
    assert_eq!(end(applied).unwrap(), ChangeResult::NotHeard);
    assert_eq!(end(playing).unwrap(), ChangeResult::NotHeard);
}

/// The driver sees that they were heard only when the device is gone.
#[test]
fn changes_that_a_lost_device_played_were_heard() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    let applied = rig.play(2.0);
    let playing = rig.session().transport().play(At::NextBlock).unwrap();
    rig.poll();
    assert_eq!(speakers.ask(480), [2.0; 960]);
    speakers.ask(4_800);
    assert!(!applied.is_finished() && !playing.is_finished());
    rig.plug(None);
    speakers.report(DeviceErrorKind::NotAvailable);
    rig.poll();
    assert_eq!(end(applied).unwrap(), ChangeResult::Applied);
    assert_eq!(end(playing).unwrap(), ChangeResult::Applied);
}

/// What waits is heard on the next device, so it does not end in between.
#[test]
fn a_change_of_the_device_ends_no_change() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    speakers.ask(64);
    rig.poll();
    let applied = rig.play(2.0);
    let stop = rig
        .session()
        .transport()
        .stop(StopMode::Pause, At::NextBlock);
    rig.session().reopen_output();
    rig.poll();
    let stop = stop.unwrap();
    assert!(!applied.is_finished() && !stop.is_finished());
    speakers.ask(64);
    speakers.ask(64);
    rig.poll();
    assert_eq!(end(applied).unwrap(), ChangeResult::Applied);
    assert_eq!(end(stop).unwrap(), ChangeResult::Applied);
}

/// The session waits for the function that chooses the output, so that one cannot wait for the
/// session.
#[test]
fn a_function_that_waits_for_the_session_loses_the_output_instead() {
    type Wait = Box<dyn FnOnce() + Send>;
    fn poll(future: Pin<&mut dyn Future<Output = ()>>) {
        let _ = future.poll(&mut Context::from_waker(Waker::noop()));
    }
    let waits: Arc<Mutex<Option<Wait>>> = Arc::default();
    let speakers = Fake::new("speakers");
    let (find, device) = (Arc::clone(&waits), speakers.clone());
    let builder = Session::builder().output(move || {
        let wait = find.lock().unwrap_or_else(PoisonError::into_inner).take();
        wait.into_iter().for_each(|wait| wait());
        Some(OutputConfig::new(device.clone()))
    });
    let (session, mut driver) = builder.build::<Part>().unwrap();
    let mut now = Instant::now();
    let change = || {
        let meter = MeterMap::default();
        let later = At::Frame(Frame::new(9_999_999));
        session.transport().set_meter(meter, later).unwrap()
    };
    let replaced = |session: &Session<Part>| {
        let first = session.patch(level_node(1, 1.0)).unwrap().applied;
        session.patch(level_node(1, 2.0)).unwrap();
        first
    };
    let mut full = session.events();
    let ended = [replaced(&session), replaced(&session)];
    let waits_for_ever: [fn(Applied, Events<Event>); 4] = [
        |applied, _| drop(applied.wait()),
        |applied, _| poll(pin!(async { drop(applied.await) })),
        |_, mut events| while events.wait().is_some() {},
        |_, mut events| poll(pin!(async { while events.next().await.is_some() {} })),
    ];
    let [one, two] = ended;
    let returns_at_once: [Wait; 1] = [Box::new(move || {
        assert_eq!(one.wait().unwrap(), ChangeResult::Replaced);
        poll(pin!(async { drop(two.await) }));
        assert!(full.wait().is_some());
    })];
    let mut choose = |wait: Wait| {
        *waits.lock().unwrap_or_else(PoisonError::into_inner) = Some(wait);
        session.reopen_output();
        driver.poll(now);
        let state = session.output_state();
        now += SECOND;
        driver.poll(now);
        assert!(matches!(
            session.output_state(),
            OutputState::Playing { .. }
        ));
        state
    };
    for wait in waits_for_ever {
        let (applied, events) = (change(), session.events());
        let state = choose(Box::new(move || wait(applied, events)));
        let OutputState::Lost { error, .. } = state else {
            panic!("{state:?}");
        };
        assert_eq!(error, OutputError::FindPanicked);
    }
    for wait in returns_at_once {
        let state = choose(wait);
        assert!(matches!(state, OutputState::Playing { .. }), "{state:?}");
    }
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
    rig.wait(SECOND);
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
    assert_eq!(end(first).unwrap(), ChangeResult::NotHeard);
    assert_eq!(end(last).unwrap(), ChangeResult::NotHeard);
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
    speakers.report(DeviceErrorKind::Moved);
    rig.poll();
    let events = rig.events();
    assert!(
        matches!(&events[..], [Event::OutputNotice(error)] if error.kind() == DeviceErrorKind::Moved)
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
    assert_eq!(
        names(&rig.events()),
        ["lost: there is no output device, or the app gave none"]
    );
    assert_eq!(headphones.opened(), None);
}

/// The rate of the device that `session` plays on.
#[track_caller]
fn sample_rate(session: &Session<Part>) -> f64 {
    match session.output_state() {
        OutputState::Playing { sample_rate, .. } => sample_rate.get(),
        state => panic!("{state:?}"),
    }
}

#[test]
fn the_device_plays_at_the_rate_of_the_session() {
    let both = Fake::with("both", &[44_100.0, 48_000.0], ChannelMap::STEREO);
    let mut rig = Rig::new(Some(&both));
    rig.poll();
    let opened = both.opened().unwrap();
    assert_eq!(opened.sample_rate, SampleRate::HZ_48000);
    assert_eq!(opened.channels, ChannelMap::STEREO);
    assert_eq!(opened.buffer_size, Some(Samples::new(512)));
    assert_eq!(sample_rate(rig.session()), 48_000.0);
}

#[test]
fn a_device_without_the_rate_of_the_session_plays_the_same() {
    let other = Fake::with("other", &[44_100.0], ChannelMap::STEREO);
    let mut rig = Rig::new(Some(&other));
    rig.play(2.0);
    rig.poll();
    assert_eq!(sample_rate(rig.session()), 44_100.0);
    let events = rig.events();
    let [Event::OutputOpened { sample_rate, .. }] = events[..] else {
        panic!("{events:?}")
    };
    assert_eq!(sample_rate.get(), 44_100.0);
    let opened = other.opened().unwrap();
    // As long as 512 frames of the session.
    assert_eq!(opened.buffer_size, Some(Samples::new(470)));

    let transport = rig.session().transport();
    transport.play(At::NextBlock).unwrap();
    other.ask(4_410);
    let start = transport.position().beat;
    assert!(start > Beat::new(0.0));
    let heard = other.ask(22_050);
    assert!(
        heard[2_000..]
            .iter()
            .all(|value| (value - 2.0).abs() < 1e-3)
    );
    // Half a second is a beat, at whichever rate.
    let beats = transport.position().beat.get() - start.get();
    assert!((beats - 1.0).abs() < 1e-9, "{beats}");

    // A session with the rate of the device needs no conversion.
    let rate = SampleRate::new(44_100.0).unwrap();
    let builder = Session::builder().sample_rate(rate);
    let mut rig = Rig::with(Some(&other), builder, OutputConfig::exact_sample_rate);
    rig.poll();
    assert_eq!(names(&rig.events()), ["opened other"]);
}

#[test]
fn a_device_that_cannot_play_at_the_exact_rate_is_refused() {
    let refused = |rate, config| {
        let other = Fake::with("other", &[44_100.0], ChannelMap::STEREO);
        let builder = Session::builder().sample_rate(SampleRate::new(rate).unwrap());
        let mut rig = Rig::with(Some(&other), builder, config);
        rig.poll();
        assert_eq!(other.opened(), None);
        names(&rig.events()).join(", ")
    };
    assert_eq!(
        refused(48_000.0, OutputConfig::exact_sample_rate),
        "lost: the device plays at 44100 Hz, and the session at 48000 Hz"
    );
    // There is no conversion from this rate.
    assert_eq!(
        refused(44_100.5, |config| config),
        "lost: the device plays at 44100 Hz, and the session at 44100.5 Hz"
    );
}

#[test]
fn the_app_can_choose_the_buffer_size() {
    let open = |rate, config| {
        let device = Fake::with("device", &[rate], ChannelMap::STEREO);
        let mut rig = Rig::with(Some(&device), Session::builder(), config);
        rig.poll();
        device.opened().unwrap().buffer_size.unwrap().get()
    };
    assert_eq!(
        open(48_000.0, |config| config.buffer_size(Samples::new(64))),
        64
    );
    assert_eq!(
        open(48_000.0, |config| config.buffer_size(Samples::new(0))),
        1
    );
    // 940.8 frames are 512 of the session. One of 941 could take 513.
    assert_eq!(open(88_200.0, |config| config), 940);
}

#[test]
fn more_channels_than_the_speakers_stay_silent() {
    let wide = Fake::with("wide", &[48_000.0], SoundSystem::Quad.into());
    let mut rig = Rig::new(Some(&wide));
    rig.play(2.0);
    rig.poll();
    assert_eq!(wide.ask(2), [2.0, 2.0, 0.0, 0.0, 2.0, 2.0, 0.0, 0.0]);
    let narrow = Fake::with("narrow", &[48_000.0], ChannelMap::MONO);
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
    assert_eq!(speakers.opened(), None);
    assert!(matches!(end(applied), Err(ApplyError::Closed)));
    assert_eq!(session.output_state(), OutputState::Closed);
    assert!(session.events().is_closed());
    let late = session.patch(level_node(1, 1.0)).unwrap().applied;
    assert!(matches!(end(late), Err(ApplyError::Closed)));
    assert_eq!(session.transport().position().beat, Beat::new(0.0));
}

/// `tutti-audio-device` waits five seconds for the callbacks, and so does this test.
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
    rig.session().reopen_output();
    assert_eq!(rig.poll(), None);
    let state = rig.session().output_state();
    assert!(matches!(state, OutputState::Ended { .. }));
    let late = rig.play(2.0);
    assert!(matches!(end(late), Err(ApplyError::Closed)));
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
    let builder = builder.output(move || Some(OutputConfig::new(device.clone())));
    let session = builder.start::<Part>().unwrap();
    let mut events = session.events();
    if !matches!(session.output_state(), OutputState::Playing { .. }) {
        assert!(matches!(
            wait(&mut events),
            Some(Event::OutputOpened { .. })
        ));
    }
    let build = |(): &()| Level::new(2.0);
    let patch = (node(level(1), (), build), wire(level(1), Speakers));
    let applied = session.patch(patch).unwrap().applied;
    let start = std::time::Instant::now();
    while !applied.is_finished() && start.elapsed() < 20 * SECOND {
        speakers.ask(64);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(end(applied).unwrap(), ChangeResult::Applied);
    assert_eq!(speakers.ask(1), [2.0; 2]);
    let mut events = session.events();
    drop(session);
    assert_eq!(wait(&mut events), None);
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
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    let mut events = rig.session().events();
    let transport = rig.session().transport();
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
    speakers.report(DeviceErrorKind::Moved);
    // On a thread, so that a deadlock fails.
    let mut driver = rig.driver;
    let thread = std::thread::spawn(move || {
        driver.poll(rig.now);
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

/// Closing a device can take seconds.
#[test]
fn a_command_while_the_device_closes_starts_at_the_next_frame() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    speakers.ask(48_000);
    let transport = rig.session().transport();
    speakers.on_close(move || {
        transport.play(At::NextBlock).unwrap();
    });
    rig.session().reopen_output();
    rig.poll();
    // The device could have asked for one more buffer, of up to 48,000 frames.
    speakers.ask(48_000);
    let transport = rig.session().transport();
    assert_eq!(transport.position().beat, Beat::new(0.0));
    speakers.ask(24_000);
    assert_eq!(transport.position().beat, Beat::new(1.0));
}

/// The device renders until it is closed, however long ago the driver looked at it.
#[test]
fn a_command_during_a_change_of_the_device_starts_at_the_next_frame() {
    let speakers = Fake::new("speakers");
    let command = Arc::new(Mutex::new(None::<TransportControls>));
    let (device, taken) = (speakers.clone(), Arc::clone(&command));
    let builder = Session::builder().output(move || {
        if let Some(transport) = taken.lock().unwrap().take() {
            transport.play(At::NextBlock).unwrap();
        }
        Some(OutputConfig::new(device.clone()))
    });
    let (session, mut driver) = builder.build::<Part>().unwrap();
    let now = Instant::now();
    driver.poll(now);
    speakers.ask(48_000);
    *command.lock().unwrap() = Some(session.transport());
    session.reopen_output();
    driver.poll(now);
    assert_eq!(session.transport().position().beat, Beat::new(0.0));
    speakers.ask(24_000);
    assert_eq!(session.transport().position().beat, Beat::new(1.0));
}

#[test]
fn a_device_that_is_lost_again_and_again_is_not_opened_all_the_time() {
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    let end = rig.now + 3 * SECOND;
    while rig.now < end {
        speakers.report(DeviceErrorKind::NotAvailable);
        let sleep = rig.poll().unwrap();
        rig.now += sleep;
    }
    assert_eq!(speakers.opens(), 3);
    rig.poll();
    speakers.report(DeviceErrorKind::NotAvailable);
    rig.poll();
    let opens = speakers.opens();
    rig.session().reopen_output();
    rig.poll();
    assert_eq!(speakers.opens(), opens + 1, "the app does not have to wait");
}

#[test]
fn a_function_that_panics_does_not_end_the_session() {
    let panics = Arc::new(AtomicBool::new(true));
    let speakers = Fake::new("speakers");
    let (find, device) = (Arc::clone(&panics), speakers.clone());
    let builder = Session::builder().output(move || {
        assert!(!find.load(Ordering::Relaxed), "in the function of the app");
        Some(OutputConfig::new(device.clone()))
    });
    let (session, mut driver) = builder.build::<Part>().unwrap();
    let now = Instant::now();
    driver.poll(now);
    let state = session.output_state();
    let error = OutputError::FindPanicked;
    assert!(matches!(state, OutputState::Lost { error: found, .. } if found == error));
    panics.store(false, Ordering::Relaxed);
    driver.poll(now + SECOND);
    assert!(speakers.opened().is_some());
}

#[test]
fn a_device_that_cannot_be_opened_is_tried_again() {
    let speakers = Fake::new("speakers");
    speakers.refuse_to_open(true);
    let mut rig = Rig::new(Some(&speakers));
    rig.play(2.0);
    rig.poll();
    assert_eq!(names(&rig.events()), ["lost: the output device failed"]);
    speakers.refuse_to_open(false);
    rig.wait(SECOND);
    assert_eq!(names(&rig.events()), ["opened speakers"]);
    assert_eq!(speakers.ask(1), [2.0; 2]);
}

#[test]
fn a_device_that_does_not_play_is_tried_again() {
    let speakers = Fake::new("speakers");
    speakers.refuse_to_play(true);
    let mut rig = Rig::new(Some(&speakers));
    let applied = rig.play(2.0);
    rig.poll();
    assert_eq!(end(applied).unwrap(), ChangeResult::NotHeard);
    assert_eq!(names(&rig.events()), ["lost: the output device failed"]);
    assert_eq!(speakers.opened(), None);
    speakers.refuse_to_play(false);
    rig.wait(SECOND);
    assert_eq!(names(&rig.events()), ["opened speakers"]);
    assert_eq!(speakers.ask(1), [2.0; 2]);
}

#[test]
fn frames_that_a_device_asks_for_at_once_count() {
    let speakers = Fake::new("speakers");
    speakers.ask_early(4_800);
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    let transport = rig.session().transport();
    transport.play(At::Frame(Frame::new(9_600))).unwrap();
    speakers.ask(4_800);
    assert_eq!(transport.position().beat, Beat::new(0.0));
    speakers.ask(24_000);
    assert_eq!(transport.position().beat, Beat::new(1.0));
}

/// Speakers in this order.
fn speakers<const N: usize>(list: [Speaker; N]) -> ChannelMap {
    SpeakerArrangement::new(list).unwrap().into()
}

/// Opens a device with the channels `of_device` for speakers with `channels`, which have the values 1, 2
/// and so on, and returns one frame of it.
fn frame(channels: ChannelMap, of_device: ChannelMap) -> Vec<f32> {
    let width = of_device.channels();
    let device = Fake::with("device", &[48_000.0], of_device);
    let builder = Session::builder().speakers(channels);
    let mut rig = Rig::with(Some(&device), builder, |config| config);
    let patch = (numbers_node(1, channels), wire(numbers(1), Speakers));
    rig.session().patch(patch).unwrap();
    rig.poll();
    let state = rig.session().output_state();
    let is_width = |found: ChannelCount| found == width;
    assert!(matches!(state, OutputState::Playing { channels, .. } if is_width(channels)));
    assert!(matches!(
        rig.events()[..],
        [Event::OutputOpened { channels, .. }] if is_width(channels)
    ));
    // Any block is the same.
    device.ask(64);
    device.ask(1)
}

fn close(frame: &[f32], expected: &[f32]) {
    let mut pairs = frame.iter().zip(expected);
    let is_close = pairs.all(|(a, b)| (a - b).abs() < 1e-5);
    assert!(
        is_close && frame.len() == expected.len(),
        "{frame:?} {expected:?}"
    );
}

/// The level at which BS.775 adds a channel to another one.
const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[test]
fn a_device_with_the_same_speakers_plays_them_straight() {
    assert_eq!(frame(ChannelMap::STEREO, ChannelMap::STEREO), [1.0, 2.0]);
    let surround = SoundSystem::Surround51.into();
    assert_eq!(frame(surround, surround), [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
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
    let alsa = speakers(alsa);
    let quad = SoundSystem::Quad.into();
    let surround = SoundSystem::Surround51.into();
    // The sides are the back where a device has only one of the two pairs.
    assert_eq!(frame(surround, alsa), [1.0, 2.0, 5.0, 6.0, 3.0, 4.0]);
    assert_eq!(frame(quad, alsa), [1.0, 2.0, 3.0, 4.0, 0.0, 0.0]);
    assert_eq!(frame(quad, surround), [1.0, 2.0, 0.0, 0.0, 3.0, 4.0]);
    let without_low = SoundSystem::Surround50.into();
    assert_eq!(frame(without_low, surround), [1.0, 2.0, 3.0, 0.0, 4.0, 5.0]);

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
    let found = frame(SoundSystem::Surround71.into(), speakers(eight));
    assert_eq!(found, [1.0, 2.0, 3.0, 4.0, 7.0, 8.0, 5.0, 6.0]);

    // As many channels, in another order.
    let swapped = speakers([FrontRight, FrontLeft]);
    assert_eq!(frame(swapped, ChannelMap::STEREO), [2.0, 1.0]);
    assert_eq!(frame(ChannelMap::STEREO, swapped), [2.0, 1.0]);

    // Mono plays on both front speakers, wherever they are.
    let centre_first = speakers([FrontCenter, FrontLeft, FrontRight]);
    assert_eq!(frame(ChannelMap::MONO, centre_first), [0.0, 1.0, 1.0]);
}

/// A speaker that the device does not have plays on others, even if the device has as many channels.
#[test]
fn a_missing_speaker_is_mixed_into_the_others() {
    use Speaker::{BackCenter, FrontCenter, FrontLeft, FrontRight};
    let quad = SoundSystem::Quad.into();
    let front = speakers([FrontLeft, FrontRight, FrontCenter]);
    let centre = HALF * 3.0;
    close(&frame(front, quad), &[1.0 + centre, 2.0 + centre, 0.0, 0.0]);
    // Left, centre and right, and one at the back.
    let around = speakers([FrontLeft, FrontRight, FrontCenter, BackCenter]);
    let back = HALF * 4.0;
    let expected = [1.0 + centre, 2.0 + centre, back, back];
    close(&frame(around, quad), &expected);
    // On a wider device, only the one at the back is missing.
    let expected = [1.0, 2.0, 3.0, 0.0, back, back];
    close(&frame(around, SoundSystem::Surround51.into()), &expected);
}

#[test]
fn a_device_with_fewer_channels_plays_all_of_the_sound() {
    assert_eq!(frame(ChannelMap::STEREO, ChannelMap::MONO), [1.5]);
    // Left, right, centre, low frequencies, and the sides, by ITU-R BS.775.
    let surround = SoundSystem::Surround51.into();
    let (left, right) = (1.0 + HALF * (3.0 + 5.0), 2.0 + HALF * (3.0 + 6.0));
    close(&frame(surround, ChannelMap::STEREO), &[left, right]);
    close(&frame(surround, ChannelMap::MONO), &[HALF * (left + right)]);
    // The sides of 5.1 are the back of quad.
    close(
        &frame(surround, SoundSystem::Quad.into()),
        &[1.0 + HALF * 3.0, 2.0 + HALF * 3.0, 5.0, 6.0],
    );
    // From 7.1, the front stays as it is, and the back goes to the sides.
    let found = frame(SoundSystem::Surround71.into(), surround);
    close(&found[..4], &[1.0, 2.0, 3.0, 4.0]);
    assert!(found[4] > 5.0 && found[5] > 6.0, "{found:?}");
}

/// Nothing says where these belong, and playing only some of them would lose the others.
#[test]
fn numbered_channels_play_in_order_and_are_not_mixed() {
    let numbered = |count| ChannelMap::Discrete(ChannelCount::from_count(count));
    assert_eq!(frame(numbered(4), numbered(4)), [1.0, 2.0, 3.0, 4.0]);
    let surround = SoundSystem::Surround51.into();
    assert_eq!(frame(numbered(3), surround), [1.0, 2.0, 3.0, 0.0, 0.0, 0.0]);
    let quad = SoundSystem::Quad.into();
    assert_eq!(frame(quad, numbered(5)), [1.0, 2.0, 3.0, 4.0, 0.0]);
    assert_eq!(frame(ChannelMap::MONO, numbered(3)), [1.0, 1.0, 0.0]);
    // Speakers with names can be mixed for it all the same.
    assert_eq!(frame(surround, numbered(4)).len(), 4);

    let narrow = Fake::new("narrow");
    let builder = Session::builder().speakers(numbered(4));
    let mut rig = Rig::with(Some(&narrow), builder, |config| config);
    rig.poll();
    let refused = "lost: the device has 2 channels, and the speakers 4, which cannot be mixed down";
    assert_eq!(names(&rig.events()), [refused]);
}

/// The speakers of a layout.
fn listed(channels: &ChannelMap) -> &[Speaker] {
    let ChannelMap::Speakers(speakers) = channels else {
        panic!("{channels:?} has no speakers");
    };
    speakers.as_slice()
}

/// Whether sound with `channels` has something for `speaker`, on any device that has it.
fn is_filled(channels: ChannelMap, speaker: Speaker) -> bool {
    // Mono plays on these two, and not in the centre.
    let is_front = matches!(speaker, Speaker::FrontLeft | Speaker::FrontRight);
    is_front || (channels != ChannelMap::MONO && listed(&channels).contains(&speaker))
}

/// A mono signal takes its own way to the speakers, which has to end in the mix too.
#[test]
fn a_mono_signal_is_mixed_down_too() {
    let device = Fake::with("device", &[48_000.0], ChannelMap::MONO);
    let mut rig = Rig::with(Some(&device), Session::builder(), |config| config);
    let patch = (
        numbers_node(1, ChannelMap::MONO),
        wire(numbers(1), Speakers),
    );
    rig.session().patch(patch).unwrap();
    rig.poll();
    device.ask(64);
    close(&device.ask(1), &[1.0]);
}

/// Several channels can be of no speaker, and none of them is another one's.
#[test]
fn channels_without_a_speaker_play_in_order() {
    let unassigned = speakers([Speaker::Unassigned, Speaker::Unassigned]);
    assert_eq!(frame(unassigned, unassigned), [1.0, 2.0]);
    assert_eq!(frame(ChannelMap::STEREO, unassigned), [1.0, 2.0]);
    assert_eq!(frame(ChannelMap::MONO, unassigned), [1.0, 1.0]);
}

/// Only what the device has no speaker for is mixed: the two pairs stay apart.
#[test]
fn the_top_is_mixed_into_the_floor() {
    let found = frame(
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
            let found = frame(channels, device);
            // What the sound has none for may be silent, and nothing else.
            let expected = |&(speaker, _): &(&Speaker, _)| is_filled(channels, *speaker);
            let speakers = listed(&device).iter().zip(&found);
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
    let speakers = Fake::new("speakers");
    let mut rig = Rig::new(Some(&speakers));
    rig.poll();
    speakers.ask(64);
    rig.poll();
    assert_eq!(rig.poll().unwrap(), Duration::from_millis(50));
    let transport = rig.session().transport();
    transport.play(At::Frame(Frame::new(1_024))).unwrap();
    assert_eq!(rig.poll().unwrap(), Duration::from_millis(20));
}
