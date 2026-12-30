//! Synthesizers as nodes, with a MIDI system and speakers that the tests control.

use crate::TestSample;
use crate::support::session_builder;
use std::fmt;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TrySendError, channel};
use std::time::{Duration, Instant};

use tutti_nodes_midi::{ClockOut, ClockOutReadings};
use tutti_rt_lock::Mutex;
use tutti_session::tutti_audio_device::TestDevice;
use tutti_session::tutti_graph::{
    Declaration, EventOutput, FixedRate, Io, Node, PrepareContext, PrepareError, Processor, Samples,
};
use tutti_session::tutti_midi_connection::tutti_midi_os::custom::{
    ClientInterface, Context, InputHandle, Listing, OpenInput, OpenOutput, OutputHandle,
    OutputInterface, OutputSink,
};
use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::Instant as ClientInstant;
use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::stream::Protocol;
use tutti_session::tutti_midi_connection::tutti_midi_os::{
    Builder, Error, OsPortIdentity, Port, PortDirection, PortId,
};
use tutti_session::tutti_sync_midi::tutti_midi1::system::{Message as SystemMessage, RealTime};
use tutti_session::tutti_timeline::At;
use tutti_session::tutti_ump::midi1::MidiChannel;
use tutti_session::tutti_ump::midi1::U7;
use tutti_session::tutti_ump::midi1::channel_voice::NoteNumber;
use tutti_session::tutti_ump::midi1::control_change::ControllerNumber;
use tutti_session::tutti_ump::midi2::{BendValue, ChannelVoice, ControlValue};
use tutti_session::tutti_ump::{Group, Message, Ump};
use tutti_session::{
    Driver, Key, MidiOutputConfig, MidiOutputControls, MidiPorts, NoControls, NotesControls, Patch,
    Session, Uncompared, midi_output, node, notes, wire,
};
use tutti_units::Losses;

use crate::midi_support::wait_until;
use crate::notes::{press, release};
use crate::support::{TestId, session};

const KEYS: Key<NotesControls, TestId> = Key::new(TestId::Other(20));
const SYNTH: Key<MidiOutputControls, TestId> = Key::new(TestId::Other(21));
/// The frames of a device's buffer in these tests: 10 ms.
const BUFFER: usize = 480;

/// The MIDI system of a computer with one synthesizer, which writes down what it gets.
///
/// It is not the `TestSystem` of `tutti-midi-os`, whose full port takes nothing: tests here need
/// one with room for a part of what is sent.
#[derive(Clone, Default)]
struct Synthesizer(Arc<Mutex<SynthesizerState>>);

#[derive(Default)]
struct SynthesizerState {
    context: Option<Context>,
    received: Vec<(ClientInstant, Ump)>,
    open: Option<OutputSink>,
    /// How many times its port was opened.
    openings: usize,
    is_full: bool,
    /// How many times it refused a message.
    refused: usize,
    /// How many more messages it takes before it is full, if it says.
    room: Option<usize>,
    /// Whether it speaks MIDI 1.0, and not MIDI 2.0.
    speaks_midi1: bool,
}

impl Synthesizer {
    fn open(&self) -> MidiPorts {
        let system = self.clone();
        let ports = MidiPorts::open_with(Builder::new().custom(move |context| {
            system.0.lock().context = Some(context);
            Ok(system.clone())
        }));
        self.plug_in();
        ports.unwrap()
    }

    fn port() -> Port {
        let identity = OsPortIdentity::Other("synthesizer".to_owned());
        let port = Port::new(PortId::from(1), identity, "Synth", PortDirection::Output);
        port.with_protocol(Protocol::Midi2)
    }

    fn config() -> MidiOutputConfig {
        MidiOutputConfig::port(&Self::port())
    }

    fn plug_in(&self) {
        let port = Self::port();
        let speaks_midi1 = self.0.lock().speaks_midi1;
        self.list(vec![if speaks_midi1 {
            port.with_protocol(Protocol::Midi1)
        } else {
            port
        }]);
    }

    fn unplug(&self) {
        self.list(Vec::new());
    }

    fn list(&self, ports: Vec<Port>) {
        let context = self.0.lock().context.clone();
        context.unwrap().list(Listing::new(ports));
    }

