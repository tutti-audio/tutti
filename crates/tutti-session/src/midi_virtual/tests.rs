use super::*;
use crate::TapEndError;
use crate::midi_port::render;
use crate::wire_ends::WireStart as _;
use crate::{Declarations, Graph};
use tutti_graph::{EventCapacity, EventTapOptions, EventTapReader};
use tutti_midi_hardware::test_support::FakeBackend;
use tutti_midi_runtime::{MidiOut, Outgoing, Taken};
use tutti_ump::MidiChannel;
use tutti_ump::{Address, EndpointName, NoteKeyEvent, Ump};

/// The process's earliest reading, taken before any rig builds a session: an arrival
/// before the session's frame 0, which the inlet places in the next block.
static BEFORE_ANY_SESSION: std::sync::OnceLock<tutti_platform::Instant> =
    std::sync::OnceLock::new();

/// A session over a fake OS hearing Groups 0 and 1, with a virtual input applied.
fn rig() -> (Session, VirtualMidiInput, OpenVirtualEndpoint) {
    BEFORE_ANY_SESSION.get_or_init(tutti_platform::Instant::now);
    let (backend, _) = FakeBackend::build_with(vec![], vec![], usize::MAX);
    let mut s = Session::builder()
        .midi_hardware_over(backend, tutti_midi_hardware::MidiHardwareConfig::new())
        .midi_groups(MidiGroup::of(1))
        .build()
        .expect("builds");
    let spec = VirtualSpec::new(
        EndpointName::new("tutti-virtual-test").unwrap(),
        tutti_fixtures::midi::device_identity(),
        None,
    );
    let wait = s.open_midi_virtual(spec).expect("begins");
    let opened = match std::pin::pin!(wait).poll(&mut Context::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(outcome) => outcome.expect("a fake backend starts at once"),
        Poll::Pending => panic!("a fake backend's start is ready on the first poll"),
    };
    let (input, work) = s.apply(opened).expect("opens");
    let _ = s.update();
    (s, input, work)
}

fn tap(s: &mut Session, end: OutputEnd<&'static str, EventWire>) -> EventTapReader {
    let reader = s
        .open_event_tap(end, EventTapOptions::new(EventCapacity::of(64)))
        .expect("the end is open");
    let _ = s.update();
    reader
}

/// The note numbers of the Note Ons and Note Offs a tap read, in order, as `(on, number)`.
fn notes(tap: &mut EventTapReader) -> Vec<(bool, u8)> {
    tap.drain()
        .filter_map(|event| event.ump.note_key_event())
        .map(|event| match event {
            NoteKeyEvent::On(key) => (true, key.note().get()),
            NoteKeyEvent::Off(key) => (false, key.note().get()),
            other => panic!("only notes were sent: {other:?}"),
        })
        .collect()
}

fn push(work: &mut OpenVirtualEndpoint, address: Address, key: u8) {
    let at = *BEFORE_ANY_SESSION.get().expect("a rig was built");
    let note = tutti_fixtures::midi::note_on(address, key, 0x8000);
    work.producer.push(note, at).expect("room");
}

fn ch(n: u8) -> Address {
    Address::first(MidiChannel::of(n))
}

/// **What the producer is pushed reaches only the end wired for its Group and channel, in
/// order**: Group 0's channel 3 hears 60 and 62, not channel 4's 61 nor Group 1's 63.
#[test]
fn a_virtual_input_hears_only_the_wired_group_and_channel_in_order() {
    let (mut s, input, mut work) = rig();
    let mut heard = tap(&mut s, input.channel(MidiGroup::FIRST, MidiChannel::of(3)));
    push(&mut work, ch(3), 60);
    push(&mut work, ch(4), 61);
    push(&mut work, ch(3), 62);
    push(
        &mut work,
        Address::new(MidiGroup::of(1), MidiChannel::of(3)),
        63,
    );
    s.play().expect("room");
    let mut got = Vec::new();
    for _ in 0..64 {
        render(&mut s, 1);
        got.extend(notes(&mut heard));
        if got.len() >= 2 {
            break;
        }
    }
    render(&mut s, 8);
    got.extend(notes(&mut heard));
    assert_eq!(got, vec![(true, 60), (true, 62)]);
}

/// Whether the input has left everything the session held for it: the table, the retiring
/// list, the graph and the hardware list.
fn left(s: &mut Session, node: NodeKey) -> bool {
    let io = s.midi.hardware.locked().expect("the OS layer");
    let listed = io.ports().list_input_ports().len();
    drop(io);
    let ports = &s.midi.state.ports;
    listed == 0 && ports.input_nodes().is_empty() && !s.graph.contains(node)
}

/// Drops `input` and renders until the graph has rendered past the drop and the session
/// took the node out.
fn retire(s: &mut Session, input: VirtualMidiInput) {
    drop(input);
    let _ = s.update();
    render(s, 4);
    let _ = s.update();
}

