use super::*;
use crate::midi_port::render;
use crate::wire_ends::WireStart as _;
use crate::{
    Declarations, FollowKind, FollowMachineControl, FollowTempo, Graph, MidiEvent, MidiRouteRule,
    MidiRoutes, Modulatable, NodeDecl, PatchError, SessionEvent, TapEndError, UnfollowCause,
};
use tutti_fixtures::Record;
use tutti_graph::{EventCapacity, EventTapOptions, EventTapReader};
use tutti_graph_node::{Cx, EventKind, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_midi_hardware::test_support::FakeBackend;
use tutti_midi_protocol::SysexDeviceId;
use tutti_midi_runtime::{MidiOut, Outgoing, Taken};
use tutti_ump::MidiChannel;
use tutti_ump::{Address, EndpointName, NoteKeyEvent, Ump};
use tutti_ump::{Flex, FlexTempo, Message};
use tutti_units::{Beat, Bpm};

/// The process's earliest reading, taken before any rig builds a session: an arrival
/// before the session's frame 0, which the inlet places in the next block.
static BEFORE_ANY_SESSION: std::sync::OnceLock<tutti_platform::Instant> =
    std::sync::OnceLock::new();

/// A session over a fake OS hearing Groups 0 and 1.
fn build() -> Session {
    BEFORE_ANY_SESSION.get_or_init(tutti_platform::Instant::now);
    let (backend, _) = FakeBackend::build_with(vec![], vec![], usize::MAX);
    Session::builder()
        .midi_hardware_over(backend, tutti_midi_hardware::MidiHardwareConfig::new())
        .midi_groups(MidiGroup::of(1))
        .build()
        .expect("builds")
}

/// Opens a virtual input in `s` and applies it.
fn open_end(s: &mut Session) -> (VirtualMidiInput, OpenVirtualEndpoint) {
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
    let ends = s.apply(opened).expect("opens");
    let _ = s.update();
    ends
}

/// A session with a virtual input applied.
fn rig() -> (Session, VirtualMidiInput, OpenVirtualEndpoint) {
    let mut s = build();
    let (input, work) = open_end(&mut s);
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
fn retire(s: &mut Session, input: VirtualMidiInput) -> Vec<MidiEvent> {
    drop(input);
    let mut events = midi_events(s);
    render(s, 4);
    for _ in 0..4 {
        events.extend(midi_events(s));
        render(s, 1);
    }
    events
}

/// The MIDI events one update reports.
fn midi_events(s: &mut Session) -> Vec<MidiEvent> {
    s.update()
        .into_iter()
        .filter_map(|e| match e {
            SessionEvent::Midi(e) => Some(e),
            _ => None,
        })
        .collect()
}

/// **A note held at the last handle's drop is released at the wired node, and then the end,
/// its node, its inlet and its port in the hardware list are gone**; a tap on the closed end
/// names it.
#[test]
fn the_last_drop_releases_held_notes_then_retires_the_end() {
    let (mut s, input, mut work) = rig();
    let node = s.midi.state.ports.input_nodes()[0];
    let end = sealed::FollowedInput::end(&input);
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
    let mut s = build();
    let nodes = s.graph.node_count();
    let (input, work) = open_end(&mut s);
    assert!(s.graph.node_count() > nodes, "the end added its nodes");
    let node = s.midi.state.ports.input_nodes()[0];
    retire(&mut s, input);
    assert!(left(&mut s, node));
    assert_eq!(s.graph.node_count(), nodes, "the graph is as it was");
    drop(work);
}

/// **A virtual input's retirement follows its handles, never its endpoint**: the endpoint (here
/// the work that would publish it, which owns the producer) dropped first leaves the end open
/// and silent, its handles still wire and tap, and only the last handle's drop retires it.
#[test]
fn an_endpoint_dropped_first_leaves_the_end_open_until_its_handles_drop() {
    let (mut s, input, mut work) = rig();
    let node = s.midi.state.ports.input_nodes()[0];
    let end = sealed::FollowedInput::end(&input);
    let mut heard = tap(&mut s, input.channel(MidiGroup::FIRST, MidiChannel::of(3)));
    push(&mut work, ch(3), 60);
    drop(work);
    s.play().expect("room");
    render(&mut s, 8);
    let _ = s.update();
    assert_eq!(
        notes(&mut heard),
        vec![(true, 60)],
        "what the producer pushed before its drop is heard once"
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

/// A node with one event input that keeps every MIDI event it receives.
#[derive(Clone, Default)]
struct Hears(Record<Ump>);

impl PartialEq for Hears {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

impl Hears {
    const SHAPE: Shape = Shape::EMPTY.events(1, 0);
    const IN: tutti_graph_node::InEvents = Self::SHAPE
        .event_input(0)
        .expect("one event input is declared");
}

impl Node for Hears {
    fn shape(&self) -> Shape {
        Self::SHAPE
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, io: Io<'_>) -> Status {
        let mut heard = self.0.lock().expect("the log is not poisoned");
        for event in io.events(Self::IN) {
            if let EventKind::Midi(ump) = event.kind {
                heard.push(ump);
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// **`every_input`, patched before a virtual input opens, routes the input's events to its
/// target once**: a note the producer is pushed reaches the recording node the route names.
#[test]
fn an_every_input_route_reaches_a_virtual_input_opened_after_it() {
    let mut s = build();
    let seen = Hears::default();
    let mut d = Declarations::<&str, Graph>::default();
    d.extend([NodeDecl::new("target", ForkByClone(seen.clone()))]);
    s.patch((
        d,
        MidiRoutes::every_input().rule(MidiRouteRule::new().to("target")),
    ))
    .expect("patches");
    let (_input, mut work) = open_end(&mut s);
    push(&mut work, ch(3), 60);
    s.play().expect("room");
    render(&mut s, 8);
    assert_eq!(
        seen.0.lock().expect("the log is not poisoned").as_slice(),
        [tutti_fixtures::midi::note_on(ch(3), 60, 0x8000)],
        "the target heard the note once"
    );
}

/// **A virtual input's id is the one its closed end's error names.**
#[test]
fn the_id_names_the_end_a_tap_on_the_closed_input_refuses() {
    let (mut s, input, _work) = rig();
    let id = input.id();
    let end = input.channelless::<&str>(MidiGroup::FIRST);
    retire(&mut s, input);
    let closed = s.open_event_tap(end, EventTapOptions::new(EventCapacity::of(8)));
    assert_eq!(
        closed.err(),
        Some(TapEndError::NoSuchEnd(SessionEnd::MidiVirtual(id)))
    );
}

/// **The input's losses are the pushes its full inlet refused**: a producer pushed until its
/// inlet refuses three events is refused exactly three times, and the input reads three lost.
#[test]
fn losses_count_what_the_full_inlet_refused() {
    let (_s, input, mut work) = rig();
    assert_eq!(input.losses(), Losses::NONE);
    let at = *BEFORE_ANY_SESSION.get().expect("a rig was built");
    let note = tutti_fixtures::midi::note_on(ch(3), 60, 0x8000);
    let mut refused = 0;
    // No block renders, so nothing drains the inlet: it fills within its capacity.
    for _ in 0..(1 << 20) {
        refused += u64::from(work.producer.push(note, at).is_err());
        if refused == 3 {
            break;
        }
    }
    assert_eq!(refused, 3, "the inlet filled");
    assert_eq!(input.losses(), Losses::lost(3));
}

/// **A virtual input refuses each UMP Stream message it is given**: the producer is
/// pushed 600 of them (more than a device port's ring holds), the input reads 600
/// refused, and the note pushed after them is heard.
#[test]
fn losses_count_the_stream_messages_the_input_does_not_take() {
    const N: u64 = 600;
    let (_s, input, mut work) = rig();
    let at = *BEFORE_ANY_SESSION.get().expect("a rig was built");
    let stream = Ump::from(Message::Stream(tutti_ump::Stream::EndpointDiscovery {
        version: tutti_midi_device::UMP_VERSION,
        filter: tutti_ump::DiscoveryFilter {
            endpoint_info: true,
            device_identity: false,
            endpoint_name: false,
            product_instance_id: false,
            stream_configuration: false,
        },
    }));
    for _ in 0..N {
        assert_eq!(
            work.producer.push(stream, at),
            Ok(tutti_midi_hardware::Delivered::Diverted)
        );
    }
    assert_eq!(input.losses(), Losses::refused(N));
    push(&mut work, ch(3), 60);
    assert_eq!(input.losses(), Losses::refused(N), "a note is no loss");
}

/// Pushes a Flex Set Tempo of 90 bpm on Group 0 and renders until the follower reports it.
fn push_ninety_bpm(s: &mut Session, work: &mut OpenVirtualEndpoint) {
    let field = FlexTempo::new((6.0e9 / 90.0) as u32);
    let at = *BEFORE_ANY_SESSION.get().expect("a rig was built");
    s.play().expect("room");
    for _ in 0..8 {
        render(s, 1);
        let _ = s.update();
    }
    let set: Ump = Message::Flex(MidiGroup::FIRST, Flex::SetTempo(field)).into();
    work.producer.push(set, at).expect("room");
    let mut heard = false;
    for _ in 0..64 {
        render(s, 1);
        heard = midi_events(s)
            .iter()
            .any(|e| matches!(e, MidiEvent::TempoFollowed { .. }));
        if heard {
            break;
        }
    }
    assert!(heard, "the follower heard the Set Tempo");
}

/// **A virtual input is followed as a port is**: a Flex Set Tempo of 90 bpm (6.0e9 / 90
/// ten-nanosecond units per quarter, M2-104 7.5.3) steps the effective tempo, and the last
/// handle's drop ends the follower once with `InputGone` and returns the app's 120 bpm.
#[test]
fn a_tempo_follower_on_a_virtual_input_follows_then_ends_with_its_last_drop() {
    let (mut s, input, mut work) = rig();
    s.midi()
        .follow_tempo(FollowTempo::new(&input, MidiGroup::FIRST))
        .expect("follows");
    push_ninety_bpm(&mut s, &mut work);
    let tempo = s
        .get(s.transport_handle().tempo().effective())
        .expect("the session's own");
    // The field's whole units per quarter are the figure's resolution.
    let followed = tempo.tempo_at(Beat::new(1.0e6)).get();
    assert!((followed - 90.0).abs() < 1.0e-5, "followed {followed} bpm");
    let events = retire(&mut s, input);
    assert!(
        matches!(
            events.as_slice(),
            [MidiEvent::Unfollowed {
                follower: FollowKind::Tempo,
                cause: UnfollowCause::InputGone
            }]
        ),
        "one end, named, with its cause; got {events:?}"
    );
    let _ = midi_events(&mut s);
    let tempo = s
        .get(s.transport_handle().tempo().effective())
        .expect("the session's own");
    assert_eq!(
        tempo.constant_tempo(),
        Some(Bpm::of(120.0)),
        "the app's tempo"
    );
}

/// **A machine-control follower on a virtual input ends with `InputGone` at the last drop.**
/// The Beat Clock follower is covered by the port's table of followers, which a copy here
/// would clone.
#[test]
fn a_machine_control_follower_on_a_virtual_input_ends_with_its_last_drop() {
    let (mut s, input, _work) = rig();
    s.midi()
        .follow_machine_control(FollowMachineControl::new(
            &input,
            MidiGroup::FIRST,
            SysexDeviceId::of(5),
        ))
        .expect("follows");
    let clone = input.clone();
    let held = retire(&mut s, input);
    assert!(held.is_empty(), "a clone holds it; got {held:?}");
    let events = retire(&mut s, clone);
    assert!(
        matches!(
            events.as_slice(),
            [MidiEvent::Unfollowed {
                follower: FollowKind::MachineControl,
                cause: UnfollowCause::InputGone
            }]
        ),
        "one end, named, with its cause; got {events:?}"
    );
}

/// **A route set from a virtual input delivers its notes to the rule's target**, and once
/// the input retires a patch naming it is refused with its end.
#[test]
fn a_route_from_a_virtual_input_delivers_then_the_closed_input_is_refused() {
    let (mut s, input, mut work) = rig();
    let id = input.id();
    let seen = Hears::default();
    let mut d = Declarations::<&str, Graph>::default();
    d.extend([NodeDecl::new("tap", ForkByClone(seen.clone()))]);
    s.patch((
        d,
        MidiRoutes::from(&input).rule(MidiRouteRule::new().to("tap")),
    ))
    .expect("patches");
    let _ = s.update();
    push(&mut work, ch(3), 60);
    s.play().expect("room");
    render(&mut s, 8);
    assert_eq!(
        seen.0.lock().expect("the log is not poisoned").as_slice(),
        [tutti_fixtures::midi::note_on(ch(3), 60, 0x8000)],
        "the target heard the note once"
    );
    let again = MidiRoutes::<&str>::from(&input).rule(MidiRouteRule::new().to("tap"));
    let _ = retire(&mut s, input);
    let refused = s.patch((Declarations::<&str, Graph>::default(), again));
    assert_eq!(
        refused.err(),
        Some(PatchError::NoSuchEnd(SessionEnd::MidiVirtual(id)))
    );
}
