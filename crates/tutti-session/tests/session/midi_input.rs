//! MIDI keyboards as nodes, with a MIDI system and speakers that the tests control.

use crate::TestSample;
use crate::support::session_builder;
use std::cell::RefCell;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tutti_session::MidiConnectionState;
use tutti_session::tutti_audio_device::TestDevice;
use tutti_session::tutti_graph::ChannelMap;
use tutti_session::tutti_midi_connection::InputEvent;
use tutti_session::tutti_midi_connection::tutti_midi_os::{Arrival, Builder, Error, PortId};
use tutti_session::tutti_timeline::At;
use tutti_session::tutti_ump::midi1::MidiChannel;
use tutti_session::tutti_ump::midi1::system::{Message as System, RealTime};
use tutti_session::tutti_ump::midi2::{ChannelVoice, ControlValue};
use tutti_session::tutti_ump::{Group, Message};
use tutti_session::{
    Driver, Event, EventRecording, IntoPatch, Key, MidiInputConfig, MidiInputControls,
    MidiInputEvent, MidiPorts, NoControls, Patch, Session, Speakers, midi_input, wire,
};
use tutti_units::Losses;

use crate::midi_support::{Keyboard, port, wait_until};
use crate::notes::{counter, press, release};
use crate::support::{TestId, session};

const KEYBOARD: Key<MidiInputControls, TestId> = Key::new(TestId::Other(10));
const COUNTER: Key<NoControls, TestId> = Key::new(TestId::Other(11));
/// The frames of a device's buffer in these tests: 10 ms.
const BUFFER: usize = 480;

/// A session that plays on speakers of the test.
struct Studio {
    session: Session<TestId, TestSample>,
    driver: Driver<TestId, TestSample>,
    speakers: TestDevice,
    /// The frames of a buffer.
    buffer: usize,
    now: Instant,
}

impl Studio {
    fn new() -> Self {
        Self::on(TestDevice::new("speakers"))
    }

    fn on(speakers: TestDevice) -> Self {
        let plugged_in = speakers.clone();
        let builder = session_builder()
            .speakers(ChannelMap::MONO)
            .output_devices(move || [plugged_in.clone()]);
        let (session, driver) = builder.build().unwrap();
        Self {
            session,
            driver,
            speakers,
            buffer: BUFFER,
            now: Instant::now(),
        }
    }

    fn patch(&self, ports: &MidiPorts, config: MidiInputConfig) {
        self.session.patch(one_keyboard(ports, config)).unwrap();
        wait_until(|| !self.controls().open_ports().is_empty());
    }

    fn controls(&self) -> MidiInputControls {
        self.session.controls(KEYBOARD).unwrap().now().clone()
    }

    fn poll(&mut self) {
        for _ in 0..3 {
            self.driver.poll(self.now).unwrap();
        }
    }

    /// Renders some buffers, and returns how many notes are down on each frame.
    fn render(&mut self, buffers: usize) -> Vec<f32> {
        let mut rendered = Vec::new();
        for _ in 0..buffers {
            self.poll();
            self.now += Duration::from_millis(10);
            let frames = self.speakers.render(self.buffer).unwrap();
            rendered.extend(frames.iter().step_by(2));
        }
        self.poll();
        rendered
    }

    /// Renders until all that was played is heard, and returns how many notes are down then.
    fn count_notes(&mut self) -> f32 {
        *self.render(30).last().unwrap()
    }
}

fn one_keyboard(ports: &MidiPorts, config: MidiInputConfig) -> Patch<TestId, TestSample> {
    let wires = [wire(KEYBOARD, COUNTER), wire(COUNTER, Speakers)];
    (midi_input(KEYBOARD, ports, config), counter(COUNTER), wires).into_patch()
}