/// **A note held at the last handle's drop is released at the wired node, and then the end,
/// its node, its inlet and its port in the hardware list are gone**; a tap on the closed end
/// names it.
#[test]
fn the_last_drop_releases_held_notes_then_retires_the_end() {
    let (mut s, input, mut work) = rig();
    let node = s.midi.state.ports.input_nodes()[0];
    let end = input.end();
    let mut heard = tap(&mut s, input.channel(MidiGroup::FIRST, MidiChannel::of(3)));
    push(&mut work, ch(3), 60);
    s.play().expect("room");
    render(&mut s, 8);
    assert_eq!(notes(&mut heard), vec![(true, 60)]);
    let clone = input.clone();
    drop(input);
    let _ = s.update();
    assert!(s.midi.state.end_node(&end).is_some(), "a clone holds it");
    retire(&mut s, clone);
    assert_eq!(notes(&mut heard), vec![(false, 60)], "released at the drop");
    assert!(left(&mut s, node));
    assert_eq!(s.midi.state.end_node(&end), None);
    let closed = s.open_event_tap(heard_end(&end), EventTapOptions::new(EventCapacity::of(8)));
    assert_eq!(closed.err(), Some(TapEndError::NoSuchEnd(end)));
}

/// **A handle dropped before the work ever ran retires the same way**: nothing is left in the
/// graph or the hardware list, and the work still held is harmless.
#[test]
fn a_handle_dropped_before_the_work_ran_leaks_nothing() {
    let (mut s, input, work) = rig();
    let node = s.midi.state.ports.input_nodes()[0];
    retire(&mut s, input);
    assert!(left(&mut s, node));
    drop(work);
}

/// **A virtual input's retirement follows its handles, never its endpoint**: the endpoint (here
/// the work that would publish it, which owns the producer) dropped first leaves the end open
/// and silent, its handles still wire and tap, and only the last handle's drop retires it.
#[test]
fn an_endpoint_dropped_first_leaves_the_end_open_until_its_handles_drop() {
    let (mut s, input, mut work) = rig();
    let node = s.midi.state.ports.input_nodes()[0];
    let end = input.end();
    let mut heard = tap(&mut s, input.channel(MidiGroup::FIRST, MidiChannel::of(3)));
    push(&mut work, ch(3), 60);
    drop(work);
    s.play().expect("room");
    render(&mut s, 8);
    let _ = s.update();
    assert_eq!(
        notes(&mut heard),
        vec![(true, 60)],
        "what the producer pushed is heard once, and nothing after its drop"
    );
    assert!(s.midi.state.end_node(&end).is_some(), "the end stays open");
    assert!(
        !left(&mut s, node),
        "the end is not retired by the endpoint"
    );
    let again = s.open_event_tap(
        input.channel::<&str>(MidiGroup::FIRST, MidiChannel::of(4)),
        EventTapOptions::new(EventCapacity::of(8)),
    );
    assert!(again.is_ok(), "its handles still tap");
    drop(again);
    retire(&mut s, input);
    assert!(left(&mut s, node));
    assert_eq!(s.midi.state.end_node(&end), None);
}

/// Keeps every packet a sink hands it: what an app's `MidiOut` that forwards to
/// [`VirtualEndpoint::sender`] receives.
#[derive(Default)]
struct Forward(Arc<tutti_rt::Mutex<Vec<Ump>>>);

impl MidiOut for Forward {
    fn queue_timed(&self, events: &[Outgoing]) -> Taken {
        self.0.lock().extend(events.iter().map(|e| e.ump));
        Taken::within(events, events.len())
    }
}

/// **A `MidiSink` over an app's forwarding `MidiOut`, wired from a graph source, hands the
/// forward the events whole and in order**: three Note Ons the producer is pushed come out of the
/// wired end as the same three packets.
#[test]
fn a_sink_forwards_what_a_wired_end_hears_whole_and_in_order() {
    let (mut s, input, mut work) = rig();
    let forward = Forward::default();
    let got = forward.0.clone();
    let sink = s.open_midi_sink(Arc::new(forward)).open();
    let wire = input
        .channel::<&str>(MidiGroup::FIRST, MidiChannel::of(3))
        .connect(&sink);
    s.patch((Declarations::<&str, Graph>::default(), wire))
        .expect("patches");
    let _ = s.update();
    for key in [60, 62, 64] {
        push(&mut work, ch(3), key);
    }
    s.play().expect("room");
    for _ in 0..16 {
        render(&mut s, 1);
        let _ = s.update();
    }
    let pushed: Vec<Ump> = [60, 62, 64]
        .map(|key| tutti_fixtures::midi::note_on(ch(3), key, 0x8000))
        .into();
    assert_eq!(*got.lock(), pushed);
}

/// The start a tap names `end` by.
fn heard_end(end: &SessionEnd) -> OutputEnd<&'static str, EventWire> {
    crate::wire_ends::midi::heard(end.clone(), MidiGroup::FIRST, None)
}
