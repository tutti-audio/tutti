//! A loopback through the platform's target endpoints (`target`).
//!
//! Sends UMP out through the target's output and reads it back through its input,
//! checking the message survives the round trip. The target is a loopback the whole
//! machine shares, so the tests assert on the events of their own [`Marker`] only.
//!
//! **Linux** loops over the kernel's `Midi Through` port, not VirMIDI: a virmidi port does
//! not echo (writing to it feeds the raw-MIDI device, not that port's own subscribers).
//! The suite needs the `snd-seq` module and a `Midi Through` client (`sudo modprobe
//! snd-seq-dummy`) and fails without them.
//!
//! **Windows** loops over the MIDI service's two cross-wired diagnostic loopback
//! endpoints: out on A, in on B.

use std::sync::Arc;
use std::time::Duration;
use tutti_platform::Instant;

use super::listener::Listener;
use super::target::{input, output};

use tutti_fixtures::midi::{note_off, note_on};
use tutti_graph::EventCapacity;
use tutti_graph_node::Offset;
use tutti_midi_hardware::{MidiHardwareConfig, MidiSession, OpenOutput};
use tutti_midi_runtime::InputInlets;
use tutti_ump::{MidiChannel, NoteKeyEvent, Ump};

/// The proof that `io`'s backend has started.
fn started(io: &MidiSession) -> tutti_midi_hardware::Started {
    tutti_fixtures::block_on(io.start()).expect("the backend starts")
}

/// A session with the target connected both ways, and the graph that
/// listens to it. The fields drop in order: the output, the graph, then the
/// session.
struct Loopback {
    sink: OpenOutput,
    graph: Listener,
    _io: MidiSession,
}

fn open() -> Loopback {
    // 256 events, each placed 20 ms after it arrived.
    let inlets = InputInlets::new(EventCapacity::of(256), Duration::from_millis(20));
    let mut graph = Listener::over(&inlets);
    let executor = tutti_platform::Executor::new();
    let mut io = MidiSession::open(
        &executor,
        tutti_midi_hardware::HardwareMidiInputs::new(Arc::clone(&inlets)),
        MidiHardwareConfig::new(),
    )
    .expect("open MIDI");
    let (inp, out) = (input(io.devices()), output(io.devices()));
    let tutti_midi_hardware::Connected::Opened(inlet) = io
        .connect_input(started(&io), &inp.id)
        .expect("connect input")
    else {
        panic!("a new input opens");
    };
    graph.attach(inlet);
    let mut sink = io
        .connect_output(started(&io), &out.id)
        .expect("connect output");
    // Whatever was buffered before the test is drained with the probes.
    graph.ready(
        || {
            let _ = sink.queue(&[(Offset::ZERO, note_on(MidiChannel::of(1), 59, 0x8100))]);
        },
        Duration::from_secs(30),
    );
    Loopback {
        sink,
        graph,
        _io: io,
    }
}

/// What only this process sends: a channel and a run of ten notes derived from
/// the process id, so that a note another process puts into the kernel-wide
/// loopback is told from this test's. Ids are mapped to 96 distinct
/// (channel, run) pairs, so any 96 consecutive process ids never share one; Windows
/// ids are multiples of 4, so there the suite runs one test at a time instead
/// (`.config/nextest.toml`). The notes sit above the probe's 59.
struct Marker {
    channel: MidiChannel,
    base: u8,
}

impl Marker {
    fn of_this_process() -> Self {
        let slot = (std::process::id() % 96) as u8;
        Self {
            channel: MidiChannel::masked(slot % 16),
            base: 60 + 10 * (slot / 16),
        }
    }

    /// The notes of `events` that this process sent, as (is_on, note).
    fn mine(&self, events: &[Ump]) -> Vec<(bool, u8)> {
        events
            .iter()
            .filter_map(|ev| match ev.note_key_event()? {
                NoteKeyEvent::On(k) => Some((true, k)),
                NoteKeyEvent::Off(k) => Some((false, k)),
                NoteKeyEvent::Sustain { .. } => None,
            })
            .filter(|(_, k)| {
                let note = k.note().get();
                k.address().channel == self.channel && (self.base..self.base + 10).contains(&note)
            })
            .map(|(on, k)| (on, k.note().get()))
            .collect()
    }
}

