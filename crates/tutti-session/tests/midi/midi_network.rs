//! A network endpoint as the session's MIDI, over real UDP sockets on loopback. A
//! Host's peer is a bare `Client` on a socket of the test's: each wait is a blocking
//! read under a hang guard, and a Ping is the barrier that says the Host's socket
//! task has taken everything sent before it.

use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

use crate::committed::committed;
use crate::common::{
    Seen, blocks, device_identity, keys_into, offline, policy_of, polled, relay_out, routed_tap,
    tap_decls, tap_decls_hearing,
};
use futures_lite::StreamExt;
use tutti_fixtures::{block_on_within, wait_until};
use tutti_graph::{EventCapacity, EventTapOptions};
use tutti_midi_device::UMP_VERSION;
use tutti_midi_network::{
    Admission, ByeReason, Client, Command, Credentials, DatagramBuilder, EndedBy, EndpointIdentity,
    Event, Host, HostConfig, NetworkEndpoint, NetworkLink, PingId, SessionConfig, parse,
    txt_properties,
};
use tutti_platform::{Executor, Instant};
use tutti_session::{
    FollowTempo, Mention, MidiEvent, MidiNetwork, MidiPolicy, NetworkError, NetworkEvent,
    OpenClient, OpenHost, PatchError, Session, SessionEnd, SessionEvent, Stamp, TapEndError,
    Target, UnfollowCause, WireStart,
};
use tutti_ump::{
    Address, CCNumber, ControlValue, DeviceIdentity, DiscoveryFilter, EndpointName, Form, Message,
    MidiChannel, MidiGroup, NoteNumber, NoteVelocity, ProductInstanceId, Protocol, StreamConfig,
    Sysex7Packet, SysexStatus, U7,
};
use tutti_ump::{Flex, FlexTempo, Stream, Ump, Voice2};

/// A hang guard, never reached by a wait that ends.
const HANG_GUARD: Duration = Duration::from_secs(30);

fn identity(name: &str, id: &str) -> EndpointIdentity {
    EndpointIdentity::new(
        EndpointName::new(name).unwrap(),
        ProductInstanceId::new(id).unwrap(),
    )
    .unwrap()
}

fn note_on(note: u8) -> Ump {
    Message::midi2(
        MidiChannel::FIRST,
        Voice2::note_on(NoteNumber::of(note), NoteVelocity::new(0x8000)),
    )
    .into()
}

/// A Client endpoint on a socket of its own, driven by the test.
struct Peer {
    socket: UdpSocket,
    client: Client,
    host: SocketAddr,
}

impl Peer {
    /// A peer named `name` that will invite the Host listening on `port`.
    fn new(name: &str, port: u16) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let host = SocketAddr::from(([127, 0, 0, 1], port));
        let client = Client::new(
            identity(name, name),
            Credentials::none(),
            SessionConfig::default(),
            host,
            Instant::now(),
        );
        Self {
            socket,
            client,
            host,
        }
    }

    fn flush(&mut self) {
        while let Some(sent) = self.client.poll_transmit() {
            self.socket.send_to(&sent.payload, sent.to).unwrap();
        }
    }

    fn connect(&mut self) {
        self.client.connect(Instant::now());
        self.flush();
    }

    fn recv(&self) -> Vec<u8> {
        let mut buffer = [0u8; 2048];
        let (len, _) = self
            .socket
            .recv_from(&mut buffer)
            .expect("a datagram within the hang guard");
        buffer[..len].to_vec()
    }

    /// Reads datagrams into the Client until it reports an event `want` takes.
    fn next_event<T>(&mut self, mut want: impl FnMut(&Event) -> Option<T>) -> T {
        loop {
            while let Some(event) = self.client.poll_event() {
                if let Some(found) = want(&event) {
                    return found;
                }
            }
            let datagram = self.recv();
            self.client.on_message(self.host, &datagram, Instant::now());
            self.flush();
        }
    }

    /// Reads datagrams until the Client's Session is established.
    fn established(&mut self) {
        self.next_event(|e| matches!(e, Event::Established { .. }).then_some(()));
    }

    /// Returns once the Host's socket task has taken every datagram sent so far: a
    /// Ping is answered after the datagrams before it, and what each of them
    /// queued for the session is queued before the reply is sent.
    fn barrier(&mut self, id: u32) {
        let mut ping = DatagramBuilder::new();
        ping.push(&Command::Ping(PingId::new(id)));
        self.socket.send_to(&ping.finish(), self.host).unwrap();
        loop {
            let datagram = self.recv();
            let replied = parse(&datagram)
                .unwrap()
                .filter_map(Result::ok)
                .any(|c| c == Command::PingReply(PingId::new(id)));
            if replied {
                return;
            }
            self.client.on_message(self.host, &datagram, Instant::now());
            self.flush();
        }
    }

    /// Connects and returns once the Host has the Session, and its socket task has
    /// taken everything sent so far.
    fn join(&mut self) {
        self.connect();
        self.established();
        self.barrier(1);
    }

    /// Reads datagrams until the Session ends: who ended it, and why.
    fn closed(&mut self) -> (EndedBy, ByeReason) {
        self.next_event(|e| match e {
            Event::Closed {
                ended_by, reason, ..
            } => Some((*ended_by, *reason)),
            _ => None,
        })
    }

    /// The UMP the Host has sent so far that the Client has read, once a barrier
    /// has taken the datagrams: in the order they came.
    fn received(&mut self) -> Vec<Ump> {
        std::iter::from_fn(|| self.client.poll_event())
            .filter_map(|event| match event {
                Event::Ump { packet, .. } => Some(packet),
                _ => None,
            })
            .collect()
    }

    fn send(&mut self, packets: &[Ump]) {
        self.client.send(Instant::now(), packets).unwrap();
        self.flush();
    }

    /// The UMP the Host sends in `s`'s next update: the Ping `ping` is answered after
    /// the datagrams the update queued before it.
    fn after_update(&mut self, s: &mut Session, ping: u32) -> Vec<Ump> {
        let _ = s.update();
        self.barrier(ping);
        self.received()
    }

    /// Reads datagrams until the Host's Bye Reply to the Bye this peer sent.
    fn until_bye_reply(&self) {
        loop {
            let datagram = self.recv();
            let replied = parse(&datagram)
                .unwrap()
                .filter_map(Result::ok)
                .any(|c| c == Command::ByeReply);
            if replied {
                return;
            }
        }
    }

    fn close(&mut self, reason: ByeReason) {
        self.client.close(Instant::now(), reason);
        self.flush();
    }
}