    /// Waits until it has refused a message.
    fn wait_for_a_refusal(&self) {
        wait_until(|| self.0.lock().refused > 0);
    }

    fn is_open(&self) -> bool {
        let system = self.0.lock();
        system.open.as_ref().is_some_and(|open| !open.is_closed())
    }

    /// Waits until it has got this many messages in all, and returns them.
    fn wait_for(&self, count: usize) -> Vec<Ump> {
        wait_until(|| self.0.lock().received.len() >= count);
        self.received()
    }

    fn received(&self) -> Vec<Ump> {
        let system = self.0.lock();
        system.received.iter().map(|(_, packet)| *packet).collect()
    }
}

impl fmt::Debug for Synthesizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Synthesizer")
    }
}

impl ClientInterface for Synthesizer {
    fn open_input(&self, _: OpenInput<'_>) -> Result<InputHandle, Error> {
        Err(Error::Unsupported("a synthesizer sends nothing"))
    }

    fn open_output(&self, request: OpenOutput<'_>) -> Result<OutputHandle, Error> {
        let mut system = self.0.lock();
        system.open = Some(request.sink.clone());
        system.openings += 1;
        drop(system);
        Ok(SynthesizerInput(self.clone()).into())
    }

    fn close(&self) -> Result<(), Error> {
        // The context keeps the client alive.
        let context = self.0.lock().context.take();
        drop(context);
        Ok(())
    }
}

#[derive(Debug)]
struct SynthesizerInput(Synthesizer);

impl OutputInterface for SynthesizerInput {
    fn send(&self, _: &[Ump]) -> Result<(), Error> {
        Err(Error::Unsupported("the session sends at a time"))
    }

    fn send_at(&self, at: ClientInstant, packets: &[Ump]) -> Result<(), TrySendError<()>> {
        let mut system = self.0.0.lock();
        if system.is_full || system.room == Some(0) {
            system.refused += 1;
            return Err(TrySendError::Full(()));
        }
        if let Some(room) = &mut system.room {
            *room -= 1;
        }
        let packets = packets.iter().map(|packet| (at, *packet));
        system.received.extend(packets);
        Ok(())
    }

    fn close(&self) -> Result<(), Error> {
        Ok(())
    }
}

/// A session that plays on speakers of the test.
struct Studio {
    session: Session<TestId, TestSample>,
    driver: Driver<TestId, TestSample>,
    speakers: TestDevice,
    now: Instant,
}

impl Studio {
    /// Starts to play keys on the synthesizer.
    fn new(synthesizer: &Synthesizer, ports: &MidiPorts) -> Self {
        Self::on(TestDevice::new("speakers"), synthesizer, ports)
    }

    fn on(speakers: TestDevice, synthesizer: &Synthesizer, ports: &MidiPorts) -> Self {
        let plugged_in = speakers.clone();
        let builder = session_builder().output_devices(move || [plugged_in.clone()]);
        let (session, driver) = builder.build().unwrap();
        let mut studio = Self {
            session,
            driver,
            speakers,
            now: Instant::now(),
        };
        studio.patch(ports);
        wait_until(|| synthesizer.is_open() && studio.controls().open_port().is_some());
        studio.render(3);
        studio
    }

    fn patch(&self, ports: &MidiPorts) {
        let synth = midi_output(SYNTH, ports, Synthesizer::config());
        let patch = (notes(KEYS), synth, wire(KEYS, SYNTH));
        self.session.patch(patch).unwrap();
    }

    fn controls(&self) -> MidiOutputControls {
        self.session.controls(SYNTH).unwrap().now().clone()
    }

    fn play(&self, message: Message) {
        let keys = self.session.controls(KEYS).unwrap();
        keys.now().send(message).unwrap();
    }

    fn render(&mut self, buffers: usize) {
        for _ in 0..buffers {
            for _ in 0..3 {
                self.driver.poll(self.now).unwrap();
            }
            self.now += Duration::from_millis(10);
            self.speakers.render(BUFFER).unwrap();
        }
    }
}

fn packets(messages: &[Message]) -> Vec<Ump> {
    messages.iter().map(|message| (*message).into()).collect()
}