/// A hang guard: the waits below return when the events arrive.
const PATIENCE: Duration = Duration::from_secs(30);

/// After the expected events, the loopback is drained this long for extras.
const QUIET: Duration = Duration::from_millis(100);

impl Marker {
    /// Plays until `expected` is what `mine` holds of the arrivals, failing
    /// with what was heard after [`PATIENCE`], then drains [`QUIET`] more so a
    /// duplicate is heard too. Returns everything heard.
    fn hear(&self, graph: &mut Listener, expected: &[(bool, u8)]) -> Vec<Ump> {
        let end = Instant::now() + PATIENCE;
        let mut heard = Vec::new();
        while self.mine(&heard).len() < expected.len() {
            assert!(
                Instant::now() < end,
                "{expected:?} never came back; heard {:?}",
                self.mine(&heard)
            );
            heard.extend(graph.listen(Duration::from_millis(5)));
        }
        heard.extend(graph.listen(QUIET));
        heard
    }
}

/// The loopback is machine-wide, so a test running in parallel in another process puts its
/// notes into the stream too: the test asserts on the events of its own [`Marker`] only.
#[test]
fn the_loopback_returns_a_note_on_a_note_off_and_a_burst_of_ten_note_ons() {
    let mut lb = open();
    let m = Marker::of_this_process();
    let base = m.base;

    let on = note_on(m.channel, base, 0x8000);
    assert_eq!(lb.sink.queue(&[(Offset::ZERO, on)]).packets(), 1);
    let heard = m.hear(&mut lb.graph, &[(true, base)]);
    assert_eq!(m.mine(&heard), [(true, base)], "the note on came back once");

    let off = note_off(m.channel, base, 0x4000);
    assert_eq!(lb.sink.queue(&[(Offset::ZERO, off)]).packets(), 1);
    let heard = m.hear(&mut lb.graph, &[(false, base)]);
    assert_eq!(
        m.mine(&heard),
        [(false, base)],
        "the note off came back once"
    );

    for n in base..base + 10 {
        let _ = lb
            .sink
            .queue(&[(Offset::ZERO, note_on(m.channel, n, 0xA000))]);
    }
    let burst: Vec<(bool, u8)> = (base..base + 10).map(|n| (true, n)).collect();
    let heard = m.hear(&mut lb.graph, &burst);
    assert_eq!(
        m.mine(&heard),
        burst,
        "all ten of the burst came back, in order"
    );
}

/// An input closed and the same device reopened at once reopens, and the
/// reopened port hears a note sent afterwards.
#[test]
fn an_input_reopened_at_once_hears_a_note() {
    let inlets = InputInlets::new(EventCapacity::of(256), Duration::from_millis(20));
    let executor = tutti_platform::Executor::new();
    let mut io = MidiSession::open(
        &executor,
        tutti_midi_hardware::HardwareMidiInputs::new(Arc::clone(&inlets)),
        MidiHardwareConfig::new(),
    )
    .expect("open MIDI");
    let (input_id, output_id) = (input(io.devices()).id, output(io.devices()).id);
    let mut sink = io
        .connect_output(started(&io), &output_id)
        .expect("connect output");

    let first = io
        .connect_input(started(&io), &input_id)
        .expect("connect input");
    assert!(matches!(first, tutti_midi_hardware::Connected::Opened(_)));
    drop(first);
    io.disconnect_input(&input_id).expect("the input was open");
    let tutti_midi_hardware::Connected::Opened(inlet) = io
        .connect_input(started(&io), &input_id)
        .expect("reconnects at once")
    else {
        panic!("a closed input opens anew");
    };
    let mut graph = Listener::over(&inlets);
    graph.attach(inlet);
    graph.ready(
        || {
            let _ = sink.queue(&[(Offset::ZERO, note_on(MidiChannel::of(1), 59, 0x8100))]);
        },
        PATIENCE,
    );

    let m = Marker::of_this_process();
    let on = note_on(m.channel, m.base, 0x8000);
    assert_eq!(sink.queue(&[(Offset::ZERO, on)]).packets(), 1);
    let heard = m.hear(&mut graph, &[(true, m.base)]);
    assert_eq!(
        m.mine(&heard),
        [(true, m.base)],
        "the reopened port hears it"
    );
}
