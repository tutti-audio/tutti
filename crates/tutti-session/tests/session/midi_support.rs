//! A MIDI system of the test's, with a keyboard that the test plugs in and plays.

use std::fmt;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TrySendError};
use std::time::{Duration, Instant};

use tutti_rt_lock::Mutex;
use tutti_session::MidiPorts;
use tutti_session::tutti_midi_connection::tutti_midi_os::custom::{
    ClientInterface, Context, InputHandle, InputInterface, InputSink, Listing, OpenInput,
    OpenOutput, OutputHandle, OutputInterface,
};
use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::Instant as ClientInstant;
use tutti_session::tutti_midi_connection::tutti_midi_os::tutti_ump::stream::Protocol;
use tutti_session::tutti_midi_connection::tutti_midi_os::{
    Arrival, Builder, Error, OsPortIdentity, Port, PortDirection, PortId,
};
use tutti_session::tutti_ump::Ump;

/// The MIDI system of a computer with one keyboard. The test plugs it in and plays it.
///
/// It is not the `TestSystem` of `tutti-midi-os`, which stamps what arrives with the time of the
/// call: tests here play what was stamped earlier.
#[derive(Clone, Default)]
pub(crate) struct Keyboard(
    pub(crate) Arc<Mutex<KeyboardState>>,
    /// Held by a test while outputs are not to finish opening.
    pub(crate) Arc<Mutex<()>>,
);

#[derive(Default)]
pub(crate) struct KeyboardState {
    context: Option<Context>,
    inputs: Vec<InputSink>,
    /// The port that another program uses.
    pub(crate) busy: Option<PortId>,
    /// What its outputs were sent, with the port.
    received: Vec<(PortId, Ump)>,
    /// Each time one of its ports was opened.
    opened: Vec<PortId>,
    /// Holds the next send back.
    pub(crate) held_send: Option<HeldSend>,
    /// The output that takes nothing.
    pub(crate) full: Option<PortId>,
    /// Each time one of its outputs was closed.
    closed: Vec<PortId>,
}

/// A send that waits for the test: it says that it has begun, and goes on once the test says so,
/// or drops the sender.
pub(crate) struct HeldSend {
    pub(crate) has_begun: Sender<()>,
    pub(crate) go_on: Receiver<()>,
}

impl Keyboard {
    /// Opens the MIDI system, with the keyboard plugged in.
    pub(crate) fn open(&self) -> MidiPorts {
        self.open_with(Builder::new())
    }

    pub(crate) fn open_with(&self, builder: Builder) -> MidiPorts {
        let system = self.clone();
        let ports = MidiPorts::open_with(builder.custom(move |context| {
            system.0.lock().context = Some(context);
            Ok(system.clone())
        }));
        self.plug_in();
        ports.unwrap()
    }

    pub(crate) fn plug_in(&self) {
        self.list(vec![port(1)]);
    }

    pub(crate) fn unplug(&self) {
        self.list(Vec::new());
    }

    pub(crate) fn list(&self, ports: Vec<Port>) {
        let context = self.0.lock().context.clone();
        context.unwrap().list(Listing::new(ports));
    }

    /// Returns what listens to the keyboard.
    pub(crate) fn inputs(&self) -> Vec<InputSink> {
        let mut system = self.0.lock();
        system.inputs.retain(|input| !input.is_closed());
        system.inputs.clone()
    }

    /// Returns what the outputs of the keyboard were sent, with the port.
    pub(crate) fn received(&self) -> Vec<(PortId, Ump)> {
        self.0.lock().received.clone()
    }

    /// Returns how many times the port was opened.
    pub(crate) fn openings(&self, port: PortId) -> usize {
        let system = self.0.lock();
        system
            .opened
            .iter()
            .filter(|opened| **opened == port)
            .count()
    }

    /// Returns how many times the output was closed.
    pub(crate) fn closings(&self, port: PortId) -> usize {
        let system = self.0.lock();
        system
            .closed
            .iter()
            .filter(|closed| **closed == port)
            .count()
    }

    pub(crate) fn play(&self, message: impl Into<Ump>) {
        self.play_ago(Duration::ZERO, message);
    }

    /// Plays a message that came at `at`, which is not ahead of the program's time.
    pub(crate) fn play_at(&self, at: Instant, message: impl Into<Ump>) {
        self.play_ago(at.elapsed(), message);
    }

    /// Plays a message that came some time ago.
    pub(crate) fn play_ago(&self, age: Duration, message: impl Into<Ump>) {
        let packet = message.into();
        for input in self.inputs() {
            let age = u64::try_from(age.as_micros()).unwrap();
            let at = input.now().as_micros().checked_sub(age).unwrap();
            input.push(Arrival::new(packet, ClientInstant::from_micros(at)));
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
        system.opened.push(request.port.id);
        Ok(OpenKeyboard.into())
    }

    fn open_output(&self, request: OpenOutput<'_>) -> Result<OutputHandle, Error> {
        drop(self.1.lock());
        self.0.lock().opened.push(request.port.id);
        Ok(KeyboardOutput(self.clone(), request.port.id).into())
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

#[derive(Debug)]
struct KeyboardOutput(Keyboard, PortId);

impl OutputInterface for KeyboardOutput {
    fn send(&self, _: &[Ump]) -> Result<(), Error> {
        Err(Error::Unsupported("the session sends at a time"))
    }

    fn send_at(&self, _: ClientInstant, packets: &[Ump]) -> Result<(), TrySendError<()>> {
        let sent = packets.iter().map(|packet| (self.1, *packet));
        let held = (self.0).0.lock().held_send.take();
        if let Some(held) = held {
            let _ = held.has_begun.send(());
            // An error says that the test has let go.
            let _ = held.go_on.recv();
        }
        let mut system = (self.0).0.lock();
        if system.full == Some(self.1) {
            return Err(TrySendError::Full(()));
        }
        system.received.extend(sent);
        Ok(())
    }

    fn close(&self) -> Result<(), Error> {
        (self.0).0.lock().closed.push(self.1);
        Ok(())
    }
}

/// The output of the keyboard `number`, which has the identity of its input.
pub(crate) fn output_port(number: u64) -> Port {
    let identity = OsPortIdentity::Other(format!("keyboard {number}"));
    let port = Port::new(
        PortId::from(100 + number),
        identity,
        "Keyboard",
        PortDirection::Output,
    );
    port.with_protocol(Protocol::Midi2)
}

pub(crate) fn port(number: u64) -> Port {
    let identity = OsPortIdentity::Other(format!("keyboard {number}"));
    let port = Port::new(
        PortId::from(number),
        identity,
        "Keyboard",
        PortDirection::Input,
    );
    port.with_protocol(Protocol::Midi2)
}

pub(crate) fn wait_until(is_done: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_done() {
        // It only guards a hang.
        assert!(start.elapsed() < Duration::from_secs(30), "it takes long");
        std::thread::sleep(Duration::from_millis(1));
    }
}
