//! MIDI devices, such as synthesizers, as nodes.

use std::fmt;
use std::pin::pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Wake, Waker};
use std::thread;

use tutti_audio_device::OutputTiming;
use tutti_midi_connection::tutti_midi_os::{Error, Port};
use tutti_midi_connection::web_time::Instant;
use tutti_midi_connection::{
    ConnectionState as MidiState, OutputConfig, OutputConnection, OutputEvent, Ports,
};
use tutti_nodes_tap::{EventTap, EventTapReader, Pull, TapItem};
use tutti_param::{Controls, ParamList};
use tutti_rt_lock::Mutex;
use tutti_rt_notify::{Listener, Notifiers, Tick};
use tutti_timeline::tutti_units::Losses;

use crate::key::{Key, NodeId};
use crate::midi_connection::{MidiSettings, NodeConnection, Opening, TellEvent};
use crate::patch::{BuiltNode, NodeContext, Patch, PlanError, PlannedNode, RunningNode};
use crate::sample::SessionSample;

/// How many messages can wait to be sent. They wait only until the thread wakes up.
const CAPACITY: usize = 1024;

/// Makes a patch with one node that sends notes to a MIDI device, such as a synthesizer.
///
/// It has one event input. [Wire](crate::wire) to it what plays the notes. `config` names the
/// device, and `ports` are the MIDI ports of the computer: open them once in a program, and use
/// them for all its nodes and sessions.
///
/// Each message is sent at the time at which the speakers play what belongs to it, so the device
/// is on the beat of the song. The device itself may need some milliseconds until it sounds.
///
/// The session keeps the connection while the node is in the patch. If the device is unplugged, it
/// is found again when it is back, and the notes that were down are let go then. They are also let
/// go when the node is taken out, and when the sound card is gone. No more than 1024 notes can
/// sound at once: the ones after them are not sent, and count as
/// [lost](MidiOutputControls::losses).
///
/// Notes and controllers can be of MIDI 1.0 or MIDI 2.0, whichever the device speaks: they are
/// translated where it speaks the other one. MIDI 1.0 has no message for some of MIDI 2.0, such as
/// a pitch bend of a single note. Those are not sent to a device of MIDI 1.0, and count as refused
/// in the [losses](MidiOutputControls::losses).
///
/// An [offline](crate::SessionBuilder::offline) session sends nothing.
///
/// In a web page the [driver](crate::Driver) sends, and a message can be late there: see
/// [In a web page](crate#in-a-web-page).
///
/// If the app also calls `connect_output` or `connect_input` on these `ports` itself, its function
/// must not use the session or the controls of this node: they can wait for that function to
/// return.
///
/// # Examples
///
/// Playing a synthesizer that is plugged in, with all keyboards:
///
/// ```no_run
/// use tutti_session::{
///     Key, MidiInputConfig, MidiInputControls, MidiOutputConfig, MidiOutputControls, MidiPorts,
///     Session, midi_input, midi_output, wire,
/// };
///
/// const KEYBOARD: Key<MidiInputControls> = Key::new(1);
/// const SYNTH: Key<MidiOutputControls> = Key::new(2);
///
/// # fn start(session: &Session, ports: &MidiPorts) -> Result<(), Box<dyn std::error::Error>> {
/// let mut list = ports.list().into_iter();
/// // An app lets the user choose, and saves the port.
/// let port = list.find(|port| port.direction.is_output() && port.name.contains("Synth"));
/// let config = MidiOutputConfig::port(&port.ok_or("plug it in")?);
/// session.patch((
///     midi_input(KEYBOARD, ports, MidiInputConfig::default()),
///     midi_output(SYNTH, ports, config),
///     wire(KEYBOARD, SYNTH),
/// ))?;
/// # Ok(())
/// # }
/// ```
///
/// Sending MIDI Clock, Start and Stop, so that a drum machine plays with the song:
///
/// ```
/// use tutti_nodes_midi::{ClockOut, ClockOutReadings};
/// use tutti_session::{
///     Key, MidiOutputConfig, MidiOutputControls, MidiPorts, Session, Uncompared, midi_output,
///     node, wire,
/// };
///
/// const CLOCK: Key<ClockOutReadings> = Key::new(1);
/// const DRUMS: Key<MidiOutputControls> = Key::new(2);
///
/// # fn start(session: &Session, ports: &MidiPorts, config: MidiOutputConfig)
/// #     -> Result<(), Box<dyn std::error::Error>> {
/// let transport = session.transport().source();
/// session.patch((
///     node(CLOCK, Uncompared(transport), |source| ClockOut::new(source.0.clone())),
///     midi_output(DRUMS, ports, config),
///     wire(CLOCK, DRUMS),
/// ))?;
/// # Ok(())
/// # }
/// ```
pub fn midi_output<Id: NodeId, F: SessionSample>(
    key: Key<MidiOutputControls, Id>,
    ports: &Ports,
    config: OutputConfig,
) -> Patch<Id, F> {
    MidiSettings::<Id, OutputConnection>::patch(key, ports, config, plan_node::<Id, F>)
}