#[test]
fn a_synthesizer_gets_what_is_played() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(2);
    studio.play(release(60));
    studio.render(2);
    let played = packets(&[press(60), release(60)]);
    assert_eq!(synthesizer.wait_for(2), played);
    assert_eq!(studio.controls().losses(), Losses::default());
}

#[test]
fn a_synthesizer_of_midi_1_gets_notes_of_midi_2() {
    let synthesizer = Synthesizer::default();
    synthesizer.0.lock().speaks_midi1 = true;
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(2);
    let received = synthesizer.wait_for(1);
    // A Note On of MIDI 1.0 for key 60, at full velocity.
    assert_eq!(received, [Ump::masked([0x2090_3C7F, 0, 0, 0])]);
    assert_eq!(studio.controls().losses(), Losses::default());

    let bend = ChannelVoice::PerNotePitchBend {
        note: NoteNumber::new(60).unwrap(),
        value: BendValue::CENTER,
    };
    studio.play(Message::midi2(MidiChannel::MIN, bend));
    studio.render(2);
    wait_until(|| studio.controls().losses().refused == 1);
    assert_eq!(synthesizer.received(), received);
}

/// Presses a key at the start of its first block, and lets it go 5 ms later.
struct ShortNote;

struct ShortNoteProcessor {
    output: EventOutput,
    is_over: bool,
}

impl Node<TestSample> for ShortNote {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let processor = ShortNoteProcessor {
            output: declaration.event_output(FixedRate::new(2).unwrap()),
            is_over: false,
        };
        Ok((declaration, Box::new(processor)))
    }
}

impl Processor<TestSample> for ShortNoteProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        if !std::mem::replace(&mut self.is_over, true) {
            let mut output = io.event_output(self.output);
            output.push_at(Samples::ZERO, press(60).into()).unwrap();
            output
                .push_at(Samples::new(240), release(60).into())
                .unwrap();
        }
    }
}

#[test]
fn messages_are_sent_when_the_sound_beside_them_is_heard() {
    const NOTE: Key<NoControls, TestId> = Key::new(TestId::Other(22));
    const LATENCY: Duration = Duration::from_millis(300);
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let speakers = TestDevice::new("speakers").with_latency(LATENCY);
    let mut studio = Studio::on(speakers, &synthesizer, &ports);
    let synth = midi_output(SYNTH, &ports, Synthesizer::config());
    let note = node(NOTE, (), |()| (ShortNote, NoControls));
    studio
        .session
        .patch((note, synth, wire(NOTE, SYNTH)))
        .unwrap();
    let context = synthesizer.0.lock().context.clone().unwrap();
    let before = context.now();
    studio.render(3);
    synthesizer.wait_for(2);
    let system = synthesizer.0.lock();
    let [(first, _), (second, _)] = system.received[..] else {
        panic!("{:?}", system.received);
    };
    let distance = second.saturating_duration_since(first);
    let expected = Duration::from_micros(4_998)..=Duration::from_micros(5_002);
    assert!(expected.contains(&distance), "{distance:?}");
    let delay = first.saturating_duration_since(before);
    assert!(delay >= Duration::from_millis(250), "{delay:?}");
}

#[test]
fn notes_end_when_the_sound_card_is_gone() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let speakers = TestDevice::new("speakers").with_latency(Duration::from_millis(300));
    let mut studio = Studio::on(speakers, &synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    studio.speakers.unplug();
    studio.driver.poll(studio.now).unwrap();
    assert_ends_note(synthesizer.wait_for(2)[1], 60);
    // The start is still to come then, and the end is not before it.
    let system = synthesizer.0.lock();
    assert!(system.received[0].0 <= system.received[1].0);
}

#[test]
fn notes_end_when_the_driver_is_dropped() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    let Studio {
        session, driver, ..
    } = studio;
    drop(driver);
    assert_ends_note(synthesizer.wait_for(2)[1], 60);
    drop(session);
}