/// A session, and a Host endpoint it opened on a port the OS picked.
fn hosting(admission: Admission) -> (Session, MidiNetwork<Host>, u16) {
    host_on(offline(), admission)
}

/// `s`, and a Host endpoint it opened on a port the OS picked.
fn host_on(mut s: Session, admission: Admission) -> (Session, MidiNetwork<Host>, u16) {
    let net = s
        .midi()
        .open_network_host(OpenHost::new(identity("Studio", "HOST-1"), 0).admission(admission))
        .expect("binds");
    let port = net.local_addr().unwrap().port();
    let _ = s.update();
    (s, net, port)
}

/// The network reports of one update.
fn reports(events: Vec<SessionEvent>) -> Vec<NetworkEvent> {
    events
        .into_iter()
        .filter_map(|e| match e {
            SessionEvent::Midi(MidiEvent::Network(report)) => Some(report),
            _ => None,
        })
        .collect()
}

/// An invitation to a confirming Host is reported and waits; an accept
/// establishes the peer.
#[test]
fn an_invitation_is_reported_and_an_accept_establishes_the_peer() {
    let (mut s, net, port) = hosting(Admission::Confirm);
    let mut peer = Peer::new("Laptop", port);
    let laptop = identity("Laptop", "Laptop");
    peer.connect();
    // The Host's Pending reply is sent after the invitation is queued for the session.
    while peer.client.remote().is_none() {
        let datagram = peer.recv();
        peer.client.on_message(peer.host, &datagram, Instant::now());
    }
    let heard = reports(s.update());
    assert!(
        matches!(&heard[..], [NetworkEvent::Invited { identity }] if *identity == laptop),
        "{heard:?}"
    );
    assert!(net.peers().is_empty(), "an invitation is no Session");
    assert_eq!(
        net.accept(identity("Other", "Other")),
        Err(NetworkError::UnknownPeer)
    );

    net.accept(laptop).unwrap();
    peer.established();
    let heard = reports(s.update());
    assert!(
        matches!(&heard[..], [NetworkEvent::Connected { identity }] if *identity == laptop),
        "{heard:?}"
    );
    assert_eq!(net.peers(), [laptop]);
    assert_eq!(net.accept(laptop), Err(NetworkError::NoInvitation));
}

/// A decline tells the peer, with its reason, and makes no input entry.
#[test]
fn a_decline_ends_the_invitation_with_its_reason() {
    let (mut s, net, port) = hosting(Admission::Confirm);
    let mut peer = Peer::new("Laptop", port);
    let laptop = identity("Laptop", "Laptop");
    peer.connect();
    peer.barrier(1);
    let _ = s.update();
    net.decline(laptop).unwrap();
    let (by, reason) = peer.closed();
    assert_eq!((by, reason), (EndedBy::Remote, ByeReason::UserDeclined));
    // The peer answered the Bye; the Host's socket task has taken the answer.
    peer.barrier(2);
    let heard = reports(s.update());
    assert!(
        matches!(
            &heard[..],
            [NetworkEvent::Ended { identity, by: EndedBy::Local, reason: ByeReason::UserDeclined }]
                if *identity == laptop
        ),
        "{heard:?}"
    );
    assert!(net.peers().is_empty());
}

/// UMP a peer sends reaches a node of the graph through the peer's input node and
/// the session's route rule.
#[test]
fn a_peers_ump_reaches_a_graph_node() {
    let (mut s, net, port) = hosting(Admission::Open);
    let seen = routed_tap(&mut s);
    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let heard = reports(s.update());
    assert!(
        matches!(&heard[..], [NetworkEvent::Connected { .. }]),
        "{heard:?}"
    );

    peer.send(&[note_on(60), note_on(64)]);
    peer.barrier(2);
    let _ = s.update();
    blocks(&mut s, 2);
    let heard: Vec<Ump> = seen.lock().unwrap().iter().map(|(_, ump)| *ump).collect();
    assert_eq!(heard, [note_on(60), note_on(64)], "once and in order");
    drop(net);
}

/// **A peer's end carries what the peer sends, and names no node while the peer is not
/// established.** A wire from `peer(identity)` made before the peer connects is refused with
/// the peer's end, as is a tap on it; once the peer is established the same wire is taken,
/// and the peer's note arrives once, in order.
#[test]
fn a_peers_end_carries_what_it_sends_once_it_is_established() {
    let (mut s, net, port) = hosting(Admission::Open);
    let laptop = identity("Laptop", "Laptop");
    let from = net
        .peer(laptop)
        .channel(MidiGroup::FIRST, MidiChannel::FIRST);
    let wire = from.clone().connect(Mention::new("tap").event_input(0));
    let _ = s.update();
    let absent = s.patch((tap_decls(["tap"]).0, wire.clone()));
    assert!(
        matches!(&absent, Err(PatchError::NoSuchEnd(SessionEnd::Peer(peer))) if peer.identity == laptop),
        "{absent:?}"
    );
    assert_eq!(committed(&s.update()), 0, "nothing changed");
    let tapped = s.open_event_tap(from, EventTapOptions::new(EventCapacity::of(64)));
    assert!(matches!(
        tapped,
        Err(TapEndError::NoSuchEnd(SessionEnd::Peer(peer))) if peer.identity == laptop
    ));

    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let _ = s.update();
    let (d, [seen]) = tap_decls(["tap"]);
    s.patch((d, wire)).expect("the peer is established");
    let _ = s.update();
    peer.send(&[note_on(60)]);
    peer.barrier(2);
    let _ = s.update();
    blocks(&mut s, 2);
    let heard: Vec<Ump> = seen.lock().unwrap().iter().map(|(_, ump)| *ump).collect();
    assert_eq!(heard, [note_on(60)]);
    drop(net);
}

