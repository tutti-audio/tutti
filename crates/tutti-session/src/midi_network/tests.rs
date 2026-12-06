//! Network machinery no declared patch reaches: a wire from a peer that is away. A
//! patch that still declares such a wire is refused whole with `NoSuchEnd`, so only
//! a swap over the `pub(crate)` graph narrows a sink under it.

use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph::Fade;
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_midi_network::{
    ByeReason, Client, Command, Credentials, DatagramBuilder, EndpointIdentity, Event,
    NetworkEndpoint, PingId, SessionConfig, parse,
};
use tutti_platform::Instant;
use tutti_ump::{EndpointName, MidiChannel, MidiGroup, ProductInstanceId};
use tutti_units::Samples;

use crate::graph::Split;
use crate::value::Redeclared;
use crate::{
    Mention, NodeDecl, OpenHost, Owner, Session, SessionEnd, SessionEvent, WireEnds, WireStart,
};

/// A hang guard, never reached by a wait that ends.
const HANG_GUARD: Duration = Duration::from_secs(30);

/// Audio silence and `IN` event inputs.
#[derive(Clone, PartialEq)]
struct EventInputs<const IN: u16>;

impl<const IN: u16> Node for EventInputs<IN> {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).events(IN, 0)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

fn identity() -> EndpointIdentity {
    EndpointIdentity::new(
        EndpointName::new("Laptop").unwrap(),
        ProductInstanceId::new("Laptop").unwrap(),
    )
    .unwrap()
}

/// Reads datagrams into `client` from `socket` until it reports `Event::Established`
/// (or `Event::Closed` when `closing`), answering what it must.
fn pump(socket: &UdpSocket, client: &mut Client, host: SocketAddr, closing: bool) {
    loop {
        while let Some(sent) = client.poll_transmit() {
            socket.send_to(&sent.payload, sent.to).unwrap();
        }
        let done = std::iter::from_fn(|| client.poll_event()).any(|e| match e {
            Event::Closed { .. } => closing,
            Event::Established { .. } => !closing,
            _ => false,
        });
        if done {
            return;
        }
        let mut buffer = [0u8; 2048];
        let (len, _) = socket
            .recv_from(&mut buffer)
            .expect("a datagram within the hang guard");
        client.on_message(host, &buffer[..len], Instant::now());
    }
}

/// **A kept wire from a peer that is away is still reported `Unwired`**: the sink it
/// feeds, re-inserted without the input, takes the edge the peer's node held, and
/// the session names the wire it lost.
#[test]
fn a_kept_wire_from_an_away_peer_is_reported_when_its_sink_loses_the_input() {
    let mut s = Session::builder().build().expect("builds");
    let net = s
        .midi()
        .open_network_host(OpenHost::new(identity(), 0))
        .expect("binds");
    let host = SocketAddr::from(([127, 0, 0, 1], net.local_addr().unwrap().port()));
    let _ = s.update();

    // The peer joins; a Ping answered after it says the Host's socket task has the Session.
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let mut client = Client::new(
        identity(),
        Credentials::none(),
        SessionConfig::default(),
        host,
        Instant::now(),
    );
    client.connect(Instant::now());
    pump(&socket, &mut client, host, false);
    let mut ping = DatagramBuilder::new();
    ping.push(&Command::Ping(PingId::new(1)));
    socket.send_to(&ping.finish(), host).unwrap();
    loop {
        let mut buffer = [0u8; 2048];
        let (len, _) = socket.recv_from(&mut buffer).expect("a reply");
        let replied = parse(&buffer[..len])
            .unwrap()
            .filter_map(Result::ok)
            .any(|c| c == Command::PingReply(PingId::new(1)));
        if replied {
            break;
        }
    }
    let _ = s.update();

    let from = net
        .peer(identity())
        .channel(MidiGroup::FIRST, MidiChannel::FIRST);
    let wire = from.connect(Mention::new("sink").event_input(1));
    s.patch((NodeDecl::new("sink", ForkByClone(EventInputs::<2>)), wire))
        .expect("the peer is established");
    let _ = s.update();
    client.close(Instant::now(), ByeReason::UserTerminated);
    pump(&socket, &mut client, host, true);
    let _ = s.update();

    let sink = s
        .key::<ForkByClone<EventInputs<2>>>(&"sink")
        .expect("declared")
        .erase();
    s.graph
        .replace_split(
            sink,
            Split::of(ForkByClone(EventInputs::<1>)),
            Some(Fade::new(Samples::ZERO)),
            &Redeclared::default(),
        )
        .expect("replaces");
    let mut events = Vec::new();
    let mut block = vec![0.0f32; 512 * 2];
    for _ in 0..8 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
        events.extend(s.update());
    }
    let unwired: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Unwired { key, wires } => Some((*key, wires.clone())),
            _ => None,
        })
        .collect();
    let [(key, wires)] = <[_; 1]>::try_from(unwired)
        .unwrap_or_else(|v| panic!("one Unwired for the sink, got {v:?}"));
    assert_eq!(key, "sink");
    assert!(
        matches!(
            &wires[..],
            [WireEnds::Event(
                Owner::Session(SessionEnd::Peer(_)),
                _,
                Owner::App("sink"),
                1
            )]
        ),
        "the peer's wire: {wires:?}"
    );
}