#[test]
fn notes_end_when_the_node_is_taken_out() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.play(press(64));
    studio.play(release(60));
    studio.render(3);
    synthesizer.wait_for(3);
    // The same patch changes nothing.
    studio.patch(&ports);
    studio.render(3);
    assert_eq!(synthesizer.received().len(), 3);

    let controls = studio.controls();
    studio.session.patch(Patch::new()).unwrap();
    studio.render(3);
    let received = synthesizer.wait_for(4);
    assert_ends_note(received[3], 64);
    wait_until(|| !synthesizer.is_open());
    assert!(controls.open_port().is_none());
    assert_eq!(synthesizer.received().len(), 4);
}

#[test]
fn notes_end_when_the_synthesizer_is_back() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    synthesizer.unplug();
    wait_until(|| studio.controls().open_port().is_none());
    // Its end and another note do not get there.
    studio.play(release(60));
    studio.play(press(64));
    studio.render(3);
    wait_until(|| studio.controls().losses().total() == 2);

    synthesizer.plug_in();
    let received = synthesizer.wait_for(2);
    assert_ends_note(received[1], 60);
    wait_until(|| studio.controls().open_port().is_some());
    studio.play(press(67));
    studio.render(3);
    assert_eq!(synthesizer.wait_for(3)[2], press(67).into());

    // The first note has ended already.
    synthesizer.unplug();
    wait_until(|| studio.controls().open_port().is_none());
    synthesizer.plug_in();
    assert_ends_note(synthesizer.wait_for(4)[3], 67);
}

#[test]
fn a_note_ends_later_if_its_end_was_refused() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    synthesizer.0.lock().is_full = true;
    studio.play(release(60));
    studio.render(3);
    synthesizer.wait_for_a_refusal();
    // The end is kept and not lost. A new note is refused while it waits, and is lost.
    studio.play(press(62));
    studio.render(3);
    wait_until(|| studio.controls().losses().total() == 1);
    synthesizer.0.lock().is_full = false;
    studio.play(press(64));
    studio.render(3);
    let received = synthesizer.wait_for(3);
    assert_ends_note(received[1], 60);
    assert_eq!(received[2], press(64).into());
    // Only the note that could not start.
    assert_eq!(studio.controls().losses().total(), 1);
}

/// Plays a note, and has the synthesizer refuse messages while `stop` stops it.
fn refuse_the_end_of_a_note(stop: impl FnOnce(&mut Studio, &Synthesizer)) -> MidiOutputControls {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    synthesizer.0.lock().is_full = true;
    let controls = studio.controls();
    stop(&mut studio, &synthesizer);
    assert_eq!(synthesizer.received().len(), 1);
    synthesizer.0.lock().is_full = false;
    studio.driver.poll(studio.now).unwrap();
    assert_ends_note(synthesizer.wait_for(2)[1], 60);
    controls
}

/// Also that nothing is counted as lost.
fn refuse_the_end_of_a_note_and_lose_nothing(stop: impl FnOnce(&mut Studio, &Synthesizer)) {
    assert_eq!(refuse_the_end_of_a_note(stop).losses().total(), 0);
}

#[test]
fn the_last_note_ends_later_if_its_end_was_refused() {
    refuse_the_end_of_a_note_and_lose_nothing(|studio, synthesizer| {
        studio.play(release(60));
        studio.render(3);
        synthesizer.wait_for_a_refusal();
    });
}

/// A System Reset ends the notes of its Group (M2-104 section 7.6), so one that was refused
/// leaves them sounding.
#[test]
fn a_note_ends_later_if_a_reset_was_refused() {
    refuse_the_end_of_a_note_and_lose_nothing(|studio, synthesizer| {
        let reset = SystemMessage::RealTime(RealTime::Reset);
        studio.play(Message::System(Group::MIN, reset));
        studio.render(3);
        synthesizer.wait_for_a_refusal();
    });
}

#[test]
fn a_note_of_a_removed_node_ends_later_if_its_end_was_refused() {
    refuse_the_end_of_a_note_and_lose_nothing(|studio, _| {
        studio.session.patch(Patch::new()).unwrap();
        studio.render(5);
    });
}

#[test]
fn a_note_ends_later_if_its_end_was_refused_without_a_sound_card() {
    refuse_the_end_of_a_note_and_lose_nothing(|studio, _| {
        studio.speakers.unplug();
        studio.driver.poll(studio.now).unwrap();
    });
}