/// An event the graph sends to the network's output node reaches the peer, as
/// the UMP the spec lays out.
#[test]
fn a_graph_event_reaches_the_peer() {
    let (mut s, net, port) = hosting(Admission::Open);
    let mut keys = keys_into(&mut s, relay_out().connect(&net));
    let _ = s.update();
    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let _ = s.update();

    keys.note_on(
        Stamp::NextBlock,
        MidiChannel::FIRST,
        NoteNumber::of(72),
        NoteVelocity::new(0x8000),
    )
    .unwrap();
    blocks(&mut s, 2);
    let _ = s.update();
    let got = peer.next_event(|e| match e {
        Event::Ump { packet, .. } => Some(*packet),
        _ => None,
    });
    assert_eq!(got, note_on(72));
    assert_eq!(net.losses().refused, 0, "a Session took it");
}

/// **A peer that joins an output that has been playing is caught up, and it
/// alone**: the setup the output sent (SysEx, then the channel's program, then
/// its controllers), whatever order it was sent in; the peer already listening
/// hears nothing more. The order is the record's documented catch-up order.
#[test]
fn a_peer_that_joins_is_caught_up_to_what_the_output_said_and_the_others_hear_nothing() {
    let (mut s, net, port) = hosting(Admission::Open);
    let mut keys = keys_into(&mut s, relay_out().connect(&net));
    let _ = s.update();
    let mut a = Peer::new("Laptop", port);
    a.join();
    let _ = s.update();

    let address = Address::first(MidiChannel::FIRST);
    let volume: Ump = Message::midi2(
        address,
        Voice2::ControlChange {
            controller: CCNumber::VOLUME,
            value: ControlValue::new(1 << 30),
        },
    )
    .into();
    let program: Ump = Message::midi2(
        address,
        Voice2::ProgramChange {
            program: U7::of(5),
            bank: None,
        },
    )
    .into();
    let reset: Ump = Message::Sysex7(
        MidiGroup::FIRST,
        Sysex7Packet::new(SysexStatus::Complete, &[0x7F, 0x7F, 0x04, 0x01, 0x00, 0x7F]).unwrap(),
    )
    .into();
    for ump in [volume, program, reset] {
        keys.push(Stamp::NextBlock, ump).unwrap();
    }
    blocks(&mut s, 2);
    let _ = s.update();
    a.barrier(2);
    assert_eq!(
        a.received(),
        [volume, program, reset],
        "heard as it was sent"
    );

    let mut b = Peer::new("Tablet", port);
    b.join();
    let _ = s.update();
    b.barrier(2);
    assert_eq!(
        b.received(),
        [reset, program, volume],
        "SysEx, then the program, then the controllers"
    );
    a.barrier(3);
    assert_eq!(
        a.received(),
        [],
        "a peer already listening hears nothing more"
    );
}

/// With no Session the output has nowhere to send: events are counted refused.
#[test]
fn an_event_with_no_peer_is_counted_refused() {
    let (mut s, net, _) = hosting(Admission::Open);
    let mut keys = keys_into(&mut s, relay_out().connect(&net));
    let _ = s.update();
    keys.note_on(
        Stamp::NextBlock,
        MidiChannel::FIRST,
        NoteNumber::of(60),
        NoteVelocity::new(0x8000),
    )
    .unwrap();
    blocks(&mut s, 2);
    let _ = s.update();
    assert_eq!(net.losses().refused, 1);
}

/// A Host's Clients each have an input of their own; a Bye from one ends its
/// Session alone, reported with who ended it and why.
#[test]
fn a_peers_bye_ends_its_session_alone() {
    let (mut s, net, port) = hosting(Admission::Open);
    let mut stay = Peer::new("Stays", port);
    let mut leave = Peer::new("Leaves", port);
    for peer in [&mut stay, &mut leave] {
        peer.join();
    }
    let heard = reports(s.update());
    assert_eq!(heard.len(), 2, "{heard:?}");
    let (stays, leaves) = (identity("Stays", "Stays"), identity("Leaves", "Leaves"));
    assert_eq!(net.peers().len(), 2);

    leave.close(ByeReason::UserTerminated);
    leave.next_event(|e| matches!(e, Event::Closed { .. }).then_some(()));
    let heard = reports(s.update());
    assert!(
        matches!(
            &heard[..],
            [NetworkEvent::Ended { identity, by: EndedBy::Remote, reason: ByeReason::UserTerminated }]
                if *identity == leaves
        ),
        "{heard:?}"
    );
    assert_eq!(net.peers(), [stays]);
}

/// Dropping the handle ends the network: the next update retires the entries and
/// the link's Bye reaches every peer.
#[test]
fn dropping_the_network_sends_bye_to_the_peer() {
    let (mut s, net, port) = hosting(Admission::Open);
    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let _ = s.update();
    let tapped = s
        .open_event_tap(
            net.peer(identity("Laptop", "Laptop"))
                .channelless(MidiGroup::FIRST),
            EventTapOptions::new(EventCapacity::of(64)),
        )
        .expect("the peer is established");
    let _ = s.update();
    assert!(!tapped.source_gone());

    drop(net);
    let _ = s.update();
    let (by, reason) = peer.closed();
    assert_eq!((by, reason), (EndedBy::Remote, ByeReason::PowerDown));
    blocks(&mut s, 2);
    let _ = s.update();
    blocks(&mut s, 1);
    let _ = s.update();
    assert!(tapped.source_gone(), "the peer's input node left");
}

/// A session ends its links when it drops, whatever handles live: the peer's Bye
/// arrives when the session drops, not when the handle does.
#[test]
fn the_session_ends_its_links_when_it_drops_though_a_handle_lives() {
    let (mut s, net, port) = hosting(Admission::Open);
    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let _ = s.update();
    drop(s);
    assert_eq!(peer.closed(), (EndedBy::Remote, ByeReason::PowerDown));
    drop(net);
}