fn plan_node<Id: NodeId, F: SessionSample>(
    settings: &MidiSettings<Id, OutputConnection>,
    running: Option<RunningNode<'_>>,
    context: &NodeContext,
) -> Result<PlannedNode<F>, PlanError> {
    let make = |connection: NodeConnection<OutputConnection>, is_offline: bool| {
        let (tap, reader) = EventTap::<F>::new(CAPACITY);
        if is_offline {
            let controls = MidiOutputControls {
                connection,
                sender: None,
            };
            return (BuiltNode::new(tap, controls), None);
        }
        let sender = Arc::new(Mutex::new(MessageSender {
            reader,
            connection: None,
            timing: context.transport.output_timing(),
            lost: Losses::default(),
            is_ended: false,
        }));
        let controls = MidiOutputControls {
            connection: connection.clone(),
            sender: Some(Arc::clone(&sender)),
        };
        let (notifiers, tick) = Notifiers::new();
        let (notifier, listener) = notifiers.notifier();
        let (ports, config) = (settings.ports.clone(), settings.config.clone());
        let transport = Arc::clone(&context.transport);
        let last_sender = Arc::clone(&sender);
        let closing = Arc::clone(&context.transport);
        let opening = Opening {
            // The connection ends by itself what was down when its device comes back.
            open: Box::new(move |tell: TellEvent<OutputEvent>| {
                let new_connection = Arc::new(ports.connect_output(config, tell));
                {
                    let mut sender = sender.lock();
                    if connection.set(&new_connection) {
                        sender.connection = Some(Arc::clone(&new_connection));
                    }
                }
                transport.midi_outputs().add(&sender);
                let failure = start_thread(tick, listener, &sender, transport.midi_outputs());
                if failure.is_some() {
                    // The node's part of the connection, which is dropped outside the lock.
                    let part = sender.lock().disconnect();
                    drop(part);
                }
                (new_connection, failure)
            }),
            // Sends what has arrived.
            last: Some(Box::new(move || {
                // The renderer may still run the node, in the graph that it is about to leave, so
                // the connection is kept until the tap has ended.
                if !closing.is_closed() {
                    closing.midi_outputs().retire(last_sender, notifiers);
                    return None;
                }
                let mut sender = last_sender.lock();
                sender.send_waiting();
                sender.disconnect()
            })),
        };
        let built = BuiltNode::new(tap.with_notifier(notifier), controls);
        (built, Some(opening))
    };
    Ok(settings.plan_node::<MidiOutputControls, F>(running, context, make))
}

