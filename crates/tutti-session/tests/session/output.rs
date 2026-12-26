//! Playing on a sound card, with a [`Fake`] one and a clock that the test moves.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use cpal::{BufferSize, ErrorKind};
use tutti_buffers::{ChannelCount, SoundSystem};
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
    let transport = rig.session().transport();
    let playing = transport.play(At::NextBlock).unwrap();
    let next = rig.poll().unwrap();
    // Nobody waits for a device that may never come.
    assert_eq!(end(applied).unwrap(), ChangeResult::NotHeard);
    assert_eq!(end(playing).unwrap(), ChangeResult::NotHeard);
    let meter = transport.set_meter(MeterMap::default(), At::Frame(Frame::new(9_999)));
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
    speakers.report(ErrorKind::DeviceNotAvailable);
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
        Some(OutputConfig::new(device.device()))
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
    let both = Fake::with("both", vec![44_100, 48_000], 2);
    let mut rig = Rig::new(Some(&both));
    rig.poll();
    let config = both.opened().unwrap();
    assert_eq!((config.sample_rate, config.channels), (48_000, 2));

    let opened = both.opened().unwrap();
    assert_eq!(opened.buffer_size, BufferSize::Fixed(512));
    assert_eq!(sample_rate(rig.session()), 48_000.0);
}

#[test]
fn a_device_without_the_rate_of_the_session_plays_the_same() {
    let other = Fake::with("other", vec![44_100], 2);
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
    assert_eq!(opened.buffer_size, BufferSize::Fixed(470));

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

    // The device's own rate comes before its highest one.
    let slow = Fake::with("slow", vec![32_000, 96_000], 2);
    let mut rig = Rig::new(Some(&slow));
    rig.poll();
    assert_eq!(slow.opened().unwrap().sample_rate, 32_000);

    // A session with the rate of the device needs no conversion.
    let rate = SampleRate::new(44_100.0).unwrap();
    let builder = Session::builder().sample_rate(rate);
    let mut rig = Rig::with(Some(&other), builder, OutputConfig::exact_sample_rate);
    rig.poll();
    assert_eq!(names(&rig.events()), ["opened other"]);
}

#[test]
fn a_device_that_cannot_play_at_the_exact_rate_is_refused() {
    use cpal::SampleFormat::{DsdU8, F32};
    let refused = |rate, formats: &[_], config| {
        let other = Fake::with_formats("other", formats.to_vec(), 2);
        let builder = Session::builder().sample_rate(SampleRate::new(rate).unwrap());
        let mut rig = Rig::with(Some(&other), builder, config);
        rig.poll();
        assert_eq!(other.opened(), None);
        names(&rig.events()).join(", ")
    };
    let exact = OutputConfig::exact_sample_rate;
    let lost = "lost: the device plays at 44100 Hz, and the session at 48000 Hz";
    assert_eq!(refused(48_000.0, &[(44_100, F32)], exact), lost);
    assert_eq!(
        refused(48_000.0, &[(44_100, DsdU8), (96_000, F32)], exact),
        lost
    );
    // Here the rate is right.
    let format = refused(48_000.0, &[(48_000, DsdU8), (44_100, F32)], exact);
    assert_eq!(
        format,
        "lost: the sample format dsdu8 of the device is not supported"
    );
    // There is no conversion from this rate. The error has the default rate of the device.
    let half = refused(44_100.5, &[(48_000, F32), (44_100, F32)], |config| config);
    let lost = "lost: the device plays at 48000 Hz, and the session at 44100.5 Hz";
    assert_eq!(half, lost);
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
    let small = open(&speakers, |config| config.buffer_size(Samples::new(1)));
    assert_eq!(small, BufferSize::Fixed(64));
    let large = open(&speakers, |config| config.buffer_size(Samples::new(9_999)));
    assert_eq!(large, BufferSize::Fixed(1024));
    // 940.8 frames are 512 of the session. One of 941 could take 513.
    let fast = Fake::with("fast", vec![88_200], 2);
    assert_eq!(open(&fast, |config| config), BufferSize::Fixed(940));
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
    assert_eq!(speakers.opened(), None);
    assert!(matches!(end(applied), Err(ApplyError::Closed)));
    assert_eq!(session.output_state(), OutputState::Closed);
    assert!(session.events().is_closed());
    let late = session.patch(level_node(1, 1.0)).unwrap().applied;
    assert!(matches!(end(late), Err(ApplyError::Closed)));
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
    let builder = builder.output(move || Some(OutputConfig::new(device.device())));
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
    speakers.report(ErrorKind::DeviceChanged);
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
        Some(OutputConfig::new(device.device()))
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
        speakers.report(ErrorKind::DeviceNotAvailable);
        let sleep = rig.poll().unwrap();
        rig.now += sleep;
    }
    assert_eq!(speakers.opens(), 3);
    rig.poll();
    speakers.report(ErrorKind::DeviceNotAvailable);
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
        Some(OutputConfig::new(device.device()))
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