/// **A peer back under its identity from another address is the same input**: the
/// old Session is reported replaced before the new one connects, and a wire from
/// the peer's end declared before the replacement still carries what the new Session
/// sends. The network keeps one input node per identity until it closes.
#[test]
fn a_peer_back_from_another_address_keeps_its_wire() {
    let (mut s, net, port) = hosting(Admission::Open);
    let laptop = identity("Laptop", "Laptop");
    let mut first = Peer::new("Laptop", port);
    first.join();
    let _ = s.update();
    let (d, [seen]) = tap_decls(["tap"]);
    s.patch((
        d,
        net.peer(laptop)
            .channel(MidiGroup::FIRST, MidiChannel::FIRST)
            .connect(Mention::new("tap").event_input(0)),
    ))
    .expect("the peer is established");
    let _ = s.update();
    first.send(&[note_on(60)]);
    first.barrier(2);
    let _ = s.update();
    blocks(&mut s, 2);

    let mut second = Peer::new("Laptop", port);
    second.join();
    let heard = reports(s.update());
    assert!(
        matches!(
            &heard[..],
            [
                NetworkEvent::Replaced { identity: gone },
                NetworkEvent::Connected { identity: came },
            ] if *gone == laptop && *came == laptop
        ),
        "{heard:?}"
    );
    assert_eq!(net.peers(), [laptop], "one peer, as before");
    second.send(&[note_on(64)]);
    second.barrier(2);
    let _ = s.update();
    blocks(&mut s, 2);
    let heard: Vec<Ump> = seen.lock().unwrap().iter().map(|(_, ump)| *ump).collect();
    let note_off_60: Ump = Message::midi2(
        MidiChannel::FIRST,
        Voice2::note_off(NoteNumber::of(60), NoteVelocity::MIN),
    )
    .into();
    assert_eq!(
        heard,
        [note_on(60), note_off_60, note_on(64)],
        "what the old Session held is released, and the wire declared before the replacement carries the new one"
    );
}

/// **A peer that leaves has its held notes ended at the routed target, its end names no
/// node while it is away, and a wire declared from it carries it again when it returns.**
/// A note the peer held gets its Note Off after the Bye, a patch that names the lost peer
/// is refused with its end, and so is a tap on it.
#[test]
fn a_lost_peers_end_is_refused_and_its_wire_is_silent_until_it_returns() {
    let (mut s, net, port) = hosting(Admission::Open);
    let laptop = identity("Laptop", "Laptop");
    let mut first = Peer::new("Laptop", port);
    first.join();
    let _ = s.update();
    let from = net
        .peer(laptop)
        .channel(MidiGroup::FIRST, MidiChannel::FIRST);
    let wire = from.clone().connect(Mention::new("tap").event_input(0));
    let (d, [seen]) = tap_decls(["tap"]);
    s.patch((d, wire.clone())).expect("the peer is established");
    let _ = s.update();
    first.send(&[note_on(60)]);
    first.barrier(2);
    let _ = s.update();
    blocks(&mut s, 2);

    first.close(ByeReason::UserTerminated);
    first.next_event(|e| matches!(e, Event::Closed { .. }).then_some(()));
    let heard = reports(s.update());
    assert!(
        matches!(&heard[..], [NetworkEvent::Ended { identity, .. }] if *identity == laptop),
        "{heard:?}"
    );
    assert!(net.peers().is_empty(), "no peer is established");
    blocks(&mut s, 4);
    let _ = s.update();
    let note_off_60: Ump = Message::midi2(
        MidiChannel::FIRST,
        Voice2::note_off(NoteNumber::of(60), NoteVelocity::MIN),
    )
    .into();
    let heard =
        |seen: &Seen| -> Vec<Ump> { seen.lock().unwrap().iter().map(|(_, ump)| *ump).collect() };
    assert_eq!(
        heard(&seen),
        [note_on(60), note_off_60],
        "the note the peer held is ended, and nothing follows"
    );

    let (d, _) = tap_decls(["tap"]);
    let refused = s.patch((d, wire.clone()));
    assert!(
        matches!(&refused, Err(PatchError::NoSuchEnd(SessionEnd::Peer(peer))) if peer.identity == laptop),
        "{refused:?}"
    );
    let tapped = s.open_event_tap(from, EventTapOptions::new(EventCapacity::of(64)));
    assert!(matches!(
        tapped,
        Err(TapEndError::NoSuchEnd(SessionEnd::Peer(peer))) if peer.identity == laptop
    ));
    blocks(&mut s, 4);
    assert_eq!(
        heard(&seen).len(),
        2,
        "the wire reads silence while it is away"
    );

    let mut second = Peer::new("Laptop", port);
    second.join();
    let _ = s.update();
    assert_eq!(net.peers(), [laptop]);
    second.send(&[note_on(64)]);
    second.barrier(2);
    let _ = s.update();
    blocks(&mut s, 2);
    assert_eq!(
        heard(&seen),
        [note_on(60), note_off_60, note_on(64)],
        "the wire declared before the peer left carries it again"
    );
}

/// A hosting session whose peer "Laptop" has joined and whose first channel is wired to
/// the tap "tap": the session, the network (the peer lives while it is held), the host's port, the peer and what the tap saw.
fn laptop_wired_to_a_tap() -> (Session, MidiNetwork<Host>, u16, Peer, Seen) {
    let (mut s, net, port) = hosting(Admission::Open);
    let mut first = Peer::new("Laptop", port);
    first.join();
    let _ = s.update();
    let from = net
        .peer(identity("Laptop", "Laptop"))
        .channel(MidiGroup::FIRST, MidiChannel::FIRST);
    let wire = from.connect(Mention::new("tap").event_input(0));
    let (d, [seen]) = tap_decls(["tap"]);
    s.patch((d, wire)).expect("the peer is established");
    let _ = s.update();
    (s, net, port, first, seen)
}

/// **A wire from a peer that is away is taken out by a patch that drops it**: the peer
/// that returns plays nothing through it.
#[test]
fn a_wire_dropped_while_its_peer_is_away_stays_dropped_when_the_peer_returns() {
    let (mut s, _net, port, mut first, seen) = laptop_wired_to_a_tap();
    first.close(ByeReason::UserTerminated);
    first.next_event(|e| matches!(e, Event::Closed { .. }).then_some(()));
    let _ = s.update();
    blocks(&mut s, 2);

    s.patch(tap_decls_hearing([("tap", &seen)]))
        .expect("a patch without the wire");
    let _ = s.update();

    let mut second = Peer::new("Laptop", port);
    second.join();
    let _ = s.update();
    second.send(&[note_on(64)]);
    second.barrier(2);
    let _ = s.update();
    blocks(&mut s, 4);
    assert!(
        seen.lock().unwrap().is_empty(),
        "the dropped wire carries nothing"
    );
}