/// Starts the thread that sends, and returns why it could not. Where no thread can start, as in a
/// web page, the driver sends.
fn start_thread(
    tick: Option<Tick>,
    listener: Listener,
    sender: &Arc<Mutex<MessageSender>>,
    outputs: &MidiOutputs,
) -> Option<Error> {
    let sending_task = Arc::new(SendingTask {
        listener: Mutex::new(listener),
        sender: Arc::downgrade(sender),
    });
    let Some(tick) = tick_unless_test_drops_it(tick) else {
        outputs.add_sent_by_driver(sender);
        return None;
    };
    match spawn_sending_thread(move || tick.run()) {
        Ok(()) => {
            sending_task.wake();
            None
        }
        Err(error) => Some(Error::Thread(Arc::new(error))),
    }
}

/// Returns `tick`, or nothing in a test that asks for a session as a web page has it.
fn tick_unless_test_drops_it<T>(tick: Option<T>) -> Option<T> {
    #[cfg(test)]
    if SENDS_FROM_DRIVER_IN_TEST.get() {
        return None;
    }
    tick
}

#[cfg(test)]
thread_local! {
    /// Makes the sessions of this thread send from the driver.
    static SENDS_FROM_DRIVER_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Makes [`spawn_sending_thread`] fail on this thread, as a system with no room for one does.
    static HAS_NO_THREADS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn spawn_sending_thread(run: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    #[cfg(test)]
    if HAS_NO_THREADS.get() {
        return Err(std::io::Error::other("no thread"));
    }
    let thread = thread::Builder::new().name("tutti-midi-output".to_owned());
    thread.spawn(run).map(drop)
}

/// Sends what the node has taken whenever the thread wakes it.
struct SendingTask {
    listener: Mutex<Listener>,
    sender: Weak<Mutex<MessageSender>>,
}

impl Wake for SendingTask {
    fn wake(self: Arc<Self>) {
        let waker = Waker::from(Arc::clone(&self));
        let mut listener = self.listener.lock();
        while pin!(listener.notified())
            .poll(&mut Context::from_waker(&waker))
            .is_ready()
        {
            let Some(sender) = self.sender.upgrade() else {
                return;
            };
            sender.lock().send_waiting();
        }
    }
}

/// The controls of a [`midi_output`]. It has no parameters, and says how the device is.
#[derive(Clone)]
pub struct MidiOutputControls {
    connection: NodeConnection<OutputConnection>,
    /// Empty in an offline session.
    sender: Option<Arc<Mutex<MessageSender>>>,
}

impl MidiOutputControls {
    /// Returns where the connection of the node is: `None` if there is none, as in an
    /// [offline](crate::SessionBuilder::offline) session, once the session is closed, or once the
    /// node is out of the patch. Why one ended stays to be read.
    ///
    /// It also ends if the thread that sends cannot be started. After the MIDI system has failed,
    /// open new [`MidiPorts`](crate::MidiPorts) and patch the node with them.
    ///
    /// If `MidiPorts::open` then fails with
    /// [`ServiceExited`](crate::tutti_midi_connection::tutti_midi_os::Unavailable::ServiceExited),
    /// the program has to be started again. macOS gives it when it stops its MIDI service just as
    /// the program connects.
    #[must_use]
    pub fn state(&self) -> Option<MidiState> {
        self.connection.state()
    }

    /// Returns which device the node sends to, as the last patch said.
    #[must_use]
    pub fn config(&self) -> OutputConfig {
        self.connection.config()
    }

    /// Closes the port and opens it again, also one that did not open before. Call it when the
    /// user asks to try again.
    ///
    /// The call does not wait, and does nothing while there is no connection. Until the port is
    /// open, what the node sends is lost, and the ends of notes among it go out once it is.
    pub fn reopen(&self) {
        if let Some(connection) = self.connection.get() {
            connection.reopen();
        }
    }

    /// Returns the port that the node sends to, or `None` while it is not there.
    #[must_use]
    pub fn open_port(&self) -> Option<Port> {
        self.connection.get()?.open_port()
    }

    /// Returns the ports that could not be opened, such as one that another program uses, and why.
    ///
    /// There is more than one only for equal devices. They are tried again.
    #[must_use]
    pub fn ports_not_opened(&self) -> Vec<(Port, Error)> {
        self.connection.ports_not_opened()
    }

    /// Returns how many messages were not sent, because too many came, the device was not there, or
    /// the version of MIDI that it speaks has no such message.
    ///
    /// It counts from when the node was made, and only grows.
    #[must_use]
    pub fn losses(&self) -> Losses {
        let Some(sender) = &self.sender else {
            return Losses::default();
        };
        let sender = sender.lock();
        let connection = sender.connection.as_ref();
        let unsent = connection.map_or(Losses::default(), |connection| connection.losses());
        sender.reader.losses() + sender.lost + unsent
    }
}

impl AsRef<NodeConnection<OutputConnection>> for MidiOutputControls {
    fn as_ref(&self) -> &NodeConnection<OutputConnection> {
        &self.connection
    }
}

impl Controls for MidiOutputControls {
    fn list(&self, _: &mut ParamList) {}
}

impl fmt::Debug for MidiOutputControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MidiOutputControls")
            .field("open_port", &self.open_port())
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

/// The nodes of a session that send to MIDI devices.
#[derive(Default)]
pub(crate) struct MidiOutputs {
    all: SenderList,
    /// Those that have no thread, so that the driver sends for them.
    sent_by_driver: SenderList,
    /// Those of nodes that were taken out, until their taps have ended.
    retired: Mutex<Vec<RetiredSender>>,
}

struct RetiredSender {
    sender: Arc<Mutex<MessageSender>>,
    /// Dropping them ends the thread that sends.
    _notifiers: Notifiers,
}

#[derive(Default)]
struct SenderList(Mutex<Vec<Weak<Mutex<MessageSender>>>>);

impl SenderList {
    fn add(&self, sender: &Arc<Mutex<MessageSender>>) {
        let mut senders = self.0.lock();
        senders.retain(|sender| sender.strong_count() > 0);
        senders.push(Arc::downgrade(sender));
    }

    fn senders(&self) -> Vec<Arc<Mutex<MessageSender>>> {
        self.0.lock().iter().filter_map(Weak::upgrade).collect()
    }
}

impl MidiOutputs {
    fn add(&self, sender: &Arc<Mutex<MessageSender>>) {
        self.all.add(sender);
    }

    fn retire(&self, sender: Arc<Mutex<MessageSender>>, notifiers: Notifiers) {
        self.retired.lock().push(RetiredSender {
            sender,
            _notifiers: notifiers,
        });
    }

    /// Sends for the nodes that were taken out, and closes those whose taps have ended, or all of
    /// them if no block can be rendered. Returns whether one is left.
    pub(crate) fn finish_retired(&self, can_render: bool) -> bool {
        let mut closed = Vec::new();
        let mut retired = self.retired.lock();
        retired.retain(|retired| {
            // Its thread may hold it while a port is slow: the next poll asks again.
            let Some(mut sender) = retired.sender.try_lock() else {
                return true;
            };
            sender.send_waiting();
            let is_over = sender.is_ended || !can_render;
            if is_over {
                closed.extend(sender.disconnect());
            }
            !is_over
        });
        let is_left = !retired.is_empty();
        drop(retired);
        // Without a lock: the drop of a connection ends its notes and waits for its function.
        drop(closed);
        is_left
    }

    fn add_sent_by_driver(&self, sender: &Arc<Mutex<MessageSender>>) {
        self.sent_by_driver.add(sender);
    }

    /// Sends what has arrived at the nodes that have no thread for it. Returns whether the port of
    /// one of them is open, so that the driver calls again soon. A node whose connection has ended
    /// or whose port is not there does not ask for that.
    pub(crate) fn send_for_nodes_without_thread(&self) -> bool {
        let mut is_port_open = false;
        // A sender with a thread is not locked here: its thread can hold it while a port is slow.
        for sender in self.sent_by_driver.senders() {
            let mut sender = sender.lock();
            if let Some(connection) = sender.connection.clone() {
                sender.send_waiting();
                is_port_open |= connection.open_port().is_some();
            }
        }
        is_port_open
    }

    /// Lets all notes go and closes the ports, which nothing is sent to after this.
    pub(crate) fn close_all(&self) {
        let mut closed = Vec::new();
        for sender in self.all.senders() {
            let mut sender = sender.lock();
            sender.send_waiting();
            sender.release();
            closed.extend(sender.disconnect());
        }
        // Without a lock: the drop of a connection ends its notes and waits for its function.
        drop(closed);
    }

    /// Lets all notes go, because nothing is rendered that could end them.
    pub(crate) fn release_all(&self) {
        for sender in self.all.senders() {
            let mut sender = sender.lock();
            sender.send_waiting();
            sender.release();
        }
    }
}

/// Sends what the node takes from the graph.
struct MessageSender {
    reader: EventTapReader,
    /// Empty before the patch is accepted, and after the node is gone.
    connection: Option<Arc<OutputConnection>>,
    /// Says when to send a message, unless the session plays on no device.
    timing: Option<OutputTiming>,
    lost: Losses,
    /// Whether the tap is gone and all that it saw is sent.
    is_ended: bool,
}

impl MessageSender {
    fn send_waiting(&mut self) {
        loop {
            let item = match self.reader.pull() {
                Pull::Ready(item) => item,
                Pull::Ended => {
                    self.is_ended = true;
                    break;
                }
                Pull::Starved => break,
            };
            let TapItem::Event(event) = item else {
                // The end of a note may be among the lost ones.
                self.release();
                continue;
            };
            // Without a sound card nothing is heard, and nothing has to be on its beat.
            let timing = self.timing.as_mut();
            let heard = timing.and_then(|timing| timing.instant(event.frame));
            let time = heard.unwrap_or_else(|| self.now());
            let Some(connection) = &self.connection else {
                // The node has let its connection go, which ends what was down. So an end that
                // the graph gives the node after that is not lost.
                let is_end = event
                    .event
                    .decode()
                    .is_ok_and(|message| message.can_release());
                if !is_end {
                    self.lost += Losses::lost(1);
                }
                continue;
            };
            if connection.send_at(time, &[event.event]).is_err() {
                // The message is not sent again. What it would have ended, the connection ends,
                // and it counts the message as lost if it ends nothing.
                connection.give_up(&[event.event]);
            }
        }
    }

    /// Lets all notes and pedals go, after what was sent before: which ends were dropped before
    /// they could be sent is not known.
    fn release(&self) {
        if let Some(connection) = &self.connection {
            connection.release();
        }
    }

    /// Takes the connection out, and keeps its losses.
    #[must_use]
    fn disconnect(&mut self) -> Option<Arc<OutputConnection>> {
        let connection = self.connection.take()?;
        self.lost += connection.losses();
        Some(connection)
    }

    /// Returns the time now, not before that of the newest message.
    fn now(&mut self) -> Instant {
        self.timing
            .as_mut()
            .map_or_else(Instant::now, OutputTiming::now)
    }
}

#[cfg(test)]
mod thread_tests {
    use tutti_audio_device::TestDevice;
    use tutti_midi_connection::tutti_midi_os::testing::TestSystem;
    use tutti_midi_connection::tutti_midi_os::{OsPortIdentity, PortDirection, SavedPort};

    use super::*;
    use crate::{Driver, Event, NotesControls, Session, notes, wire};
    use std::cell::Cell;
    use std::time::Duration;
    use tutti_sync_midi::tutti_midi1::system::{Message as SystemMessage, RealTime};
    use tutti_ump::{Group, Message, Ump};

    #[test]
    fn a_thread_that_cannot_be_started_is_told() {
        const SYNTH: Key<MidiOutputControls, u32> = Key::new(1);
        let system = TestSystem::new();
        let ports = Ports::open_with(system.builder()).unwrap();
        let builder = Session::builder().output_devices(|| [TestDevice::new("speakers")]);
        let (session, _driver) = builder.build::<u32>().unwrap();
        let mut events = session.events();
        let port = SavedPort::new(OsPortIdentity::Other("synth".to_owned()), "synth");
        HAS_NO_THREADS.set(true);
        let patch = midi_output(SYNTH, &ports, OutputConfig::port(port));
        session.patch(patch).unwrap();
        HAS_NO_THREADS.set(false);
        // Its port comes, and the closed connection is told nothing of it.
        let synth = system.plug_in("synth", PortDirection::Output);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(system.open_count(&synth), 0);
        let controls = session.controls(SYNTH).unwrap().now().clone();
        assert!(matches!(controls.state(), Some(MidiState::Ended(_))));
        let mut told = std::iter::from_fn(|| events.try_next());
        assert!(told.any(|event| matches!(
            event,
            Event::MidiOutput {
                id: 1,
                event: OutputEvent::Ended(Error::Thread(_)),
            }
        )));
        let after = told.filter(|event| matches!(event, Event::MidiOutput { .. }));
        assert_eq!(after.count(), 0);
    }

    /// A session with one output and no thread for it, as in a web page, on a port of `system`.
    fn session_without_sending_thread(
        system: &TestSystem,
        port: SavedPort,
    ) -> (Session<u32>, Driver<u32>, TestDevice) {
        const SYNTH: Key<MidiOutputControls, u32> = Key::new(2);
        let ports = Ports::open_with(system.builder()).unwrap();
        let speakers = TestDevice::new("speakers");
        let plugged_in = speakers.clone();
        let builder = Session::builder().output_devices(move || [plugged_in.clone()]);
        let (session, driver) = builder.build::<u32>().unwrap();
        SENDS_FROM_DRIVER_IN_TEST.set(true);
        let output = midi_output(SYNTH, &ports, OutputConfig::port(port));
        session.patch(output).unwrap();
        SENDS_FROM_DRIVER_IN_TEST.set(false);
        (session, driver, speakers)
    }

    /// Polls `driver` until `is_done` and no change is on its way any more, and returns how long
    /// after its last poll it asks to be polled again.
    fn settled_poll_interval(
        driver: &mut Driver<u32>,
        speakers: &TestDevice,
        mut is_done: impl FnMut() -> bool,
    ) -> Duration {
        let start = Instant::now();
        let mut now = start;
        let mut polls_after_done = 0;
        loop {
            now += Duration::from_millis(10);
            speakers.render(64);
            let next = driver.poll(now).unwrap();
            polls_after_done += usize::from(is_done());
            if polls_after_done == 10 {
                return next - now;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "it takes long");
            std::thread::yield_now();
        }
    }

    #[test]
    fn without_a_thread_the_driver_keeps_its_pace_while_the_port_is_missing() {
        const SYNTH: Key<MidiOutputControls, u32> = Key::new(2);
        let system = TestSystem::new();
        let synth = system.plug_in("synth", PortDirection::Output);
        system.unplug(&synth);
        let port = SavedPort::from(&synth);
        let (session, mut driver, speakers) = session_without_sending_thread(&system, port);
        let controls = session.controls(SYNTH).unwrap().now().clone();
        let interval = settled_poll_interval(&mut driver, &speakers, || true);
        assert!(controls.open_port().is_none());
        assert!(interval > Duration::from_millis(10), "{interval:?}");
        system.plug_in("synth", PortDirection::Output);
        let is_open = || controls.open_port().is_some();
        let interval = settled_poll_interval(&mut driver, &speakers, is_open);
        assert!(interval <= Duration::from_millis(10), "{interval:?}");
    }

    #[test]
    fn without_a_thread_the_driver_keeps_its_pace_once_the_connection_has_ended() {
        const SYNTH: Key<MidiOutputControls, u32> = Key::new(2);
        let system = TestSystem::new();
        let synth = system.plug_in("synth", PortDirection::Output);
        let port = SavedPort::from(&synth);
        let (session, mut driver, speakers) = session_without_sending_thread(&system, port);
        let controls = session.controls(SYNTH).unwrap().now().clone();
        let is_open = || controls.open_port().is_some();
        let interval = settled_poll_interval(&mut driver, &speakers, is_open);
        assert!(interval <= Duration::from_millis(10), "{interval:?}");
        system.fail(Error::PermissionDenied);
        let has_ended = || matches!(controls.state(), Some(MidiState::Ended(_)));
        let interval = settled_poll_interval(&mut driver, &speakers, has_ended);
        assert!(interval > Duration::from_millis(10), "{interval:?}");
    }

    /// As in a web page: what is played goes out as the driver is polled, which it asks for every
    /// 10 ms while the port of an output is open.
    #[test]
    fn without_a_thread_the_driver_sends() {
        const KEYS: Key<NotesControls, u32> = Key::new(1);
        const SYNTH: Key<MidiOutputControls, u32> = Key::new(2);
        const SEND_INTERVAL: Duration = Duration::from_millis(10);
        let system = TestSystem::new();
        let ports = Ports::open_with(system.builder()).unwrap();
        let synth = system.plug_in("synth", PortDirection::Output);
        let sent = system.sent(&synth);
        let speakers = TestDevice::new("speakers");
        let plugged_in = speakers.clone();
        let builder = Session::builder().output_devices(move || [plugged_in.clone()]);
        let (session, mut driver) = builder.build::<u32>().unwrap();
        let start = Instant::now();
        let now = Cell::new(start);
        let play = |driver: &mut Driver<u32>| {
            for _ in 0..3 {
                driver.poll(now.get()).unwrap();
            }
            now.set(now.get() + SEND_INTERVAL);
            speakers.render(64);
        };
        SENDS_FROM_DRIVER_IN_TEST.set(true);
        let port = SavedPort::from(&synth);
        let output = midi_output(SYNTH, &ports, OutputConfig::port(port));
        session
            .patch((notes(KEYS), output, wire(KEYS, SYNTH)))
            .unwrap();
        SENDS_FROM_DRIVER_IN_TEST.set(false);
        let controls = session.controls(SYNTH).unwrap().now().clone();
        while controls.open_port().is_none() {
            assert!(start.elapsed() < Duration::from_secs(30), "it takes long");
            play(&mut driver);
        }
        // The port may have opened before anything was rendered, and the song starts a few blocks
        // after the patch.
        for _ in 0..10 {
            play(&mut driver);
        }
        // Any message does.
        let clock = SystemMessage::RealTime(RealTime::TimingClock);
        let clock = Ump::from(Message::System(Group::MIN, clock));
        session.controls(KEYS).unwrap().now().send(clock).unwrap();
        // Rendered, and nothing sends it until the driver is polled.
        speakers.render(64);
        speakers.render(64);
        assert!(sent.recv_timeout(Duration::from_millis(50)).is_err());
        let next = driver.poll(now.get()).unwrap();
        assert!(next <= now.get() + SEND_INTERVAL);
        assert_eq!(sent.recv_timeout(Duration::from_secs(30)).unwrap().1, clock);
        // With the output gone there is nothing to come back soon for.
        session.patch(Patch::new()).unwrap();
        for _ in 0..10 {
            play(&mut driver);
        }
        let next = driver.poll(now.get()).unwrap();
        assert!(next > now.get() + SEND_INTERVAL);
    }
}
