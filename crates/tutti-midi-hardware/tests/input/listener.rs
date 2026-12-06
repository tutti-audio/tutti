//! The graph's side of the input, played on the wall clock.
//!
//! A port's events reach the graph through an event inlet, each on its frame.
//! A loopback test has no engine, so [`Listener`] is one: it adds the inlets of the
//! ports opened, writes the block clock the way the engine does (the OS time a
//! block begins and its frame) and renders blocks as real time passes, logging
//! what the inlets emit.

use std::sync::Arc;
use std::time::Duration;
use tutti_platform::Instant;

use tutti_fixtures::{BlockClock, EventRig};
use tutti_graph::{EventEdge, EventInletNode, EventInputPort, EventOutputPort};
use tutti_graph_node::{HostValues, NodeConfig, NodeKey};
use tutti_midi_runtime::{InputInlets, MidiInputConfig};
use tutti_ump::{MessageType, Ump};
use tutti_units::{Frame, SampleRate};

/// How long [`Listener::hear`] plays on after the events it waited for.
const SETTLE: Duration = Duration::from_millis(100);

const RATE: f64 = 44_100.0;
const BLOCK: usize = 64;
const SINK: NodeKey = EventRig::SINK;
const INPUT: NodeKey = NodeKey(2);

/// The channel-voice messages of `heard`, in order. What an endpoint's own
/// protocol emits (UMP Stream and Utility messages, MIDI-CI System Exclusive) is
/// not channel voice and is dropped; every channel-voice message is kept, so a
/// duplicated or foreign note stays in what a test compares.
pub(crate) fn channel_voice(heard: &[Ump]) -> Vec<Ump> {
    heard
        .iter()
        .copied()
        .filter(|ump| {
            matches!(
                ump.message_type(),
                MessageType::Midi1ChannelVoice | MessageType::Midi2ChannelVoice
            )
        })
        .collect()
}

pub(crate) struct Listener {
    rig: EventRig,
    clock: BlockClock,
    origin: Instant,
    frames: u64,
    /// Where an inlet is wired: the sink, or an input node in front of it.
    entry: NodeKey,
}

impl Listener {
    /// A graph over `inlets`, whose clock reads the wall time now at frame 0.
    pub(crate) fn over(inlets: &Arc<InputInlets>) -> Self {
        Self::build(inlets, false)
    }

    /// As [`over`](Self::over), with the engine's input node between the
    /// inlets and the log: a MIDI 1.0 message arrives translated.
    pub(crate) fn over_input(inlets: &Arc<InputInlets>) -> Self {
        Self::build(inlets, true)
    }

    fn build(inlets: &Arc<InputInlets>, input: bool) -> Self {
        // The sink hears the one inlet's event input, or, behind the input
        // node, each output port of its first Group.
        let ports = tutti_midi_runtime::MidiInputPorts::FIRST_GROUP.count();
        let slots = if input { ports } else { 1 };
        let mut rig = EventRig::new(RATE, BLOCK, slots);
        if input {
            rig.editor.insert(
                INPUT,
                "input",
                NodeConfig::<f32>::build(&MidiInputConfig::new(), &HostValues::new()),
            );
            for port in 0..ports {
                rig.feed(INPUT, port, port);
            }
        }
        rig.commit();
        let clock = BlockClock::new();
        inlets.set_clock(Some(clock.reader()));
        Self {
            rig,
            clock,
            origin: Instant::now(),
            frames: 0,
            entry: if input { INPUT } else { SINK },
        }
    }

    /// Adds the inlet of a port that opened and wires it to the entry's one
    /// event input.
    pub(crate) fn attach(&mut self, inlet: EventInletNode) {
        let key = NodeKey(100);
        self.rig.editor.insert(key, "inlet", inlet);
        self.rig
            .editor
            .connect_events(
                EventInputPort::new(self.entry, 0),
                EventEdge::Direct(EventOutputPort::new(key, 0)),
            )
            .unwrap();
        self.rig.commit();
    }

    /// Yields for about a block between looks at the wall clock. The rig renders
    /// on real time, so nothing signals the next block: this paces the
    /// renderer, not a wait for an event.
    fn pace() {
        std::thread::sleep(Duration::from_millis(1));
    }

    /// Renders the blocks the wall clock has reached.
    fn play(&mut self) {
        let due = (self.origin.elapsed().as_secs_f64() * RATE) as u64;
        while self.frames + BLOCK as u64 <= due {
            let start = self.origin + Duration::from_secs_f64(self.frames as f64 / RATE);
            self.clock
                .write(start, Frame::new(self.frames), SampleRate::of(RATE));
            self.rig.block(BLOCK);
            self.frames += BLOCK as u64;
        }
    }

    /// Plays until `count` channel-voice messages have arrived or `patience`
    /// has passed, then for [`SETTLE`] more, so that one beyond `count` is heard
    /// too, and returns everything that arrived. Stream and Utility messages an
    /// endpoint emits of its own do not count toward `count`. The wait is for the
    /// notes, not a span guessed to be long enough for a loaded machine.
    pub(crate) fn hear(&mut self, count: usize, patience: Duration) -> Vec<Ump> {
        let end = Instant::now() + patience;
        while self.channel_voice_seen() < count && Instant::now() < end {
            self.play();
            Self::pace();
        }
        self.listen(SETTLE)
    }

    fn channel_voice_seen(&self) -> usize {
        let seen = self.rig.seen.lock().unwrap();
        let heard: Vec<Ump> = seen.iter().map(|&(_, _, ump)| ump).collect();
        channel_voice(&heard).len()
    }

    /// Plays until `probe`, which the caller sends into the wire, is heard, then
    /// drains the probes still in flight. The wait is for the connection to
    /// carry an event, not a span guessed to be long enough: nothing is
    /// buffered when it returns, and an event sent after it is the test's.
    pub(crate) fn ready(&mut self, mut probe: impl FnMut(), patience: Duration) {
        let end = Instant::now() + patience;
        loop {
            probe();
            if !self.listen(Duration::from_millis(20)).is_empty() {
                break;
            }
            assert!(
                Instant::now() < end,
                "the connection never carried an event"
            );
        }
        self.listen(SETTLE);
    }

    /// Plays for `span` of real time and returns what arrived.
    pub(crate) fn listen(&mut self, span: Duration) -> Vec<Ump> {
        let end = Instant::now() + span;
        while Instant::now() < end {
            self.play();
            Self::pace();
        }
        self.rig.take().into_iter().map(|(_, _, ump)| ump).collect()
    }
}