#[test]
fn the_best_format_at_the_rate_is_opened() {
    use cpal::SampleFormat::{DsdU8, F32, I16, I32, U8};
    let open = |formats: &[(u32, cpal::SampleFormat)]| {
        let device = Fake::with_formats("device", formats.to_vec(), 2);
        let mut rig = Rig::new(Some(&device));
        rig.poll();
        (device.opened_format(), names(&rig.events()))
    };
    let (rate, other) = (48_000, 44_100);
    let (format, _) = open(&[
        (other, F32),
        (rate, I32),
        (rate, I16),
        (rate, U8),
        (rate, DsdU8),
    ]);
    assert_eq!(format, Some(I32));
    let (format, _) = open(&[(other, I16), (rate, I32), (rate, I16)]);
    assert_eq!(
        format,
        Some(I16),
        "that of the default is not converted twice"
    );
    let (format, _) = open(&[(rate, DsdU8), (rate, I16)]);
    assert_eq!(format, Some(I16));
    // The rate matters more than the format of the default, and one that plays more than both.
    let (format, _) = open(&[(other, F32), (rate, U8)]);
    assert_eq!(format, Some(U8));
    let (format, _) = open(&[(other, DsdU8), (other, U8), (other, I16)]);
    assert_eq!(format, Some(I16));
    let device = Fake::with_formats(
        "device",
        vec![(192_000, DsdU8), (96_000, I16), (32_000, F32)],
        2,
    );
    let mut rig = Rig::new(Some(&device));
    rig.poll();
    assert_eq!(
        sample_rate(rig.session()),
        32_000.0,
        "the best format, at its rate"
    );
    let device = Fake::with_formats("device", vec![(192_000, DsdU8), (192_000, F32)], 2);
    device.play_from(8_000);
    let builder = Session::builder().sample_rate(SampleRate::new(4_000.0).unwrap());
    let mut rig = Rig::with(Some(&device), builder, |config| config);
    rig.poll();
    assert_eq!(sample_rate(rig.session()), 48_000.0, "a usual rate");
    let (format, events) = open(&[(rate, DsdU8)]);
    assert_eq!(format, None);
    assert_eq!(events.len(), 1);
    assert!(events[0].contains("is not supported"), "{events:?}");
}

/// Opens a device with `width` channels for speakers with `channels`, which have the values 1, 2 and so
/// on, and returns one frame of it.
fn frame(channels: ChannelMap, width: u16) -> Vec<f32> {
    let device = Fake::with("device", vec![48_000], width);
    let builder = Session::builder().speakers(channels);
    let mut rig = Rig::with(Some(&device), builder, |config| config);
    let patch = (numbers_node(1, channels), wire(numbers(1), Speakers));
    rig.session().patch(patch).unwrap();
    rig.poll();
    let state = rig.session().output_state();
    let is_width = |found: ChannelCount| found.count() == usize::from(width);
    assert!(matches!(state, OutputState::Playing { channels, .. } if is_width(channels)));
    assert!(matches!(
        rig.events()[..],
        [Event::OutputOpened { channels, .. }] if is_width(channels)
    ));
    // Any block is the same.
    device.ask(64);
    device.ask(1)
}

/// Each channel of the speakers is one of the device.
#[test]
fn a_device_with_enough_channels_plays_them_straight() {
    assert_eq!(frame(ChannelMap::STEREO, 2), [1.0, 2.0]);
    assert_eq!(frame(ChannelMap::STEREO, 3), [1.0, 2.0, 0.0]);
    let surround = SoundSystem::Surround51.into();
    let all = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    assert_eq!(frame(surround, 6), all);
    assert_eq!(frame(surround, 8)[..6], all);
}

#[test]
fn a_device_with_fewer_channels_plays_all_of_the_sound() {
    assert_eq!(frame(ChannelMap::STEREO, 1), [1.5]);
    // Left, right, centre, low frequencies, and the sides, by ITU-R BS.775.
    let surround = SoundSystem::Surround51.into();
    let half = std::f32::consts::FRAC_1_SQRT_2;
    let (left, right) = (1.0 + half * (3.0 + 5.0), 2.0 + half * (3.0 + 6.0));
    let close = |frame: &[f32], expected: &[f32]| {
        let pairs = frame.iter().zip(expected);
        assert_eq!(frame.len(), expected.len());
        assert!(
            pairs.clone().all(|(a, b)| (a - b).abs() < 1e-5),
            "{frame:?} {expected:?}"
        );
    };
    close(&frame(surround, 2), &[left, right]);
    close(&frame(surround, 1), &[half * (left + right)]);
    // The sides of 5.1 are the back of quad.
    close(
        &frame(surround, 4),
        &[1.0 + half * 3.0, 2.0 + half * 3.0, 5.0, 6.0],
    );
    // From 7.1, the front stays as it is, and the back goes to the sides.
    let surround = SoundSystem::Surround71.into();
    let found = frame(surround, 6);
    close(&found[..4], &[1.0, 2.0, 3.0, 4.0]);
    assert!(found[4] > 5.0 && found[5] > 6.0, "{found:?}");
}

/// Nothing says where these belong, and playing only some of them would lose the others.
#[test]
fn numbered_channels_are_not_mixed() {
    let numbered = ChannelMap::Discrete(ChannelCount::from_count(4));
    assert_eq!(frame(numbered, 4), [1.0, 2.0, 3.0, 4.0]);
    let narrow = Fake::with("narrow", vec![48_000], 2);
    let builder = Session::builder().speakers(numbered);
    let mut rig = Rig::with(Some(&narrow), builder, |config| config);
    rig.poll();
    let refused = "lost: the device has 2 channels, and the speakers 4, which cannot be mixed down";
    assert_eq!(names(&rig.events()), [refused]);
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