/// **What a Session queued before it ended is not played as the next Session's**: a peer
/// that leaves and returns between two updates has its input empty, so no note it
/// never ended sounds.
#[test]
fn a_peer_that_returns_before_a_block_plays_nothing_its_old_session_queued() {
    let (mut s, _net, port, mut first, seen) = laptop_wired_to_a_tap();

    first.send(&[note_on(60)]);
    first.barrier(2);
    first.close(ByeReason::UserTerminated);
    first.next_event(|e| matches!(e, Event::Closed { .. }).then_some(()));
    let mut second = Peer::new("Laptop", port);
    second.join();
    let _ = s.update();
    blocks(&mut s, 4);
    assert!(
        seen.lock().unwrap().is_empty(),
        "the old Session's note-on is dropped with it"
    );
}

/// **A follower of a peer does not end while the peer is away**: it reads silence, and
/// follows the next Session of the same peer. It ends when the network closes.
#[test]
fn a_follower_of_a_peer_outlives_its_sessions_and_ends_with_the_network() {
    let flex_tempo = |bpm: f64| -> Ump {
        Message::Flex(
            MidiGroup::FIRST,
            Flex::SetTempo(FlexTempo::new((6.0e9 / bpm) as u32)),
        )
        .into()
    };
    let followed = |s: &mut Session| -> Vec<MidiEvent> {
        let mut events = Vec::new();
        for _ in 0..40 {
            blocks(s, 1);
            events.extend(s.update().into_iter().filter_map(|e| match e {
                SessionEvent::Midi(e) => Some(e),
                _ => None,
            }));
        }
        events
    };
    let (mut s, net, port) = hosting(Admission::Open);
    let laptop = identity("Laptop", "Laptop");
    let mut first = Peer::new("Laptop", port);
    first.join();
    let _ = s.update();
    s.midi()
        .follow_tempo(FollowTempo::new(&net.peer(laptop), MidiGroup::FIRST))
        .expect("the peer is established");
    let _ = followed(&mut s);
    first.send(&[flex_tempo(90.0)]);
    first.barrier(2);
    let events = followed(&mut s);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, MidiEvent::TempoFollowed { tempo, .. } if (tempo.get() - 90.0).abs() < 0.01)),
        "{events:?}"
    );

    first.close(ByeReason::UserTerminated);
    first.next_event(|e| matches!(e, Event::Closed { .. }).then_some(()));
    let events = followed(&mut s);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, MidiEvent::Unfollowed { .. })),
        "the peer being away is not an end: {events:?}"
    );

    let mut second = Peer::new("Laptop", port);
    second.join();
    let _ = s.update();
    second.send(&[flex_tempo(100.0)]);
    second.barrier(2);
    let events = followed(&mut s);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, MidiEvent::TempoFollowed { tempo, .. } if (tempo.get() - 100.0).abs() < 0.01)),
        "the next Session is followed: {events:?}"
    );

    drop(net);
    let events = followed(&mut s);
    assert!(
        events.iter().any(|e| matches!(
            e,
            MidiEvent::Unfollowed {
                cause: UnfollowCause::InputGone,
                ..
            }
        )),
        "the network's end ends it: {events:?}"
    );
}

/// A session that is a Client of a Host hears it: the Host's UMP reaches the
/// graph through the Host's input node.
#[test]
fn a_client_session_hears_its_host() {
    let executor = Executor::new();
    let host = NetworkLink::bind(
        &executor,
        "127.0.0.1:0",
        Host::new(HostConfig::new(identity("Studio", "HOST-1"))),
    )
    .unwrap();
    let addr = host.local_addr().unwrap();
    let mut s = offline();
    let seen = routed_tap(&mut s);
    let net = s
        .midi()
        .open_network_client(OpenClient::new(
            identity("Laptop", "CLIENT-1"),
            SocketAddr::from(([127, 0, 0, 1], addr.port())),
        ))
        .expect("binds");

    // The Host's link has the Session established once its stream says so.
    block_on_within(
        host.events()
            .find(|event| matches!(event, Event::Established { .. })),
        HANG_GUARD,
    )
    .expect("the Host establishes within the hang guard");
    // The session learns of its end of it in `update`, which is the session's only
    // read of its link, so the wait is a look at `update` until the link's task,
    // which another thread runs, has queued it.
    let studio = identity("Studio", "HOST-1");
    let mut heard = Vec::new();
    wait_until("the session to connect", HANG_GUARD, || {
        heard.extend(reports(s.update()));
        net.peers().contains(&studio)
    });
    assert!(matches!(
        heard.first(),
        Some(NetworkEvent::Connected { identity }) if *identity == studio
    ));
    assert_eq!(host.with(|h, _| h.session_count()), 1);
    let client = SocketAddr::from(([127, 0, 0, 1], net.local_addr().unwrap().port()));
    host.with(|h, now| h.send(now, client, &[note_on(65)]))
        .unwrap();
    wait_until("the Host's UMP to reach the graph", HANG_GUARD, || {
        let _ = s.update();
        blocks(&mut s, 1);
        !seen.lock().unwrap().is_empty()
    });
    assert_eq!(seen.lock().unwrap()[0].1, note_on(65));
}

// --- The Endpoint a network peer discovers ---

/// An Endpoint Discovery asking for the Endpoint Info, name and Product Instance Id,
/// and the Device Identity when `device_identity`.
fn discovery(device_identity: bool) -> Ump {
    discovery_of(device_identity, false)
}

/// [`discovery`], and the Stream Configuration when `stream_configuration`.
fn discovery_of(device_identity: bool, stream_configuration: bool) -> Ump {
    Message::Stream(Stream::EndpointDiscovery {
        version: UMP_VERSION,
        filter: DiscoveryFilter {
            endpoint_info: true,
            device_identity,
            endpoint_name: true,
            product_instance_id: true,
            stream_configuration,
        },
    })
    .into()
}

/// The Device Identity Notifications among `packets`.
fn identities(packets: &[Ump]) -> Vec<DeviceIdentity> {
    packets
        .iter()
        .filter_map(|ump| match ump.decode() {
            Ok(Message::Stream(Stream::DeviceIdentity(device))) => Some(device),
            _ => None,
        })
        .collect()
}