#[test]
fn an_end_of_a_note_that_was_taken_is_not_sent_again() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.play(press(62));
    studio.render(3);
    synthesizer.wait_for(2);
    // Room for the end of one of the two notes.
    synthesizer.0.lock().room = Some(1);
    studio.session.patch(Patch::new()).unwrap();
    studio.render(5);
    synthesizer.wait_for(3);
    synthesizer.0.lock().room = None;
    studio.driver.poll(studio.now).unwrap();
    synthesizer.wait_for(4);
    let ended: Vec<_> = synthesizer.received()[2..]
        .iter()
        .map(|packet| packet.decode().unwrap().ended_note())
        .collect();
    assert_eq!(ended, [release(60).ended_note(), release(62).ended_note()]);
}

#[test]
fn a_pedal_is_lifted_later_if_that_was_refused() {
    let pedal = |value| {
        let number = ControllerNumber::new(64).unwrap();
        Message::midi2(
            MidiChannel::MIN,
            ChannelVoice::control_change(number, value),
        )
    };
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(pedal(ControlValue::MAX));
    studio.render(3);
    synthesizer.wait_for(1);
    synthesizer.0.lock().is_full = true;
    studio.play(pedal(ControlValue::MIN));
    studio.render(3);
    synthesizer.wait_for_a_refusal();
    synthesizer.0.lock().is_full = false;
    studio.driver.poll(studio.now).unwrap();
    assert_eq!(synthesizer.wait_for(2)[1], pedal(ControlValue::MIN).into());
    assert_eq!(studio.controls().losses().total(), 0);
}

#[test]
fn a_removed_node_does_not_wait_for_a_synthesizer_that_is_gone() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    synthesizer.unplug();
    wait_until(|| studio.controls().open_port().is_none());
    studio.session.patch(Patch::new()).unwrap();
    studio.render(5);
    synthesizer.plug_in();
    std::thread::sleep(Duration::from_millis(50));
    assert!(!synthesizer.is_open());
}

#[test]
fn a_session_that_ends_does_not_wait_for_a_synthesizer() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    synthesizer.0.lock().is_full = true;
    drop(studio);
    wait_until(|| !synthesizer.is_open());
}

#[test]
fn notes_end_when_the_wire_is_taken_out() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    let synth = midi_output(SYNTH, &ports, Synthesizer::config());
    studio.session.patch((notes(KEYS), synth)).unwrap();
    studio.render(5);
    assert_ends_note(synthesizer.wait_for(2)[1], 60);
}

#[test]
fn no_note_stays_down_when_too_many_messages_come() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    // The synthesizer takes nothing for a while.
    let system = synthesizer.0.lock();
    for _ in 0..15 {
        for _ in 0..50 {
            studio.play(press(61));
            studio.play(release(61));
        }
        studio.render(1);
    }
    studio.play(release(60));
    studio.render(2);
    drop(system);
    wait_until(|| studio.controls().losses().total() > 0);
    let ends_first = |packet: &Ump| {
        let message = packet.decode().unwrap();
        message.ended_note() == release(60).ended_note()
    };
    wait_until(|| synthesizer.received().iter().any(ends_first));
}

#[test]
fn an_offline_session_sends_nothing() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let (session, mut offline) = session();
    let synth = midi_output(SYNTH, &ports, Synthesizer::config());
    session
        .patch((notes(KEYS), synth, wire(KEYS, SYNTH)))
        .unwrap();
    session
        .controls(KEYS)
        .unwrap()
        .now()
        .send(press(60))
        .unwrap();
    for _ in 0..600 {
        session
            .controls(KEYS)
            .unwrap()
            .now()
            .send(press(60))
            .unwrap();
        session
            .controls(KEYS)
            .unwrap()
            .now()
            .send(release(60))
            .unwrap();
        offline.render(Samples::new(64), |_| {});
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(!synthesizer.is_open());
    let controls = session.controls(SYNTH).unwrap().now().clone();
    assert_eq!(controls.losses(), Losses::default());
}

