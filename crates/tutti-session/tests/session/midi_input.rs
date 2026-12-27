//! MIDI keyboards as nodes, with a MIDI system and speakers that the tests control.

use std::fmt;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use tutti_rt_lock::Mutex;
use tutti_session::tutti_audio_device::TestDevice;
use tutti_session::tutti_graph::ChannelMap;
use tutti_session::tutti_midi_connection::InputEvent;
use tutti_session::tutti_midi_connection::tutti_midi_os::custom::{
    ClientInterface, Context, InputHandle, InputInterface, InputSink, Listing, OpenInput,
    OpenOutput, OutputHandle,
};
use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::Instant as ClientInstant;
use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::stream::Protocol;
use tutti_session::tutti_midi_connection::tutti_midi_os::{
    Arrival, Builder, Error, OsPortIdentity, Port, PortDirection, PortId,
};
use tutti_session::tutti_ump::Message;
use tutti_session::tutti_ump::midi1::MidiChannel;
use tutti_session::tutti_ump::midi2::{ChannelVoice, ControlValue};
use tutti_session::{
    Driver, IntoPatch, Key, MidiInputConfig, MidiInputControls, MidiPorts, NoControls, Patch,
    Session, Speakers, midi_input, wire,
};
use tutti_units::Losses;

use crate::notes::{counter, press, release};
use crate::support::{TestId, session};

const KEYBOARD: Key<MidiInputControls, TestId> = Key::new(TestId::Other(10));
const COUNTER: Key<NoControls, TestId> = Key::new(TestId::Other(11));
/// The frames of a device's buffer in these tests: 10 ms.
const BUFFER: usize = 480;

/// The MIDI system of a computer with one keyboard. The test plugs it in and plays it.
#[derive(Clone, Default)]
struct Keyboard(Arc<Mutex<KeyboardState>>);

#[derive(Default)]
struct KeyboardState {
    context: Option<Context>,
    inputs: Vec<InputSink>,
    /// The port that another program uses.
    busy: Option<PortId>,
}

impl Keyboard {
    /// Opens the MIDI system, with the keyboard plugged in.
    fn open(&self) -> MidiPorts {
        self.open_with(Builder::new())
    }

    fn open_with(&self, builder: Builder) -> MidiPorts {
        let system = self.clone();
        let ports = MidiPorts::open_with(builder.custom(move |context| {
            system.0.lock().context = Some(context);
            Ok(system.clone())
        }));
        self.plug_in();
        ports.unwrap()
    }

    fn plug_in(&self) {
        self.list(vec![port(1)]);
    }

    fn unplug(&self) {
        self.list(Vec::new());
    }

    fn list(&self, ports: Vec<Port>) {
        let context = self.0.lock().context.clone();
        context.unwrap().list(Listing::new(ports));
    }

    /// Returns what listens to the keyboard.
    fn inputs(&self) -> Vec<InputSink> {
        let mut system = self.0.lock();
        system.inputs.retain(|input| !input.is_closed());
        system.inputs.clone()
    }

    fn play(&self, message: Message) {
        self.play_ago(Duration::ZERO, message);
    }

    /// Plays a message that came some time ago.
    fn play_ago(&self, age: Duration, message: Message) {
        for input in self.inputs() {
            let age = u64::try_from(age.as_micros()).unwrap();
            let at = input.now().as_micros().checked_sub(age).unwrap();
            input.push(Arrival::new(message.into(), ClientInstant::from_micros(at)));
            input.notify();
        }
    }
}

impl fmt::Debug for Keyboard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Keyboard")
    }
}

impl ClientInterface for Keyboard {
    fn open_input(&self, request: OpenInput<'_>) -> Result<InputHandle, Error> {
        let mut system = self.0.lock();
        if system.busy == Some(request.port.id) {
            return Err(Error::ResourceBusy);
        }
        system.inputs.push(request.sink.clone());
        Ok(OpenKeyboard.into())
    }

    fn open_output(&self, _: OpenOutput<'_>) -> Result<OutputHandle, Error> {
        Err(Error::Unsupported("a keyboard takes nothing"))
    }

    fn close(&self) -> Result<(), Error> {
        // The context keeps the client alive.
        let system = std::mem::take(&mut *self.0.lock());
        drop(system);
        Ok(())
    }
}

#[derive(Debug)]
struct OpenKeyboard;

impl InputInterface for OpenKeyboard {
    fn close(&self) -> Result<(), Error> {
        Ok(())
    }
}

fn port(number: u64) -> Port {
    let identity = OsPortIdentity::Other(format!("keyboard {number}"));
    let port = Port::new(
        PortId::from(number),
        identity,
        "Keyboard",
        PortDirection::Input,
    );
    port.with_protocol(Protocol::Midi2)
}

/// A session that plays on speakers of the test.
struct Studio {
    session: Session<TestId>,
    driver: Driver<TestId>,
    speakers: TestDevice,
    /// The frames of a buffer.
    buffer: usize,
    now: Instant,
}

impl Studio {
    fn new() -> Self {
        let speakers = TestDevice::new("speakers");
        let plugged_in = speakers.clone();
        let builder = Session::builder()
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

fn one_keyboard(ports: &MidiPorts, config: MidiInputConfig) -> Patch<TestId> {
    let wires = [wire(KEYBOARD, COUNTER), wire(COUNTER, Speakers)];
    (midi_input(KEYBOARD, ports, config), counter(COUNTER), wires).into_patch()
}

fn wait_until(is_done: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_done() {
        // It only guards a hang.
        assert!(start.elapsed() < Duration::from_secs(30), "it takes long");
        std::thread::sleep(Duration::from_millis(1));
    }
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
    let mut between = Duration::MAX;
    let mut notes = Vec::new();
    // Again if the machine paused, because old messages come closer together.
    while between > Duration::from_millis(1) {
        let start = Instant::now();
        keyboard.play_ago(Duration::from_millis(5), press(60));
        keyboard.play_ago(Duration::from_millis(2), press(64));
        between = start.elapsed();
        notes = studio.render(30);
        keyboard.play(release(60));
        keyboard.play(release(64));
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
    assert!(studio.controls().losses().total() > 0);
    assert_eq!(studio.count_notes(), 0.0);
    keyboard.play(press(60));
    assert_eq!(studio.count_notes(), 1.0);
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

    let port = ports.list().remove(0);
    studio.patch(&ports, MidiInputConfig::port(port.identity));
    assert_eq!(studio.count_notes(), 0.0);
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
    let refused_ports = || studio.controls().refused_ports();
    wait_until(|| !refused_ports().is_empty());
    // Another one that opens does not hide it.
    keyboard.list(vec![port(1), port(2)]);
    wait_until(|| studio.controls().open_ports() == [port(2)]);
    assert!(matches!(
        &refused_ports()[..],
        [(refused, Error::ResourceBusy)] if *refused == port(1)
    ));
    assert!(studio.controls().error().is_none());
    keyboard.0.lock().busy = None;
    wait_until(|| studio.controls().open_ports().len() == 2);
    assert!(refused_ports().is_empty());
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