/// The Stream Configuration Notifications among `packets`.
fn configurations(packets: &[Ump]) -> Vec<StreamConfig> {
    packets
        .iter()
        .filter_map(|ump| match ump.decode() {
            Ok(Message::Stream(Stream::StreamConfigurationNotification(config))) => Some(config),
            _ => None,
        })
        .collect()
}

/// The peers `events` say were told their identity was withdrawn.
fn withdrawn(events: Vec<SessionEvent>) -> Vec<EndpointIdentity> {
    reports(events)
        .into_iter()
        .filter_map(|report| match report {
            NetworkEvent::IdentityWithdrawn { identity } => Some(identity),
            _ => None,
        })
        .collect()
}

/// The text of the Stream notifications `part` takes the 14 bytes of, in order.
fn text(packets: &[Ump], part: fn(Stream) -> Option<(Form, [u8; 14])>) -> String {
    let bytes: Vec<u8> = packets
        .iter()
        .filter_map(|ump| match ump.decode() {
            Ok(Message::Stream(stream)) => part(stream),
            _ => None,
        })
        .flat_map(|(_, bytes)| bytes)
        .take_while(|&byte| byte != 0)
        .collect();
    String::from_utf8(bytes).unwrap()
}

fn name_part(stream: Stream) -> Option<(Form, [u8; 14])> {
    match stream {
        Stream::EndpointName(form, bytes) => Some((form, bytes)),
        _ => None,
    }
}

fn instance_part(stream: Stream) -> Option<(Form, [u8; 14])> {
    match stream {
        Stream::ProductInstanceId(form, bytes) => Some((form, bytes)),
        _ => None,
    }
}

/// The Endpoint Name and Product Instance Id Notifications among `packets`, and whether
/// an Endpoint Info came: what a discovery answered.
fn answered(packets: &[Ump]) -> (String, String, bool) {
    let info = packets
        .iter()
        .any(|ump| matches!(ump.decode(), Ok(Message::Stream(Stream::EndpointInfo(_)))));
    (text(packets, name_part), text(packets, instance_part), info)
}

/// **A Host answers a peer's Endpoint Discovery as the Endpoint its TXT record and its
/// Invitation reply describe**: the Endpoint Info, then the name and the Product
/// Instance Id the TXT carries, which are the ones the Invitation reply named.
///
/// Spec: m2-124/4.4#4, m2-124/4.4#9, m2-124/6.5#6
#[test]
fn a_hosts_endpoint_notifications_equal_its_txt_and_its_invitation_reply() {
    let studio = identity("Studio", "HOST-1");
    let (mut s, net, port) = hosting(Admission::Open);
    let mut peer = Peer::new("Laptop", port);
    peer.connect();
    let replied = peer.next_event(|e| match e {
        Event::Established { remote, .. } => Some(*remote),
        _ => None,
    });
    peer.barrier(1);
    let _ = s.update();

    peer.send(&[discovery(false)]);
    peer.barrier(2);
    let _ = s.update();
    // A bounded read: a Host that does not answer fails the test, not hangs it.
    peer.socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut heard = Vec::new();
    let guard = Instant::now() + Duration::from_secs(10);
    while Instant::now() < guard {
        while let Some(event) = peer.client.poll_event() {
            if let Event::Ump { packet, .. } = event {
                heard.push(packet);
            }
        }
        let mut buffer = [0u8; 2048];
        if heard.len() >= 3 {
            break;
        }
        let Ok((len, _)) = peer.socket.recv_from(&mut buffer) else {
            break;
        };
        peer.client
            .on_message(peer.host, &buffer[..len], Instant::now());
        peer.flush();
    }
    assert_eq!(heard.len(), 3, "the Host answered the discovery: {heard:?}");

    let (name, instance, info) = answered(&heard);
    assert!(info, "an Endpoint Info Notification answers a discovery");
    let txt = txt_properties(&studio);
    assert_eq!(
        name, txt[0].1,
        "the Endpoint Name Notification is the TXT's"
    );
    assert_eq!(instance, txt[1].1, "the Product Instance Id is the TXT's");
    assert_eq!(replied, studio, "the Invitation reply named the same");
    assert_eq!(name, replied.name().as_str());
    assert_eq!(instance, replied.instance_id().as_str());
    assert_eq!(net.losses().refused, 0);
}

/// A session that is the Client of a bare Host link of the test's, once both have the
/// Session: the Host, the Client's handle, the identity the Host read from the
/// Invitation and the Client's address.
fn connected_client(
    executor: &Executor,
    s: &mut Session,
) -> (
    NetworkLink<Host>,
    MidiNetwork<Client>,
    EndpointIdentity,
    SocketAddr,
) {
    let host = NetworkLink::bind(
        executor,
        "127.0.0.1:0",
        Host::new(HostConfig::new(identity("Studio", "HOST-1"))),
    )
    .unwrap();
    let addr = host.local_addr().unwrap();
    let net = s
        .midi()
        .open_network_client(OpenClient::new(
            identity("Laptop", "CLIENT-1"),
            SocketAddr::from(([127, 0, 0, 1], addr.port())),
        ))
        .expect("binds");
    let mut events = host.events();
    let invited = block_on_within(
        async {
            while let Some(event) = events.next().await {
                if let Event::Established { remote, .. } = event {
                    return Some(remote);
                }
            }
            None
        },
        HANG_GUARD,
    )
    .expect("the Host establishes within the hang guard")
    .expect("the stream does not end");
    drop(events);
    let studio = identity("Studio", "HOST-1");
    wait_until("the session to connect", HANG_GUARD, || {
        let _ = s.update();
        net.peers().contains(&studio)
    });
    let client = SocketAddr::from(([127, 0, 0, 1], net.local_addr().unwrap().port()));
    (host, net, invited, client)
}

/// The UMP the Client's session sent its Host, once `count` are in: the session
/// updates until they come.
fn client_heard(
    s: &mut Session,
    events: &mut tutti_midi_network::NetworkEvents<'_, Host>,
    count: usize,
) -> Vec<Ump> {
    let mut heard = Vec::new();
    wait_until("the Client to answer", HANG_GUARD, || {
        let _ = s.update();
        while let Some(Some(event)) = polled(events.next()) {
            if let Event::Ump { packet, .. } = event {
                heard.push(packet);
            }
        }
        heard.len() >= count
    });
    heard
}