/// A clock changes no note, so one that the device refuses lets none go.
#[test]
fn a_refused_clock_ends_no_note() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    synthesizer.0.lock().is_full = true;
    let clock = SystemMessage::RealTime(RealTime::TimingClock);
    studio.play(Message::System(Group::MIN, clock));
    studio.render(3);
    wait_until(|| studio.controls().losses().total() == 1);
    synthesizer.0.lock().is_full = false;
    studio.driver.poll(studio.now).unwrap();
    studio.play(press(64));
    studio.render(3);
    assert_eq!(synthesizer.wait_for(2)[1], press(64).into());
}

#[test]
fn a_synthesizer_gets_the_clock_of_the_transport() {
    const CLOCK: Key<ClockOutReadings, TestId> = Key::new(TestId::Other(23));
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    let source = studio.session.transport().source();
    let clock = node(CLOCK, Uncompared(source), |source| {
        ClockOut::new(source.0.clone())
    });
    let synth = midi_output(SYNTH, &ports, Synthesizer::config());
    let patch = (clock, synth, wire(CLOCK, SYNTH));
    studio.session.patch(patch).unwrap();
    studio.render(3);
    studio.session.transport().play(At::NextBlock).unwrap();
    // A beat at 120 beats per minute, which has 24 clocks.
    studio.render(50);
    let is_real_time = |packet: &Ump, expected: RealTime| {
        matches!(
            packet.decode(),
            Ok(Message::System(_, SystemMessage::RealTime(message))) if message == expected
        )
    };
    wait_until(|| {
        let received = synthesizer.received();
        let clocks = received
            .iter()
            .filter(|packet| is_real_time(packet, RealTime::TimingClock));
        clocks.count() >= 24
    });
    let received = synthesizer.received();
    assert!(
        received
            .iter()
            .any(|packet| is_real_time(packet, RealTime::Start))
    );
}

#[track_caller]
fn assert_ends_note(packet: Ump, note: u8) {
    let message = packet.decode().unwrap();
    let ended = message.ended_note().expect("it ends a note");
    assert_eq!(ended, release(note).ended_note().unwrap());
}

/// A wheel, a pedal press, a bend, a pressure or a program change that the device refuses is
/// lost, and ends no note.
#[test]
fn a_refused_change_of_a_control_ends_no_note() {
    let wheel = ControllerNumber::new(1).unwrap();
    let changes = [
        ChannelVoice::control_change(wheel, ControlValue::MAX),
        ChannelVoice::control_change(ControllerNumber::DAMPER_PEDAL, ControlValue::MAX),
        ChannelVoice::control_change(ControllerNumber::SOSTENUTO, ControlValue::CENTER),
        ChannelVoice::control_change(ControllerNumber::HOLD_2, ControlValue::MAX),
        ChannelVoice::PitchBend(BendValue::CENTER),
        ChannelVoice::ChannelPressure(ControlValue::MAX),
        ChannelVoice::ProgramChange {
            program: U7::MIN,
            bank: None,
        },
    ];
    for change in changes {
        let synthesizer = Synthesizer::default();
        let ports = synthesizer.open();
        let mut studio = Studio::new(&synthesizer, &ports);
        studio.play(press(60));
        studio.render(3);
        synthesizer.wait_for(1);
        synthesizer.0.lock().is_full = true;
        studio.play(Message::midi2(MidiChannel::MIN, change));
        studio.render(3);
        wait_until(|| studio.controls().losses().total() == 1);
        synthesizer.0.lock().is_full = false;
        studio.driver.poll(studio.now).unwrap();
        studio.play(press(64));
        studio.render(3);
        assert_eq!(synthesizer.wait_for(2)[1], press(64).into(), "{change:?}");
    }
}

#[test]
fn a_note_ends_later_if_all_notes_off_was_refused() {
    refuse_the_end_of_a_note_and_lose_nothing(|studio, synthesizer| {
        let off = ChannelVoice::control_change(ControllerNumber::ALL_NOTES_OFF, ControlValue::MIN);
        studio.play(Message::midi2(MidiChannel::MIN, off));
        studio.render(3);
        synthesizer.wait_for_a_refusal();
    });
}

/// The user asks to try again: the port is opened anew.
#[test]
fn reopening_a_synthesizer_opens_its_port_again() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.controls().reopen();
    wait_until(|| synthesizer.0.lock().openings == 2);
    wait_until(|| studio.controls().open_port().is_some() && synthesizer.is_open());
    studio.play(press(60));
    studio.render(3);
    assert_eq!(synthesizer.wait_for(1), packets(&[press(60)]));
}