#[test]
fn a_keyboard_plays_until_it_is_unplugged() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    assert_eq!(studio.count_notes(), 0.0);
    keyboard.play(press(60));
    keyboard.play(press(64));
    keyboard.play(press(67));
    keyboard.play(release(64));
    assert_eq!(studio.count_notes(), 2.0);

    keyboard.unplug();
    wait_until(|| studio.controls().open_ports().is_empty());
    assert_eq!(studio.count_notes(), 0.0);
    keyboard.plug_in();
    wait_until(|| !studio.controls().open_ports().is_empty());
    keyboard.play(press(60));
    assert_eq!(studio.count_notes(), 1.0);
    assert_eq!(studio.controls().losses(), Losses::default());
}

#[test]
fn messages_keep_their_distance_inside_a_block() {
    assert_distance(BUFFER);
}

#[test]
fn messages_keep_their_distance_with_a_small_buffer() {
    // 1.3 ms, which is less than the age of the messages.
    assert_distance(64);
}

#[track_caller]
fn assert_distance(buffer: usize) {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.buffer = buffer;
    studio.patch(&ports, MidiInputConfig::default());
    studio.render(30);
    // The clocks of the client and the device start with their first use.
    std::thread::sleep(Duration::from_millis(50));
    // Both messages have to reach the node before the speakers go on: a buffer between them moves
    // the clock of these speakers, which are not given their buffers in real time, and so the
    // frame of the second. A connection made after the node's is told of a message after it.
    let (arrived, has_arrived) = mpsc::channel();
    let probe = ports.connect_input(MidiInputConfig::default(), move |event| {
        if matches!(event, InputEvent::Received { .. }) {
            // The test may be over.
            let _ = arrived.send(());
        }
    });
    wait_until(|| probe.open_ports().len() == 1);
    let wait_for_two = || {
        for _ in 0..2 {
            has_arrived.recv_timeout(Duration::from_secs(4)).unwrap();
        }
    };
    let mut between = Duration::MAX;
    let mut notes = Vec::new();
    // Again if the machine paused, because old messages come closer together.
    while between > Duration::from_millis(1) {
        let start = Instant::now();
        keyboard.play_ago(Duration::from_millis(5), press(60));
        keyboard.play_ago(Duration::from_millis(2), press(64));
        between = start.elapsed();
        wait_for_two();
        notes = studio.render(30);
        keyboard.play(release(60));
        keyboard.play(release(64));
        wait_for_two();
        studio.render(30);
    }
    let first = notes.iter().position(|count| *count >= 1.0).unwrap();
    let second = notes.iter().position(|count| *count >= 2.0).unwrap();
    // 3 ms are 144 frames. The time that the two calls take, at most 48, can come on top. It can
    // also be missing, if the delay is at its limit.
    let distance = second - first;
    assert!((95..=194).contains(&distance), "{distance}");
}

#[test]
fn a_lost_message_ends_only_the_notes_of_its_keyboard() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open_with(Builder::new().event_capacity(16));
    keyboard.list(vec![port(1), port(2)]);
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    wait_until(|| studio.controls().open_ports().len() == 2);
    studio.render(3);
    for (index, input) in keyboard.inputs().iter().enumerate() {
        let note = if index == 0 { press(60) } else { press(64) };
        input.push(Arrival::new(note.into(), input.now()));
        input.notify();
    }
    assert_eq!(studio.count_notes(), 2.0);
    for lost_on in [1, 0] {
        let input = &keyboard.inputs()[lost_on];
        for _ in 0..100 {
            let pressure = ChannelVoice::ChannelPressure(ControlValue::MAX);
            let message = Message::midi2(MidiChannel::MIN, pressure);
            input.push(Arrival::new(message.into(), input.now()));
        }
        input.notify();
        assert_eq!(studio.count_notes(), lost_on as f32);
    }
}

#[test]
fn a_message_that_was_stuck_delays_no_other() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    // The clock of the keyboard starts when it is opened.
    std::thread::sleep(Duration::from_millis(500));
    studio.render(60);
    keyboard.play_ago(Duration::from_millis(400), press(60));
    keyboard.play(press(64));
    let notes = studio.render(60);
    let second = notes.iter().position(|count| *count >= 2.0).unwrap();
    // It comes in the next buffer, as without the first one, and not one later.
    assert!(second < BUFFER + BUFFER / 2, "{second}");
}