/// **A Client answers its Host's Endpoint Discovery as the Endpoint its Invitation
/// named**: the name and the Product Instance Id of the Notifications are the
/// Invitation's.
///
/// Spec: m2-124/6.4#15, m2-124/6.4#19
#[test]
fn a_clients_endpoint_notifications_equal_its_invitation() {
    let executor = Executor::new();
    let mut s = offline();
    let (host, _net, invited, client) = connected_client(&executor, &mut s);
    let mut events = host.events();
    host.with(|h, now| h.send(now, client, &[discovery(false)]))
        .unwrap();
    let heard = client_heard(&mut s, &mut events, 3);
    assert_eq!(heard.len(), 3);

    let (name, instance, info) = answered(&heard);
    assert!(info, "an Endpoint Info Notification answers a discovery");
    assert_eq!(
        invited,
        identity("Laptop", "CLIENT-1"),
        "the Invitation named the Client"
    );
    assert_eq!(name, invited.name().as_str());
    assert_eq!(instance, invited.instance_id().as_str());
}

/// A Stream request is the Endpoint's to answer and never reaches the input; a
/// Stream notification and a musical message do.
#[test]
fn a_stream_request_does_not_reach_the_input_and_a_notification_and_a_note_do() {
    let (mut s, net, port) = hosting(Admission::Open);
    let seen = routed_tap(&mut s);
    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let _ = s.update();

    let notification: Ump = Message::Stream(Stream::EndpointName(
        Form::Complete,
        *b"Laptop\0\0\0\0\0\0\0\0",
    ))
    .into();
    peer.send(&[discovery(false), notification, note_on(60)]);
    peer.barrier(2);
    let _ = s.update();
    blocks(&mut s, 2);
    let heard: Vec<Ump> = seen.lock().unwrap().iter().map(|(_, ump)| *ump).collect();
    // The input node orders what it hears by port, not by arrival.
    assert_eq!(heard.len(), 2, "the request is not input: {heard:?}");
    assert!(heard.contains(&notification) && heard.contains(&note_on(60)));
    drop(net);
}

/// A reply the link refuses is counted in the network's `refused` and not retried: a
/// peer that left before the reply was sent takes none of its three messages.
#[test]
fn a_reply_the_link_refuses_is_counted_refused() {
    let (mut s, net, port) = hosting(Admission::Open);
    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let _ = s.update();

    peer.send(&[discovery(false)]);
    peer.close(ByeReason::UserTerminated);
    // The Bye Reply is sent after the discovery was queued for the session, so one
    // update reads both: the Session is gone from the link when the reply is sent.
    peer.until_bye_reply();
    let _ = s.update();
    assert_eq!(net.losses().refused, 3, "Info, name and instance id");
    let _ = s.update();
    assert_eq!(net.losses().refused, 3, "not retried");
}

// --- The Device Identity the policy gives a peer's Endpoint ---

/// **A Host answers an Endpoint Discovery asking for the Device Identity with one
/// Device Identity Notification equal to the policy's, and with none under the
/// default policy.**
///
/// Spec: m2-104/7.1.3#1
#[test]
fn a_host_answers_a_discovery_with_the_policys_device_identity_or_none() {
    let (mut s, _net, port) = hosting(Admission::Open);
    let mut bare = Peer::new("Laptop", port);
    bare.join();
    let _ = s.update();
    bare.send(&[discovery(true)]);
    bare.barrier(2);
    let heard = bare.after_update(&mut s, 3);
    assert!(answered(&heard).2, "the discovery was answered: {heard:?}");
    assert_eq!(identities(&heard), [], "the default policy has none");

    s.set(s.policy::<MidiPolicy>().to(policy_of(2, "My App")))
        .unwrap();
    let mut peer = Peer::new("Phone", port);
    peer.join();
    let _ = s.update();
    peer.send(&[discovery(true)]);
    peer.barrier(2);
    let heard = peer.after_update(&mut s, 3);
    assert_eq!(identities(&heard), [device_identity(2)]);
}

/// **A Client answers its Host's Discovery with the policy's Device Identity, and
/// with none under the default policy.**
///
/// Spec: m2-104/7.1.3#1
#[test]
fn a_client_answers_a_discovery_with_the_policys_device_identity_or_none() {
    let executor = Executor::new();
    let mut s = offline();
    let (host, _net, _, client) = connected_client(&executor, &mut s);
    let mut events = host.events();
    host.with(|h, now| h.send(now, client, &[discovery(true)]))
        .unwrap();
    let heard = client_heard(&mut s, &mut events, 3);
    assert_eq!(heard.len(), 3, "Info, name and Product Instance Id");
    assert_eq!(identities(&heard), [], "the default policy has none");

    s.set(s.policy::<MidiPolicy>().to(policy_of(2, "My App")))
        .unwrap();
    let told = client_heard(&mut s, &mut events, 1);
    assert_eq!(
        identities(&told),
        [device_identity(2)],
        "the change is told"
    );
    host.with(|h, now| h.send(now, client, &[discovery(true)]))
        .unwrap();
    let heard = client_heard(&mut s, &mut events, 4);
    assert_eq!(identities(&heard), [device_identity(2)]);
}

/// **A policy set while a peer is established sends it one Device Identity
/// Notification in the next update; the same value again sends none; a later peer
/// reads it from its Discovery.**
///
/// Spec: m2-104/7.1.3#1
#[test]
fn a_policy_set_with_an_established_peer_is_told_once_and_a_later_peer_asks() {
    let (mut s, _net, port) = hosting(Admission::Open);
    let mut first = Peer::new("Laptop", port);
    first.join();
    let _ = s.update();
    assert_eq!(identities(&first.after_update(&mut s, 2)), []);

    s.set(s.policy::<MidiPolicy>().to(policy_of(2, "My App")))
        .unwrap();
    let told = first.after_update(&mut s, 3);
    assert_eq!(identities(&told), [device_identity(2)]);

    s.set(s.policy::<MidiPolicy>().to(policy_of(2, "My App")))
        .unwrap();
    assert_eq!(
        identities(&first.after_update(&mut s, 4)),
        [],
        "the same value is no change"
    );

    let mut later = Peer::new("Phone", port);
    later.join();
    let _ = s.update();
    later.send(&[discovery(true)]);
    later.barrier(2);
    assert_eq!(
        identities(&later.after_update(&mut s, 3)),
        [device_identity(2)]
    );
}