/// Where a [`Gate`] waits for the test: it says that it is in a block, and waits to go on.
type Armed = Arc<Mutex<Option<(Sender<()>, Receiver<()>)>>>;

/// Puts out a key in the block that it is armed for, once the test says to go on.
struct Gate(Armed);

struct GateProcessor {
    armed: Armed,
    output: EventOutput,
}

impl Node<TestSample> for Gate {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let output = declaration.event_output(FixedRate::new(2).unwrap());
        let armed = Arc::clone(&self.0);
        Ok((declaration, Box::new(GateProcessor { armed, output })))
    }
}

impl Processor<TestSample> for GateProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        // The test locks it only while no block is rendered.
        let armed = self.armed.try_lock().and_then(|mut armed| armed.take());
        if let Some((inside, go_on)) = armed {
            inside.send(()).unwrap();
            go_on.recv_timeout(Duration::from_secs(10)).unwrap();
            let mut output = io.event_output(self.output);
            output.push_at(Samples::ZERO, press(60).into()).unwrap();
        }
    }
}

#[test]
fn what_a_removed_output_gets_in_the_block_that_runs_is_sent() {
    const GATE: Key<NoControls, TestId> = Key::new(TestId::Other(23));
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    let armed = Armed::default();
    let gate = node(GATE, Uncompared(Arc::clone(&armed)), |armed| {
        (Gate(Arc::clone(&armed.0)), NoControls)
    });
    let synth = midi_output(SYNTH, &ports, Synthesizer::config());
    let patch = (gate, synth, wire(GATE, SYNTH));
    studio.session.patch(patch).unwrap();
    studio.render(3);
    let (inside, is_inside) = channel();
    let (go_on, goes_on) = channel();
    *armed.lock() = Some((inside, goes_on));
    let speakers = studio.speakers.clone();
    let block = std::thread::spawn(move || speakers.render(BUFFER));
    is_inside.recv_timeout(Duration::from_secs(10)).unwrap();
    // The block runs the old graph while the patch takes the output out.
    studio.session.patch(Patch::new()).unwrap();
    studio.driver.poll(studio.now).unwrap();
    go_on.send(()).unwrap();
    block.join().unwrap().unwrap();
    studio.render(3);
    let received = synthesizer.wait_for(2);
    assert_eq!(received[0], packets(&[press(60)])[0]);
    assert_ends_note(received[1], 60);
    wait_until(|| !synthesizer.is_open());
}

#[test]
fn a_removed_output_is_closed_when_nothing_renders() {
    let synthesizer = Synthesizer::default();
    let ports = synthesizer.open();
    let mut studio = Studio::new(&synthesizer, &ports);
    studio.play(press(60));
    studio.render(3);
    synthesizer.wait_for(1);
    studio.speakers.unplug();
    studio.driver.poll(studio.now).unwrap();
    studio.session.patch(Patch::new()).unwrap();
    studio.now += Duration::from_millis(500);
    studio.driver.poll(studio.now).unwrap();
    wait_until(|| !synthesizer.is_open());
}

/// The app may keep a driver that is over, so nothing waits for its drop.
#[test]
fn a_driver_that_is_over_holds_no_note_and_no_port() {
    for is_session_kept in [false, true] {
        let synthesizer = Synthesizer::default();
        let ports = synthesizer.open();
        let mut studio = Studio::new(&synthesizer, &ports);
        studio.play(press(60));
        studio.render(2);
        synthesizer.wait_for(1);
        let Studio {
            session,
            mut driver,
            speakers,
            now,
        } = studio;
        let session = is_session_kept.then_some(session);
        if is_session_kept {
            // The sound ends for good, which takes the five seconds that the callbacks are
            // waited for.
            speakers.keep_callbacks();
            speakers.unplug();
        }
        assert_eq!(driver.poll(now), None);
        wait_until(|| !synthesizer.is_open());
        assert_ends_note(synthesizer.wait_for(2)[1], 60);
        assert_eq!(speakers.opened_output_config(), None);
        // Asked again, it says so again.
        assert_eq!(driver.poll(now), None);
        drop(session);
    }
}