#[test]
fn what_is_played_without_a_sound_card_is_not_kept() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    keyboard.play(press(60));
    assert_eq!(studio.controls().losses().total(), 1);
    assert_eq!(studio.count_notes(), 0.0);
    keyboard.play(press(62));
    assert_eq!(studio.count_notes(), 1.0);

    studio.speakers.unplug();
    studio.poll();
    // The end of the note cannot be played now, and still the note ends.
    keyboard.play(release(62));
    studio.speakers.plug_in();
    studio.now += Duration::from_secs(5);
    studio.poll();
    assert_eq!(studio.count_notes(), 0.0);
}

#[test]
fn too_many_messages_leave_no_note_down() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    studio.render(3);
    for note in 0..100 {
        keyboard.play(press(note));
    }
    for _ in 0..1_000 {
        let pressure = ChannelVoice::ChannelPressure(ControlValue::MAX);
        keyboard.play(Message::midi2(MidiChannel::MIN, pressure));
    }
    // The ends of the notes find no room either.
    for note in 0..100 {
        keyboard.play(release(note));
    }
    assert!(studio.controls().losses().total() > 0);
    assert_eq!(studio.count_notes(), 0.0);
    keyboard.play(press(60));
    assert_eq!(studio.count_notes(), 1.0);
}

/// Plays more than the node's queue takes of what neither starts nor ends a note.
fn fill_queue(keyboard: &Keyboard, studio: &Studio) {
    let lost = studio.controls().losses().total();
    for _ in 0..1_100 {
        let pressure = ChannelVoice::ChannelPressure(ControlValue::MAX);
        keyboard.play(Message::midi2(MidiChannel::MIN, pressure));
    }
    assert!(studio.controls().losses().total() > lost);
}

#[test]
fn only_a_lost_message_that_would_have_ended_a_note_ends_it() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    studio.render(3);
    keyboard.play(press(60));
    fill_queue(&keyboard, &studio);
    let lost = studio.controls().losses().total();
    keyboard.play(Message::System(
        Group::MIN,
        System::RealTime(RealTime::TimingClock),
    ));
    assert_eq!(studio.controls().losses().total(), lost + 1);
    assert_eq!(studio.count_notes(), 1.0);

    fill_queue(&keyboard, &studio);
    let lost = studio.controls().losses().total();
    keyboard.play(release(60));
    assert_eq!(studio.controls().losses().total(), lost + 1);
    assert_eq!(studio.count_notes(), 0.0);
}

/// Eight keyboards have a queue each, and the ninth shares that of the first.
#[test]
fn the_ninth_keyboard_shares_its_notes_with_another() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let numbered: Vec<_> = (1..=9).map(port).collect();
    keyboard.list(numbered[..8].to_vec());
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    wait_until(|| studio.controls().open_ports().len() == 8);
    studio.render(3);
    // One note on each, from the keyboard of that number.
    let play_on_each = |count: usize| {
        for (input, note) in keyboard.inputs().iter().zip(60..).take(count) {
            input.push(Arrival::new(press(note).into(), input.now()));
            input.notify();
        }
    };
    play_on_each(8);
    assert_eq!(studio.count_notes(), 8.0);
    // Unplugging one ends its note alone, and leaves its queue to the next.
    let without_third: Vec<_> = numbered[..8]
        .iter()
        .filter(|port| port.id != numbered[2].id)
        .cloned()
        .collect();
    keyboard.list(without_third);
    wait_until(|| studio.controls().open_ports().len() == 7);
    assert_eq!(studio.count_notes(), 7.0);
    keyboard.list(numbered[..8].to_vec());
    wait_until(|| studio.controls().open_ports().len() == 8);
    keyboard.list(numbered.clone());
    wait_until(|| studio.controls().open_ports().len() == 9);
    let ninth = keyboard.inputs().pop().unwrap();
    ninth.push(Arrival::new(press(72).into(), ninth.now()));
    ninth.notify();
    assert_eq!(studio.count_notes(), 8.0);
    keyboard.list(numbered[..8].to_vec());
    wait_until(|| studio.controls().open_ports().len() == 8);
    // Its note, and that of the keyboard whose queue it shared.
    assert_eq!(studio.count_notes(), 6.0);
}