/// **The policy's name and Product Instance Id stay the hardware's: the network
/// Endpoint's Name and Product Instance Id Notifications are the Invitation's and
/// the TXT record's**, while the Device Identity is the policy's.
///
/// Spec: m2-124/4.4#4, m2-124/6.5#6
#[test]
fn a_policys_name_and_instance_do_not_reach_the_networks_endpoint() {
    let studio = identity("Studio", "HOST-1");
    let (mut s, _net, port) = hosting(Admission::Open);
    let mut policy = policy_of(2, "Rack");
    policy.identity.as_mut().unwrap().instance = Some(ProductInstanceId::new("RACK-9").unwrap());
    s.set(s.policy::<MidiPolicy>().to(policy)).unwrap();
    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let _ = s.update();
    peer.send(&[discovery(true)]);
    peer.barrier(2);
    let heard = peer.after_update(&mut s, 3);
    let (name, instance, _) = answered(&heard);
    let txt = txt_properties(&studio);
    assert_eq!(name, txt[0].1);
    assert_eq!(instance, txt[1].1);
    assert_eq!(identities(&heard), [device_identity(2)]);
}

/// **After the identity is withdrawn the next Discovery carries no Device Identity
/// and the active Stream Configuration is the one it was; only a peer that was told
/// the identity is named, once.** A peer never told, and one that left, are not.
///
/// Spec: m2-104/7.1.3#1, m2-104/7.1.6.3#1
#[test]
fn a_withdrawn_identity_leaves_the_configuration_and_names_each_told_peer_once() {
    let (mut s, net, port) = hosting(Admission::Open);
    s.set(s.policy::<MidiPolicy>().to(policy_of(2, "My App")))
        .unwrap();
    let mut told = Peer::new("Laptop", port);
    let mut unasked = Peer::new("Phone", port);
    let mut gone = Peer::new("Tablet", port);
    told.join();
    unasked.join();
    gone.join();
    let _ = s.update();

    let request: Ump = Message::Stream(Stream::StreamConfigurationRequest(StreamConfig {
        protocol: Protocol::Midi2,
        rx_jr: false,
        tx_jr: false,
    }))
    .into();
    told.send(&[request, discovery_of(true, true)]);
    told.barrier(2);
    let before = told.after_update(&mut s, 3);
    assert_eq!(identities(&before), [device_identity(2)]);
    let hosted = answered(&before);
    let [granted, reported] = configurations(&before)[..] else {
        panic!("the request's Notification and the Discovery's: {before:?}");
    };
    assert_eq!(granted, reported);

    gone.send(&[discovery(true)]);
    gone.barrier(2);
    assert_eq!(identities(&gone.after_update(&mut s, 3)).len(), 1);
    gone.close(ByeReason::UserTerminated);
    let tablet = identity("Tablet", "Tablet");
    wait_until("the Tablet's Session to end", HANG_GUARD, || {
        let _ = s.update();
        !net.peers().contains(&tablet)
    });

    s.set(s.policy::<MidiPolicy>().to(MidiPolicy::default()))
        .unwrap();
    assert_eq!(
        withdrawn(s.update()),
        [identity("Laptop", "Laptop")],
        "only the peer that was told"
    );
    assert_eq!(withdrawn(s.update()), [], "once");

    told.send(&[discovery_of(true, true)]);
    told.barrier(4);
    let after = told.after_update(&mut s, 5);
    assert_eq!(identities(&after), []);
    assert_eq!(configurations(&after), [granted], "the configuration held");
    assert_eq!(
        answered(&after),
        hosted,
        "the rebuilt Endpoint is still the host's, not the peer's"
    );
    drop(unasked);
}

/// **An identity the link refuses is counted refused and tells the peer nothing**:
/// a peer whose Session ended while the policy changed takes none, and nothing is
/// withdrawn from it later.
///
/// Spec: m2-104/7.1.3#1
#[test]
fn an_identity_the_link_refuses_is_counted_refused() {
    let (mut s, net, port) = hosting(Admission::Open);
    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let _ = s.update();

    s.set(s.policy::<MidiPolicy>().to(policy_of(2, "My App")))
        .unwrap();
    peer.close(ByeReason::UserTerminated);
    // The link has the Bye before the session reads its Session as standing.
    peer.until_bye_reply();
    let events = s.update();
    assert_eq!(
        net.losses().refused,
        1,
        "the one Device Identity Notification"
    );
    s.set(s.policy::<MidiPolicy>().to(MidiPolicy::default()))
        .unwrap();
    assert_eq!(withdrawn(events), []);
    assert_eq!(withdrawn(s.update()), []);
}

/// **One `set` of the policy reaches the OS layer (a fake) and a Host as the same
/// Device Identity.**
///
/// Spec: m2-104/7.1.3#1
#[cfg(feature = "midi-hardware")]
#[test]
fn one_set_reaches_the_hardware_and_a_host_as_the_same_device_identity() {
    use crate::midi_policy::{Clock, ask_everything, streams, wired};

    let (s, fake, _ports) = wired(0);
    let (mut s, _net, port) = host_on(s, Admission::Open);
    s.set(s.policy::<MidiPolicy>().to(policy_of(2, "My App")))
        .unwrap();
    let mut clock = Clock::new();
    let _ = clock.run(&mut s, &fake, 5);
    let on_device: Vec<DeviceIdentity> = streams(&clock.say(&mut s, &fake, ask_everything()))
        .into_iter()
        .filter_map(|stream| match stream {
            Stream::DeviceIdentity(device) => Some(device),
            _ => None,
        })
        .collect();

    let mut peer = Peer::new("Laptop", port);
    peer.join();
    let _ = s.update();
    peer.send(&[discovery(true)]);
    peer.barrier(2);
    let on_network = identities(&peer.after_update(&mut s, 3));
    assert_eq!(on_device, [device_identity(2)]);
    assert_eq!(on_network, on_device);
}