#[test]
fn the_connection_lasts_as_long_as_the_node() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    keyboard.play(press(60));
    studio.render(3);
    keyboard.play(press(60));
    assert_eq!(studio.count_notes(), 1.0);
    // The same patch keeps it, and the note.
    studio.patch(&ports, MidiInputConfig::default());
    assert_eq!(studio.count_notes(), 1.0);

    // The same keyboard by its identity: the port stays open, and so does the note.
    let held = studio.controls();
    let port = ports.list().remove(0);
    let by_identity = MidiInputConfig::port(&port);
    studio.patch(&ports, by_identity.clone());
    assert_eq!(held.config(), by_identity);
    assert_eq!(studio.count_notes(), 1.0);
    // Another one: the keyboard is closed, and its note let go.
    let other = MidiInputConfig::port(&crate::midi_support::port(2));
    let patch = one_keyboard(&ports, other);
    studio.session.patch(patch).unwrap();
    wait_until(|| keyboard.inputs().is_empty());
    assert_eq!(studio.count_notes(), 0.0);
    studio.patch(&ports, by_identity);
    wait_until(|| keyboard.inputs().len() == 1);
    keyboard.play(press(60));
    assert_eq!(studio.count_notes(), 1.0);

    // Controls that the app keeps do not keep the keyboard.
    let controls = studio.controls();
    let refused = studio
        .session
        .patch((Patch::new(), wire(KEYBOARD, COUNTER)));
    assert!(refused.is_err());
    assert_eq!(controls.open_ports().len(), 1);
    studio.session.patch(Patch::new()).unwrap();
    wait_until(|| keyboard.inputs().is_empty());
    assert!(controls.open_ports().is_empty());
}

#[test]
fn a_refused_patch_and_an_offline_session_listen_to_nothing() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let studio = Studio::new();
    let wrong_wire = wire(COUNTER, COUNTER.event_input(5));
    let patch = (one_keyboard(&ports, MidiInputConfig::default()), wrong_wire);
    assert!(studio.session.patch(patch).is_err());
    let (offline_session, _offline) = session();
    let patch = one_keyboard(&ports, MidiInputConfig::default());
    offline_session.patch(patch).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(keyboard.inputs().is_empty());
}

#[test]
fn a_keyboard_that_another_program_uses_is_reported() {
    let keyboard = Keyboard::default();
    keyboard.0.lock().busy = Some(PortId::from(1));
    let ports = keyboard.open();
    let studio = Studio::new();
    let patch = one_keyboard(&ports, MidiInputConfig::default());
    studio.session.patch(patch).unwrap();
    let ports_not_opened = || studio.controls().ports_not_opened();
    wait_until(|| !ports_not_opened().is_empty());
    // Another one that opens does not hide it.
    keyboard.list(vec![port(1), port(2)]);
    wait_until(|| studio.controls().open_ports() == [port(2)]);
    assert!(matches!(
        &ports_not_opened()[..],
        [(refused, Error::ResourceBusy)] if *refused == port(1)
    ));
    assert!(!matches!(
        studio.controls().state(),
        Some(MidiConnectionState::Ended(_))
    ));
    keyboard.0.lock().busy = None;
    wait_until(|| studio.controls().open_ports().len() == 2);
    assert!(ports_not_opened().is_empty());
}

#[test]
fn a_message_lost_before_the_session_leaves_no_note_down() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open_with(Builder::new().event_capacity(16));
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    studio.render(3);
    keyboard.play(press(60));
    assert_eq!(studio.count_notes(), 1.0);
    // Its end comes after more messages than can wait.
    let input = keyboard.inputs().remove(0);
    let pressure = Message::midi2(
        MidiChannel::MIN,
        ChannelVoice::ChannelPressure(ControlValue::MAX),
    );
    for _ in 0..100 {
        input.push(Arrival::new(pressure.into(), input.now()));
    }
    input.push(Arrival::new(release(60).into(), input.now()));
    input.notify();
    assert_eq!(studio.count_notes(), 0.0);
    let lost = studio.controls().losses().total();
    assert!(lost > 0);

    // The count stays when the node goes.
    let controls = studio.controls();
    studio.session.patch(Patch::new()).unwrap();
    assert_eq!(controls.losses().total(), lost);
}

#[test]
fn a_sound_card_that_stalled_does_not_delay_what_is_played() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    studio.render(30);
    // It is far behind its clock.
    studio.speakers.advance(Duration::from_secs(10));
    keyboard.play(press(60));
    let notes = studio.render(60);
    let first = notes.iter().position(|count| *count >= 1.0);
    assert!(first.is_some_and(|first| first < 10 * BUFFER), "{first:?}");
}

#[test]
fn messages_in_the_wrong_order_are_not_late() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    std::thread::sleep(Duration::from_millis(50));
    studio.render(30);
    keyboard.play_ago(Duration::from_millis(5), press(60));
    // This one is played 5 ms after the first, and its end should be before it.
    keyboard.play(press(64));
    keyboard.play_ago(Duration::from_millis(4), release(64));
    assert_eq!(studio.count_notes(), 1.0);
    assert_eq!(studio.controls().losses(), Losses::default());
}

#[test]
fn a_node_removed_while_it_connects_keeps_no_keyboard() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let studio = Studio::new();
    // A function of the app that does not return makes the next connection wait.
    let (started, has_started) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    let other = ports.connect_input(MidiInputConfig::default(), move |event| {
        if matches!(event, InputEvent::Received { .. }) {
            started.send(()).unwrap();
            may_go_on.recv().unwrap();
        }
    });
    wait_until(|| other.open_ports().len() == 1);
    let controls = std::thread::scope(|scope| {
        scope.spawn(|| keyboard.play(press(60)));
        has_started.recv().unwrap();
        let patch = one_keyboard(&ports, MidiInputConfig::default());
        scope.spawn(|| studio.session.patch(patch).unwrap());
        wait_until(|| studio.session.controls(KEYBOARD).is_ok());
        let controls = studio.controls();
        studio.session.patch(Patch::new()).unwrap();
        go_on.send(()).unwrap();
        controls
    });
    drop(other);
    wait_until(|| keyboard.inputs().is_empty());
    assert!(controls.open_ports().is_empty());
}

/// The user asks to try again: the ports are opened anew, and the notes that were down are let go.
#[test]
fn reopening_a_keyboard_opens_its_port_again() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    let events = RefCell::new(studio.session.events());
    let is_told_of_opening = || {
        std::iter::from_fn(|| events.borrow_mut().try_next()).any(|event| {
            let opened = |event: &MidiInputEvent| matches!(event, MidiInputEvent::Opened(_));
            matches!(event, Event::MidiInput { event, .. } if opened(&event))
        })
    };
    studio.patch(&ports, MidiInputConfig::default());
    // The port is open before the app is told so.
    wait_until(is_told_of_opening);
    assert_eq!(studio.count_notes(), 0.0);
    keyboard.play(press(60));
    assert_eq!(studio.count_notes(), 1.0);
    studio.controls().reopen();
    // The node has been told of the port again, and takes what it sends from then on.
    wait_until(is_told_of_opening);
    assert_eq!(keyboard.openings(port(1).id), 2);
    assert_eq!(studio.count_notes(), 0.0);
    keyboard.play(press(62));
    assert_eq!(studio.count_notes(), 1.0);
}

/// The keys that go down and come up in `recording`, as they were read.
fn keys(recording: &mut EventRecording) -> Vec<(bool, u8)> {
    std::iter::from_fn(|| recording.try_next())
        .filter_map(|(_, message)| {
            let word = message.words()[0];
            let status = (word >> 20) & 0xF;
            matches!(status, 8 | 9).then_some((status == 9, (word >> 8) as u8 & 0x7F))
        })
        .collect()
}

#[test]
fn a_recording_lets_go_what_an_unplugged_keyboard_held() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    assert_eq!(studio.count_notes(), 0.0);
    // Held as the recording begins.
    keyboard.play(press(55));
    assert_eq!(studio.count_notes(), 1.0);
    let mut recording = studio.session.record_events(KEYBOARD, ..).unwrap();
    studio.session.transport().play(At::NextBlock).unwrap();
    studio.render(10);
    keyboard.play(press(60));
    assert_eq!(studio.count_notes(), 2.0);
    keyboard.unplug();
    wait_until(|| studio.controls().open_ports().is_empty());
    studio.render(10);
    keyboard.plug_in();
    wait_until(|| !studio.controls().open_ports().is_empty());
    keyboard.play(press(64));
    assert_eq!(studio.count_notes(), 1.0);
    let expected = [(true, 55), (true, 60), (false, 55), (false, 60), (true, 64)];
    assert_eq!(keys(&mut recording), expected);

    // The node is taken away, and another one comes under its key.
    studio.session.patch(counter(COUNTER)).unwrap();
    studio.render(10);
    assert_eq!(keys(&mut recording), [(false, 64)]);
    studio.patch(&ports, MidiInputConfig::default());
    keyboard.play(press(67));
    assert_eq!(studio.count_notes(), 1.0);
    assert_eq!(keys(&mut recording), [(true, 67)]);
    assert_eq!(recording.losses(), Losses::default());
}

/// The keys of a node that was taken away are let go ahead of what is heard. The node that comes
/// under its key has inputs of its own, so a key struck on it before then stays down.
#[test]
fn a_new_keyboard_node_keeps_the_keys_struck_on_it() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let speakers = TestDevice::new("speakers").with_latency(Duration::from_millis(100));
    let mut studio = Studio::on(speakers);
    studio.patch(&ports, MidiInputConfig::default());
    let mut recording = studio.session.record_events(KEYBOARD, ..).unwrap();
    studio.session.transport().play(At::NextBlock).unwrap();
    studio.render(20);
    keyboard.play(press(60));
    studio.render(20);
    assert_eq!(keys(&mut recording), [(true, 60)]);
    studio.session.patch(counter(COUNTER)).unwrap();
    studio.patch(&ports, MidiInputConfig::default());
    keyboard.play(press(62));
    studio.render(40);
    assert_eq!(keys(&mut recording), [(true, 62), (false, 60)]);
}

#[test]
fn a_recording_counts_the_messages_a_keyboard_lost_and_ends_its_notes() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open_with(Builder::new().event_capacity(16));
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    let mut recording = studio.session.record_events(KEYBOARD, ..).unwrap();
    studio.session.transport().play(At::NextBlock).unwrap();
    studio.render(3);
    keyboard.play(press(60));
    assert_eq!(studio.count_notes(), 1.0);
    let input = &keyboard.inputs()[0];
    for _ in 0..100 {
        let pressure = ChannelVoice::ChannelPressure(ControlValue::MAX);
        let message = Message::midi2(MidiChannel::MIN, pressure);
        input.push(Arrival::new(message.into(), input.now()));
    }
    input.notify();
    assert_eq!(studio.count_notes(), 0.0);
    assert!(recording.losses().lost > 0);
    assert_eq!(keys(&mut recording), [(true, 60), (false, 60)]);
}

/// The app may keep the session and a driver that is over, so nothing waits for their drop.
#[test]
fn a_driver_that_is_over_holds_no_input_port() {
    let keyboard = Keyboard::default();
    let ports = keyboard.open();
    let mut studio = Studio::new();
    studio.patch(&ports, MidiInputConfig::default());
    studio.render(2);
    let Studio {
        session,
        mut driver,
        speakers,
        now,
        ..
    } = studio;
    // The sound ends for good, which takes the five seconds that the callbacks are waited for.
    speakers.keep_callbacks();
    speakers.unplug();
    assert_eq!(driver.poll(now), None);
    wait_until(|| keyboard.inputs().is_empty());
    drop(session);
}
