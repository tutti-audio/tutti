//! Property Exchange with a MIDI-CI peer as futures (M2-103): a Get and a Set
//! of a Resource the peer's ResourceList names, each driven over the fake OS by a
//! peer that serves a store, refuses or stays silent, with the session's clock set
//! by the test.

use std::future::Future;
use std::num::NonZeroU32;
use std::time::Duration;

use tutti_platform::Instant;

use tutti_midi_ci::{BodyLimit, BufferLimit, PeCiMessage, PeMessageKind};
use tutti_midi_ci::{
    CallError, CanSet, CiCategories, CiDeviceId, CiHeader, CiMessage, CustomResource, Decoded,
    DeviceBody, JsonPointer, MaxSysexSize, MediaType, PE_TIMEOUT, PartialUpdate, PartialValue,
    PeCapabilities, PeData, PeEncoding, PeExternalSync, PeHeader, PeJson, PeLocalOn, PePage,
    PeReassemblyLimits, PeResource, PeState, PeStateEntry, PeStatus, PeSubscription, PeText,
    ReplyData, RequestRefused, ResourceEntry, ResourceId, ResourceResponder, ResourceStore,
    ResourceTarget, ResponderAction, ResponderSettings, SimultaneousRequests, StandardResource,
    StateId, StreamLimit,
};
use tutti_midi_device::{EndpointId, PortDirection};
use tutti_midi_hardware::test_support::FakeCounters;
use tutti_session::Peer as _;
use tutti_session::{
    ListedResource, MidiInput, PeFailure, PeerError, PeerEvent, PeerResourceId, Presence,
    Resource as _, ResourceFact, Session, SessionEvent, Subscription, SubscriptionCause,
};
use tutti_ump::{
    CiVersion, ControlValue, DeviceIdentity, ManufacturerId, MidiChannel, MidiGroup,
    Sysex8StreamCount, U7, Ump,
};

use crate::common::{blocks, play};
use crate::midi::{connect, hot_plug_session_ci, plug, polled, update_at};

const RAW: u64 = 9;

/// What the fake peer was asked, in the order it arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Get(String),
    Set(String),
    Subscribe(String),
    Unsubscribe,
}

/// How the fake peer answers a Get or a Set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reply {
    /// As the Responder of its store does.
    Serve,
    /// Nothing.
    Silent,
}

/// A MIDI-CI peer that declares Property Exchange and serves a store of one
/// Resource, LocalOn, off, and one declared with no data, DeviceInfo.
struct PePeer {
    device: tutti_midi_device::Endpoint,
    assembler: tutti_ump::SysexAssembler<Box<[u8]>>,
    muid: tutti_midi_ci::Muid,
    responder: ResourceResponder,
    store: ResourceStore,
    reply: Reply,
    asked: Vec<Asked>,
    /// The encoding of each Get, Set and Subscription start, in the order it arrived.
    encoded: Vec<PeEncoding>,
}

impl PePeer {
    fn new(store: ResourceStore, requests: u8) -> Self {
        use tutti_midi_device::{Capabilities, Endpoint, FunctionBlock, Supports};
        use tutti_ump::{BlockDirection, FirstGroup, FunctionBlockId, GroupSpan, SysexAssembler};
        let block = FunctionBlock::builder(
            FunctionBlockId::new(0).unwrap(),
            BlockDirection::Bidirectional,
            FirstGroup::new(0).unwrap(),
            GroupSpan::new(1).unwrap(),
        )
        .midi_ci(CiVersion::of(2), Sysex8StreamCount::new(0))
        .name(tutti_ump::BlockName::new("Main").unwrap())
        .build()
        .unwrap();
        let muid = tutti_midi_ci::Muid::of(0x0012_3457);
        Self {
            device: Endpoint::new(Supports::of(Capabilities {
                midi1: true,
                midi2: true,
                ..Capabilities::default()
            }))
            .block(block),
            assembler: SysexAssembler::boxed(1024, 1, 16),
            muid,
            responder: ResourceResponder::new(
                muid,
                ResponderSettings {
                    capabilities: PeCapabilities::new(SimultaneousRequests::of(requests)),
                    reassembly: PeReassemblyLimits {
                        streams: StreamLimit::of(8),
                        bytes: BufferLimit::of(1 << 16),
                    },
                    body_limit: BodyLimit::of(1 << 16),
                },
            ),
            store,
            reply: Reply::Serve,
            asked: Vec::new(),
            encoded: Vec::new(),
        }
    }

    /// What the session sent the peer, answered as the peer would.
    /// Sends what the Responder made of an update the test asked for.
    fn send(&self, fake: &FakeCounters, actions: Vec<ResponderAction>, now: Instant) {
        for action in actions {
            if let ResponderAction::Send(message) = action {
                for ump in message.packets(MidiGroup::FIRST).unwrap() {
                    assert!(fake.send_input(EndpointId::from_raw(RAW), ump, now));
                }
            }
        }
    }

    fn answer(&mut self, fake: &FakeCounters, now: Instant) {
        use tutti_ump::SysexStep;
        let mut answers: Vec<Ump> = Vec::new();
        for ump in fake.take_sent(EndpointId::from_raw(RAW)) {
            if let Ok(message @ tutti_ump::Message::Stream(_)) = ump.decode() {
                let _ = self.device.reply(message, &mut answers);
                continue;
            }
            self.assembler.begin_block();
            let SysexStep::Complete(done) = self.assembler.push(ump) else {
                continue;
            };
            let decoded = CiMessage::decode(self.assembler.message(done).payload().bytes());
            if let Decoded::Message(CiMessage::Discovery { source, .. }) = &decoded {
                self.responder.accept(*source, MaxSysexSize::of(512));
                let data = ReplyData::new(DeviceBody::new(
                    DeviceIdentity {
                        manufacturer: ManufacturerId::of(0x41),
                        family: [U7::of(1); 2],
                        model: [U7::of(2); 2],
                        revision: tutti_ump::SoftwareRevision::from([U7::of(3); 4]),
                    },
                    CiCategories::PROPERTY_EXCHANGE,
                    MaxSysexSize::of(1024),
                ));
                answers.extend(
                    CiMessage::DiscoveryReply {
                        device_id: CiDeviceId::FunctionBlock,
                        source: self.muid,
                        to: *source,
                        data,
                    }
                    .packets(MidiGroup::FIRST)
                    .unwrap(),
                );
                continue;
            }
            if let Decoded::Message(CiMessage::PropertyExchange {
                message: PeCiMessage::Chunk { kind, chunk },
                ..
            }) = &decoded
                && *kind == PeMessageKind::SUBSCRIPTION_INQUIRY
                && !chunk.header().is_empty()
                && let Ok(PeHeader::Subscription(subscription)) = PeHeader::try_from(chunk.header())
            {
                match subscription {
                    PeSubscription::Start(request) => {
                        self.encoded
                            .push(request.mutual_encoding.unwrap_or(PeEncoding::Ascii));
                        self.asked
                            .push(Asked::Subscribe(request.resource.as_str().to_owned()));
                    }
                    PeSubscription::End { .. } => self.asked.push(Asked::Unsubscribe),
                    _ => {}
                }
            }
            if let Decoded::Message(CiMessage::PropertyExchange {
                message: PeCiMessage::Chunk { kind, chunk },
                ..
            }) = &decoded
                && !chunk.header().is_empty()
                && let Ok(PeHeader::Request(request)) = PeHeader::try_from(chunk.header())
            {
                let name = request.resource.as_str().to_owned();
                // The ResourceList is the session's own, not the app's.
                if name != "ResourceList" {
                    self.encoded
                        .push(request.mutual_encoding.unwrap_or(PeEncoding::Ascii));
                    if *kind == PeMessageKind::GET_INQUIRY {
                        self.asked.push(Asked::Get(name));
                    } else if *kind == PeMessageKind::SET_INQUIRY {
                        self.asked.push(Asked::Set(name));
                    }
                    if self.reply == Reply::Silent {
                        continue;
                    }
                }
            }
            for action in self.responder.on_message(&mut self.store, &decoded, now) {
                if let ResponderAction::Send(message) = action {
                    answers.extend(message.packets(MidiGroup::FIRST).unwrap());
                }
            }
        }
        for ump in answers {
            assert!(fake.send_input(EndpointId::from_raw(RAW), ump, now));
        }
    }
}

fn store() -> ResourceStore {
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::standard(StandardResource::LocalOn)
            .build()
            .unwrap(),
    );
    store.declare(
        ResourceEntry::standard(StandardResource::DeviceInfo)
            .build()
            .unwrap(),
    );
    store
        .put(None, PeData::LocalOn(PeLocalOn(false)))
        .expect("declared");
    store
}

/// A session over a fake OS with one Property Exchange peer on the input
/// `"wire"` whose ResourceList has arrived, and the session's clock.
struct Wire {
    s: Session,
    fake: FakeCounters,
    /// The port's handle, which keeps it open until it is taken.
    port: Option<MidiInput>,
    peer: PePeer,
    /// The session's time: never behind the real clock the link's task reads, so
    /// a wait the task began runs out when the test steps past its length.
    at: Instant,
    /// What the updates noticed of resources, in order.
    changed: Vec<(PeerResourceId, ResourceFact)>,
}

impl Wire {
    /// The port, while its handle is held.
    fn port(&self) -> &MidiInput {
        self.port.as_ref().expect("the port is held")
    }

    fn new(store: ResourceStore) -> Self {
        Self::taking(store, 4)
    }

    /// A peer that takes `requests` requests at once.
    fn taking(store: ResourceStore, requests: u8) -> Self {
        let (mut s, fake) = hot_plug_session_ci(DeviceIdentity {
            manufacturer: ManufacturerId::NON_COMMERCIAL,
            family: [U7::of(1); 2],
            model: [U7::of(2); 2],
            revision: tutti_ump::SoftwareRevision::from([U7::of(3); 4]),
        });
        plug(&fake, RAW, "Wire", PortDirection::Duplex);
        let _ = s.update();
        let port = connect(&mut s, &["wire"]).remove(0);
        play(&s);
        let mut wire = Self {
            s,
            fake,
            port: Some(port),
            peer: PePeer::new(store, requests),
            at: Instant::now(),
            changed: Vec::new(),
        };
        wire.run(120);
        wire
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms {
            self.step(1);
        }
    }

    fn step(&mut self, by: u64) {
        let now = self.at.max(Instant::now()) + Duration::from_millis(by);
        self.at = now;
        for event in update_at(&mut self.s, now) {
            if let SessionEvent::Peer(PeerEvent::ResourceChanged { id, fact }) = event {
                self.changed.push((id, fact));
            }
        }
        self.peer.answer(&self.fake, now);
        blocks(&mut self.s, 1);
    }

    /// What `request` resolved to, or `None` while it is pending: polled without
    /// an update.
    fn result<F: Future + Unpin>(&mut self, request: &mut F) -> Option<F::Output> {
        polled(request)
    }

    /// The Resource the peer's ResourceList names `resource`, as the port's info
    /// reads now.
    fn listed(&self, resource: impl Into<PeResource>) -> ListedResource {
        let resource = resource.into();
        let info = self.port().info();
        let [listed] = info.peers() else {
            panic!("one peer: {:?}", info.peers());
        };
        let peer = listed.resources().expect("the peer lists Resources");
        peer.listed()
            .find(|listed| *listed.resource() == resource)
            .unwrap_or_else(|| panic!("{resource:?} is listed"))
    }
}

fn on(value: bool) -> PeData {
    PeData::LocalOn(PeLocalOn(value))
}

/// M2-103 section 14: the peer's ResourceList is what the input's info lists, one
/// handle for each entry, in the order the peer gave them.
#[test]
fn the_info_lists_the_resources_of_the_peers_resource_list() {
    let wire = Wire::new(store());
    let info = wire.port().info();
    let [listed] = info.peers() else {
        panic!("one peer: {:?}", info.peers());
    };
    let peer = listed.resources().expect("the peer lists Resources");
    let listed: Vec<_> = peer.listed().map(|l| l.resource().clone()).collect();
    assert_eq!(
        listed,
        [StandardResource::LocalOn, StandardResource::DeviceInfo]
    );
}

/// M2-103 section 8: a Get resolves the Property Data the peer replied with, and the
/// peer was asked once, by the Resource's name.
#[test]
fn a_fetch_lands_the_peers_property_data() {
    let mut wire = Wire::new(store());
    let mut request = wire.listed(StandardResource::LocalOn).fetch();
    wire.run(60);
    assert_eq!(wire.result(&mut request), Some(Ok(on(false))));
    assert_eq!(wire.peer.asked, [Asked::Get("LocalOn".to_owned())]);
}

/// M2-103 section 10: a Set resolves the status of the reply, 200, and the peer
/// holds the data afterward.
#[test]
fn a_write_lands_status_200_and_the_peer_holds_the_data() {
    let mut wire = Wire::new(store());
    let mut request = wire.listed(StandardResource::LocalOn).write(on(true));
    wire.run(60);
    let Some(Ok(status)) = wire.result(&mut request) else {
        panic!("a status");
    };
    assert_eq!(status.code(), 200);
    assert_eq!(wire.peer.asked, [Asked::Set("LocalOn".to_owned())]);
    let target = ResourceTarget::try_from(StandardResource::LocalOn).unwrap();
    assert_eq!(wire.peer.store.get(&target), Some(&on(true)));
}

/// M2-103 section 7.4.1: a Resource the peer lists with no data replies 404, which
/// resolves as the peer's status with its header, and is not a NAK.
#[test]
fn a_fetch_the_peer_answers_404_is_a_status_not_a_nak() {
    let mut wire = Wire::new(store());
    let mut request = wire.listed(StandardResource::DeviceInfo).fetch();
    wire.run(60);
    let Some(Err(PeerError::Refused(PeFailure::Status(status, header)))) =
        wire.result(&mut request)
    else {
        panic!("a status");
    };
    assert_eq!(status.code(), 404);
    assert_eq!(status, PeStatus::NotFound);
    assert_eq!(header.status, PeStatus::NotFound);
}

/// M2-103 section 12.2: a Get no one answers resolves `TimedOut`. The time it
/// takes is pinned with constructed instants in `tutti-midi-ci`'s Property
/// Exchange initiator tests: here the session's MIDI-CI task also steps, on the
/// real clock, so a request's deadline may start on either clock and only the
/// outcome is asserted.
/// The bound is a count of steps, and guards a request that never resolves.
#[test]
fn a_fetch_nothing_answers_resolves_timed_out() {
    let mut wire = Wire::new(store());
    wire.peer.reply = Reply::Silent;
    let mut request = wire.listed(StandardResource::LocalOn).fetch();
    wire.run(5);
    wire.step(PE_TIMEOUT.as_millis() as u64);
    let ended = (0..2000).find_map(|_| {
        let out = wire.result(&mut request);
        if out.is_none() {
            wire.step(1);
        }
        out
    });
    assert_eq!(ended, Some(Err(PeerError::TimedOut)));
}

/// A peer that leaves before it answers ends the call as `Disconnected`.
#[test]
fn a_fetch_whose_peer_leaves_before_it_answers_is_disconnected() {
    let mut wire = Wire::new(store());
    wire.peer.reply = Reply::Silent;
    let mut request = wire.listed(StandardResource::LocalOn).fetch();
    wire.run(5);
    let muid = wire.peer.muid;
    for ump in (CiMessage::InvalidateMuid {
        header: CiHeader::new(muid),
        target: muid,
    })
    .packets(MidiGroup::FIRST)
    .unwrap()
    {
        let now = wire.now();
        assert!(wire.fake.send_input(EndpointId::from_raw(RAW), ump, now));
    }
    wire.run(5);
    assert_eq!(
        wire.result(&mut request),
        Some(Err(PeerError::Disconnected))
    );
}

/// An identical Get is not sent again: both requests resolve with its answer.
#[test]
fn an_identical_repeated_fetch_shares_the_answer_and_is_sent_once() {
    let mut wire = Wire::new(store());
    let res = wire.listed(StandardResource::LocalOn);
    let mut first = res.fetch();
    let mut second = res.fetch();
    wire.run(60);
    assert_eq!(wire.peer.asked, [Asked::Get("LocalOn".to_owned())]);
    assert_eq!(wire.result(&mut first), Some(Ok(on(false))));
    assert_eq!(wire.result(&mut second), Some(Ok(on(false))));
}

/// A Set asked while a Get of the same Resource is out waits behind it: the peer is
/// asked the Get and then the Set, in that order, and a Get after the Set reads
/// what it wrote.
#[test]
fn a_write_behind_a_fetch_is_sent_after_it_and_a_later_fetch_reads_it() {
    let mut wire = Wire::new(store());
    let res = wire.listed(StandardResource::LocalOn);
    let mut get = res.fetch();
    let mut set = res.write(on(true));
    let mut again = res.fetch();
    wire.run(120);
    assert_eq!(
        wire.peer.asked,
        [
            Asked::Get("LocalOn".to_owned()),
            Asked::Set("LocalOn".to_owned()),
            Asked::Get("LocalOn".to_owned())
        ]
    );
    assert_eq!(wire.result(&mut get), Some(Ok(on(false))));
    assert!(matches!(wire.result(&mut set), Some(Ok(_))));
    assert_eq!(wire.result(&mut again), Some(Ok(on(true))));
}

/// Data of another Resource is not a Set of this one: the future is resolved at
/// the call and nothing is sent.
#[test]
fn a_write_of_another_resources_data_ends_at_the_call_and_sends_nothing() {
    let mut wire = Wire::new(store());
    let mut request = wire.listed(StandardResource::DeviceInfo).write(on(true));
    let Some(Err(PeerError::Refused(PeFailure::NotSent(CallError::Refused(refused))))) =
        wire.result(&mut request)
    else {
        panic!("not sent");
    };
    wire.run(30);
    assert!(
        matches!(refused, RequestRefused::DataOfAnotherResource { .. }),
        "{refused:?}"
    );
    assert!(wire.peer.asked.is_empty());
}

/// A request of a port that is lost fails at the call: its future is resolved as
/// `Disconnected` before any update.
#[test]
fn a_request_on_a_lost_port_fails_at_the_call() {
    let mut wire = Wire::new(store());
    let res = wire.listed(StandardResource::LocalOn);
    wire.fake.unplug(EndpointId::from_raw(RAW));
    wire.run(2);
    let mut get = res.fetch();
    let mut set = res.write(on(true));
    assert_eq!(wire.result(&mut get), Some(Err(PeerError::Disconnected)));
    assert_eq!(wire.result(&mut set), Some(Err(PeerError::Disconnected)));
}

/// A request pending when the port's last handle is dropped ends as `Released`, and one made
/// after it ends at the call.
#[test]
fn a_request_pending_when_the_port_is_released_ends_released() {
    let mut wire = Wire::new(store());
    wire.peer.reply = Reply::Silent;
    let res = wire.listed(StandardResource::LocalOn);
    let mut pending = res.fetch();
    wire.run(5);
    drop(wire.port.take());
    wire.run(3);
    assert_eq!(wire.result(&mut pending), Some(Err(PeerError::Released)));
    let mut late = res.fetch();
    assert_eq!(
        wire.result(&mut late),
        Some(Err(PeerError::Released)),
        "ended at the call"
    );
}

/// A session that ends with a call pending resolves it to `Disconnected`, and a
/// handle that outlives the session ends what it asks at the call.
#[test]
fn a_session_dropped_with_a_call_pending_resolves_disconnected() {
    let mut wire = Wire::new(store());
    wire.peer.reply = Reply::Silent;
    let res = wire.listed(StandardResource::LocalOn);
    let mut pending = res.fetch();
    wire.run(5);
    let mut queued = res.write(on(true));
    drop(wire);
    assert_eq!(polled(&mut pending), Some(Err(PeerError::Disconnected)));
    assert_eq!(polled(&mut queued), Some(Err(PeerError::Disconnected)));
    assert_eq!(polled(&mut res.fetch()), Some(Err(PeerError::Disconnected)));
}

/// M2-103 section 8.5: a Resource whose entries are named by a `resId` is not
/// fetched without one: the request ends at the call as not sent, and the peer hears
/// nothing.
#[test]
fn a_fetch_of_a_resource_that_needs_a_res_id_is_not_sent() {
    let mut states = ResourceStore::new();
    states.declare(
        ResourceEntry::standard(StandardResource::State)
            .build()
            .unwrap(),
    );
    let mut wire = Wire::new(states);
    let mut request = wire.listed(StandardResource::State).fetch();
    let Some(Err(PeerError::Refused(PeFailure::NotSent(CallError::Refused(refused))))) =
        wire.result(&mut request)
    else {
        panic!("not sent");
    };
    wire.run(30);
    assert!(
        matches!(refused, RequestRefused::ResIdRequired(_)),
        "{refused:?}"
    );
    assert!(wire.peer.asked.is_empty());
}

/// A second store Resource with data, for the tests of two Resources.
fn synced() -> ResourceStore {
    let mut store = store();
    store.declare(
        ResourceEntry::standard(StandardResource::ExternalSync)
            .build()
            .unwrap(),
    );
    store
        .put(None, PeData::ExternalSync(PeExternalSync(true)))
        .expect("declared");
    store
}

/// M2-103 section 3.1: past the requests the peer's Capabilities say it takes at
/// once, a call waits for room instead of failing: with a peer that takes one,
/// two Gets of two Resources are both answered, and reach the wire one after the
/// other in the order asked.
#[test]
fn calls_past_the_peers_simultaneous_requests_wait_for_room_and_all_land() {
    let mut wire = Wire::taking(synced(), 1);
    let mut first = wire.listed(StandardResource::LocalOn).fetch();
    let mut second = wire.listed(StandardResource::ExternalSync).fetch();
    let mut third = wire.listed(StandardResource::LocalOn).write(on(true));
    wire.run(200);
    assert_eq!(
        wire.peer.asked,
        [
            Asked::Get("LocalOn".to_owned()),
            Asked::Get("ExternalSync".to_owned()),
            Asked::Set("LocalOn".to_owned())
        ]
    );
    assert_eq!(wire.result(&mut first), Some(Ok(on(false))));
    assert_eq!(
        wire.result(&mut second),
        Some(Ok(PeData::ExternalSync(PeExternalSync(true))))
    );
    assert!(matches!(wire.result(&mut third), Some(Ok(_))));
}

/// M2-103 section 14.2: a Set of a Resource the peer's entry says is read only is
/// refused by the Initiator before anything is sent, and resolves as not sent with
/// the rule it broke.
#[test]
fn a_write_of_a_read_only_resource_is_not_sent_with_the_rule_it_broke() {
    let table_6 = tutti_midi_ci::PeJson::try_from(
        br#"{"version":"1.0","manufacturerId":[125,0,0],"manufacturer":"Educational Use",
        "familyId":[0,0],"family":"Test Range","modelId":[48,0],"model":"Workbench",
        "versionId":[0,0,1,0]}"#
            .as_slice(),
    )
    .expect("json");
    let info = PeData::decode(StandardResource::DeviceInfo, &table_6).expect("DeviceInfo");
    let mut wire = Wire::new(store());
    let mut request = wire.listed(StandardResource::DeviceInfo).write(info);
    wire.run(30);
    let Some(Err(PeerError::Refused(PeFailure::NotSent(CallError::Refused(refused))))) =
        wire.result(&mut request)
    else {
        panic!("not sent");
    };
    assert!(
        matches!(refused, RequestRefused::CannotSet { .. }),
        "{refused:?}"
    );
    assert!(wire.peer.asked.is_empty());
}

/// An identical Set joins the Set in flight: one is sent and both resolve.
#[test]
fn an_identical_repeated_write_shares_the_answer_and_is_sent_once() {
    let mut wire = Wire::new(store());
    let res = wire.listed(StandardResource::LocalOn);
    let mut first = res.write(on(true));
    let mut second = res.write(on(true));
    wire.run(60);
    assert_eq!(wire.peer.asked, [Asked::Set("LocalOn".to_owned())]);
    assert!(matches!(wire.result(&mut first), Some(Ok(_))));
    assert!(matches!(wire.result(&mut second), Some(Ok(_))));
}

/// A Get identical to one that waits behind a Set joins the waiting one: the
/// peer is asked the Set and the Get once each, and both Gets read what the Set
/// wrote.
#[test]
fn a_fetch_joins_an_identical_fetch_still_waiting_behind_a_write() {
    let mut wire = Wire::new(store());
    let res = wire.listed(StandardResource::LocalOn);
    let mut set = res.write(on(true));
    let mut first = res.fetch();
    let mut second = res.fetch();
    wire.run(100);
    assert_eq!(
        wire.peer.asked,
        [
            Asked::Set("LocalOn".to_owned()),
            Asked::Get("LocalOn".to_owned())
        ]
    );
    assert!(matches!(wire.result(&mut set), Some(Ok(_))));
    assert_eq!(wire.result(&mut first), Some(Ok(on(true))));
    assert_eq!(wire.result(&mut second), Some(Ok(on(true))));
}

/// A call pending when the device goes ends as `Disconnected`, and the port takes
/// calls again once the device returns and its peer is found.
#[test]
fn a_call_pending_across_a_replug_ends_and_the_returned_port_takes_new_ones() {
    let mut wire = Wire::new(store());
    wire.peer.reply = Reply::Silent;
    let mut pending = wire.listed(StandardResource::LocalOn).fetch();
    wire.run(5);
    wire.fake.unplug(EndpointId::from_raw(RAW));
    wire.run(3);
    assert_eq!(
        wire.result(&mut pending),
        Some(Err(PeerError::Disconnected))
    );
    plug(&wire.fake, RAW, "Wire", PortDirection::Duplex);
    wire.peer.reply = Reply::Serve;
    wire.run(200);
    let mut again = wire.listed(StandardResource::LocalOn).fetch();
    wire.run(60);
    assert_eq!(wire.result(&mut again), Some(Ok(on(false))));
}

impl Wire {
    /// Awaits `request` while a thread plays the device and nothing updates the
    /// session: the answer reaches the future from the session's MIDI-CI task.
    /// The bound only guards a hang.
    fn awaited<F: Future>(&mut self, request: F) -> F::Output {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let (fake, now) = (self.fake.clone(), self.now());
        let mut peer = std::mem::replace(&mut self.peer, PePeer::new(store(), 1));
        let stop = Arc::new(AtomicBool::new(false));
        let executor = tutti_platform::Executor::new();
        let device = {
            let stop = Arc::clone(&stop);
            executor
                .spawn_dedicated("device", None, async move {
                    while !stop.load(Ordering::Relaxed) {
                        peer.answer(&fake, now);
                        std::thread::yield_now();
                    }
                    peer
                })
                .expect("a thread")
        };
        let out = tutti_fixtures::block_on_within(request, Duration::from_secs(120));
        stop.store(true, Ordering::Relaxed);
        self.peer = tutti_platform::join(device).expect("the device ended");
        out.expect("the request resolved with no update")
    }
}

/// **A future resolves when the device answers, with no update**: the session's
/// MIDI-CI task reads the answer and wakes the Get.
#[test]
fn a_fetch_resolves_when_the_device_answers_with_no_update() {
    let mut wire = Wire::new(store());
    let fetch = wire.listed(StandardResource::LocalOn).fetch();
    assert_eq!(wire.awaited(fetch), Ok(on(false)));
}

/// As a Get, a Set resolves with no update.
#[test]
fn a_write_resolves_when_the_device_answers_with_no_update() {
    let mut wire = Wire::new(store());
    let write = wire.listed(StandardResource::LocalOn).write(on(true));
    assert_eq!(wire.awaited(write).map(|status| status.code()), Ok(200));
}

/// As a Get, a Subscription resolves to its lease with no update.
#[test]
fn a_subscribe_resolves_when_the_device_answers_with_no_update() {
    let mut wire = Wire::new(subscribable());
    let subscribe = wire.listed(StandardResource::LocalOn).subscribe();
    let lease = wire.awaited(subscribe).expect("a lease");
    assert_eq!(lease.presence(), Presence::Live);
}

/// A Subscription that waits for room in a peer that takes one request, and one
/// still in the port's queue, resolve to `Disconnected` when the device goes
/// away, and never hang.
#[test]
fn a_subscribe_whose_device_goes_away_resolves_to_disconnected() {
    let mut wire = Wire::taking(subscribable(), 1);
    wire.peer.reply = Reply::Silent;
    let _get = wire.listed(StandardResource::DeviceInfo).fetch();
    wire.run(10);
    let mut waiting = wire.listed(StandardResource::LocalOn).subscribe();
    wire.run(10);
    assert!(wire.result(&mut waiting).is_none(), "waits for room");
    let mut queued = wire.listed(StandardResource::LocalOn).subscribe();
    wire.fake.unplug(EndpointId::from_raw(RAW));
    wire.run(3);
    assert!(matches!(
        wire.result(&mut waiting),
        Some(Err(PeerError::Disconnected))
    ));
    assert!(matches!(
        wire.result(&mut queued),
        Some(Err(PeerError::Disconnected))
    ));
}

/// A Set whose device goes away before the peer answers resolves to
/// `Disconnected`, and never hangs.
#[test]
fn a_write_whose_device_goes_away_resolves_to_disconnected() {
    let mut wire = Wire::new(store());
    wire.peer.reply = Reply::Silent;
    let mut write = wire.listed(StandardResource::LocalOn).write(on(true));
    wire.run(5);
    wire.fake.unplug(EndpointId::from_raw(RAW));
    wire.run(3);
    assert_eq!(wire.result(&mut write), Some(Err(PeerError::Disconnected)));
}

// --- Subscriptions (M2-103 section 11) ---

fn device_info(model: &str) -> PeData {
    let json = format!(
        r#"{{"version":"1.0","manufacturerId":[125,0,0],"manufacturer":"Educational Use",
        "familyId":[0,0],"family":"Test Range","modelId":[48,0],"model":"{model}",
        "versionId":[0,0,1,0]}}"#
    );
    let json = PeJson::try_from(json.as_bytes()).expect("json");
    PeData::decode(StandardResource::DeviceInfo, &json).expect("DeviceInfo")
}

/// A store whose LocalOn (on) and DeviceInfo ("Workbench") can be subscribed to.
fn subscribable() -> ResourceStore {
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::standard(StandardResource::LocalOn)
            .can_subscribe(true)
            .build()
            .unwrap(),
    );
    store.declare(
        ResourceEntry::standard(StandardResource::DeviceInfo)
            .can_subscribe(true)
            .build()
            .unwrap(),
    );
    store.put(None, on(true)).expect("declared");
    store.put(None, device_info("Workbench")).expect("declared");
    store
}

impl Wire {
    fn now(&self) -> Instant {
        self.at
    }

    /// What the live Subscriptions hold of `resource`, as the port's info reads now.
    fn held(&self, resource: impl Into<PeResource>) -> Option<PeData> {
        let info = self.port().info();
        let listed = self.listed(resource);
        info.peers()[0]
            .resources()
            .expect("the peer lists Resources")
            .property(&listed)
            .cloned()
    }

    /// Subscribes to `resource` and runs until the lease and its first Property
    /// Data have come.
    fn subscribed(&mut self, resource: impl Into<PeResource>) -> Subscription {
        let mut request = self.listed(resource).subscribe();
        self.run(80);
        match self.result(&mut request) {
            Some(Ok(lease)) => lease,
            other => panic!("a lease: {other:?}"),
        }
    }

    fn target(resource: impl Into<PeResource>) -> ResourceTarget {
        ResourceTarget::try_from(resource.into()).expect("a Resource with no entries")
    }

    /// How many times the peer was told of a change of the info of the port.
    fn info_notices(&self) -> usize {
        let id = self.port().id();
        self.changed
            .iter()
            .filter(|c| **c == (id, ResourceFact::Info))
            .count()
    }
}

/// M2-103 section 11: a Subscription resolves a live lease once the peer accepts, the
/// peer is asked to start it and then to send the Resource, and the peer's record
/// holds the Property Data the Get returned.
#[test]
fn a_subscription_lands_live_and_the_record_holds_the_resources_data() {
    let mut wire = Wire::new(subscribable());
    assert_eq!(wire.held(StandardResource::LocalOn), None);
    let lease = wire.subscribed(StandardResource::LocalOn);
    assert_eq!(lease.presence(), Presence::Live);
    assert_eq!(*lease.resource(), StandardResource::LocalOn);
    assert_eq!(
        wire.peer.asked,
        [
            Asked::Subscribe("LocalOn".to_owned()),
            Asked::Get("LocalOn".to_owned())
        ]
    );
    assert_eq!(wire.held(StandardResource::LocalOn), Some(on(true)));
    assert!(
        wire.info_notices() >= 1,
        "the record changed: {:?}",
        wire.changed
    );
}

/// M2-103 section 11.1: a `full` update replaces the data the record holds, and the
/// change is noticed as a change of the info.
#[test]
fn a_full_update_replaces_the_data_the_record_holds() {
    let mut wire = Wire::new(subscribable());
    let _lease = wire.subscribed(StandardResource::LocalOn);
    let before = wire.info_notices();
    let now = wire.now();
    let actions = wire
        .peer
        .responder
        .publish(
            &mut wire.peer.store,
            &Wire::target(StandardResource::LocalOn),
            on(false),
            now,
        )
        .expect("publishes");
    wire.peer.send(&wire.fake, actions, now);
    wire.run(40);
    assert_eq!(wire.held(StandardResource::LocalOn), Some(on(false)));
    assert_eq!(wire.info_notices(), before + 1);
}

/// M2-103 section 11.1: a `partial` update is merged into the data held, and what it
/// does not name is kept.
#[test]
fn a_partial_update_is_merged_into_the_data_the_record_holds() {
    let mut wire = Wire::new(subscribable());
    let _lease = wire.subscribed(StandardResource::DeviceInfo);
    let now = wire.now();
    let update = PartialUpdate::new().with(
        JsonPointer::new("/model").expect("a pointer"),
        PartialValue::String("Renamed".to_owned()),
    );
    let actions = wire
        .peer
        .responder
        .change(
            &mut wire.peer.store,
            &Wire::target(StandardResource::DeviceInfo),
            update,
            now,
        )
        .expect("changes");
    wire.peer.send(&wire.fake, actions, now);
    wire.run(40);
    let Some(PeData::DeviceInfo(info)) = wire.held(StandardResource::DeviceInfo) else {
        panic!("DeviceInfo is held");
    };
    assert_eq!(info.model.as_str(), "Renamed");
    assert_eq!(info.family.as_str(), "Test Range");
}

/// M2-103 section 11.1.1: an update too large for one chunk is a `notify`, and the
/// session Gets the Resource: the record holds what the Get returned.
#[test]
fn a_notify_makes_the_session_get_the_resource_and_the_record_holds_the_result() {
    let mut wire = Wire::new(subscribable());
    let _lease = wire.subscribed(StandardResource::DeviceInfo);
    let long = "x".repeat(600);
    let now = wire.now();
    let actions = wire
        .peer
        .responder
        .publish(
            &mut wire.peer.store,
            &Wire::target(StandardResource::DeviceInfo),
            device_info(&long),
            now,
        )
        .expect("publishes");
    wire.peer.send(&wire.fake, actions, now);
    let gets = |wire: &Wire| {
        wire.peer
            .asked
            .iter()
            .filter(|a| **a == Asked::Get("DeviceInfo".to_owned()))
            .count()
    };
    let before = gets(&wire);
    wire.run(80);
    assert_eq!(gets(&wire), before + 1, "the session Got after the notify");
    let Some(PeData::DeviceInfo(info)) = wire.held(StandardResource::DeviceInfo) else {
        panic!("DeviceInfo is held");
    };
    assert_eq!(info.model.as_str(), long);
}

/// Dropping the lease ends the Subscription with the peer, through the port's queue,
/// and the record forgets the data.
#[test]
fn dropping_the_lease_ends_the_subscription_with_the_peer() {
    let mut wire = Wire::new(subscribable());
    let lease = wire.subscribed(StandardResource::LocalOn);
    assert_eq!(wire.peer.responder.subscriptions().count(), 1);
    drop(lease);
    wire.run(60);
    assert_eq!(wire.peer.asked.last(), Some(&Asked::Unsubscribe));
    assert_eq!(wire.peer.responder.subscriptions().count(), 0);
    assert_eq!(wire.held(StandardResource::LocalOn), None);
}

/// A request dropped before the peer accepts resolves nowhere, and the Subscription it
/// started ends as the lease it would have carried drops.
#[test]
fn a_dropped_subscribe_job_does_not_leave_a_subscription_with_the_peer() {
    let mut wire = Wire::new(subscribable());
    drop(wire.listed(StandardResource::LocalOn).subscribe());
    wire.run(120);
    assert_eq!(
        wire.peer.asked.first(),
        Some(&Asked::Subscribe("LocalOn".to_owned()))
    );
    assert_eq!(wire.peer.asked.last(), Some(&Asked::Unsubscribe));
    assert_eq!(wire.peer.responder.subscriptions().count(), 0);
}

/// M2-103 section 11.3: the peer ending the Subscription is the lease's presence,
/// noticed with the lease's own id, and the record forgets the data.
#[test]
fn the_peer_ending_the_subscription_is_the_leases_presence() {
    let mut wire = Wire::new(subscribable());
    let lease = wire.subscribed(StandardResource::LocalOn);
    let id = wire
        .peer
        .responder
        .subscriptions()
        .next()
        .expect("held")
        .0
        .clone();
    let now = wire.now();
    let actions = wire
        .peer
        .responder
        .end_subscription(&mut wire.peer.store, &id, now);
    wire.peer.send(&wire.fake, actions, now);
    wire.run(40);
    assert_eq!(
        lease.presence(),
        Presence::Lost(SubscriptionCause::EndedByPeer)
    );
    assert!(wire.changed.contains(&(lease.id(), ResourceFact::Presence)));
    assert_eq!(wire.held(StandardResource::LocalOn), None);
}

/// A port that closes under a Subscription ends it: the lease reads `PortLost`,
/// noticed with its own id, and dropping it afterward sends nothing.
#[test]
fn a_subscription_whose_port_is_lost_reads_port_lost() {
    let mut wire = Wire::new(subscribable());
    let lease = wire.subscribed(StandardResource::LocalOn);
    wire.fake.unplug(EndpointId::from_raw(RAW));
    wire.run(3);
    assert_eq!(
        lease.presence(),
        Presence::Lost(SubscriptionCause::PortLost)
    );
    assert!(wire.changed.contains(&(lease.id(), ResourceFact::Presence)));
    let asked = wire.peer.asked.len();
    drop(lease);
    wire.run(3);
    assert_eq!(wire.peer.asked.len(), asked);
}

/// A Subscription counts against the peer's simultaneous requests like a Get: with
/// a peer that takes one, a Get and two Subscriptions all resolve, in the order asked.
#[test]
fn subscriptions_past_the_peers_simultaneous_requests_wait_for_room() {
    let mut wire = Wire::taking(subscribable(), 1);
    let mut get = wire.listed(StandardResource::DeviceInfo).fetch();
    let mut first = wire.listed(StandardResource::LocalOn).subscribe();
    let mut second = wire.listed(StandardResource::DeviceInfo).subscribe();
    wire.run(300);
    assert_eq!(wire.result(&mut get), Some(Ok(device_info("Workbench"))));
    assert!(matches!(wire.result(&mut first), Some(Ok(_))));
    assert!(matches!(wire.result(&mut second), Some(Ok(_))));
    let at = |wanted: Asked| {
        wire.peer
            .asked
            .iter()
            .position(|a| *a == wanted)
            .unwrap_or_else(|| panic!("{wanted:?} was asked: {:?}", wire.peer.asked))
    };
    assert_eq!(at(Asked::Get("DeviceInfo".to_owned())), 0);
    assert!(
        at(Asked::Subscribe("LocalOn".to_owned())) < at(Asked::Subscribe("DeviceInfo".to_owned()))
    );
}

/// M2-103 section 14.2: a Resource whose entry does not allow a Subscription is not
/// asked: the request resolves as not sent, and the peer hears nothing.
#[test]
fn a_subscribe_to_a_resource_the_entry_forbids_is_not_sent() {
    let mut wire = Wire::new(store());
    let mut request = wire.listed(StandardResource::LocalOn).subscribe();
    wire.run(30);
    let Some(Err(PeerError::Refused(PeFailure::NotSent(CallError::Refused(refused))))) =
        wire.result(&mut request)
    else {
        panic!("not sent");
    };
    assert!(
        matches!(refused, RequestRefused::CannotSubscribe(_)),
        "{refused:?}"
    );
    assert!(wire.peer.asked.is_empty());
}

/// A peer that leaves MIDI-CI takes its Subscriptions with it: the lease reads
/// `EndedByPeer`, noticed with its own id, and the peer is no longer listed.
#[test]
fn a_peer_that_leaves_ends_its_leases_as_ended_by_the_peer() {
    let mut wire = Wire::new(subscribable());
    let lease = wire.subscribed(StandardResource::LocalOn);
    let muid = wire.peer.muid;
    for ump in (CiMessage::InvalidateMuid {
        header: CiHeader::new(muid),
        target: muid,
    })
    .packets(MidiGroup::FIRST)
    .unwrap()
    {
        let now = wire.now();
        assert!(wire.fake.send_input(EndpointId::from_raw(RAW), ump, now));
    }
    wire.run(10);
    assert_eq!(
        lease.presence(),
        Presence::Lost(SubscriptionCause::EndedByPeer)
    );
    assert!(wire.changed.contains(&(lease.id(), ResourceFact::Presence)));
    assert!(
        wire.port()
            .info()
            .peers()
            .iter()
            .all(|p| p.resources().is_none())
    );
}

/// A lease whose port was unplugged stays lost across the device's return, with its
/// one notice, and the returned port takes a new Subscription.
#[test]
fn a_lease_lost_with_its_port_stays_lost_across_a_replug() {
    let mut wire = Wire::new(subscribable());
    let lease = wire.subscribed(StandardResource::LocalOn);
    wire.fake.unplug(EndpointId::from_raw(RAW));
    wire.run(3);
    assert_eq!(
        lease.presence(),
        Presence::Lost(SubscriptionCause::PortLost)
    );
    plug(&wire.fake, RAW, "Wire", PortDirection::Duplex);
    wire.run(200);
    assert_eq!(
        lease.presence(),
        Presence::Lost(SubscriptionCause::PortLost)
    );
    let notices = wire
        .changed
        .iter()
        .filter(|c| **c == (lease.id(), ResourceFact::Presence))
        .count();
    assert_eq!(notices, 1);
    let again = wire.subscribed(StandardResource::LocalOn);
    assert_eq!(again.presence(), Presence::Live);
}

/// A Get after a `notify` that the peer never answers leaves the data held out of
/// date, so the record drops it rather than read it as current.
#[test]
fn a_sync_that_fails_clears_the_data_the_record_holds() {
    let mut wire = Wire::new(subscribable());
    let _lease = wire.subscribed(StandardResource::DeviceInfo);
    assert!(wire.held(StandardResource::DeviceInfo).is_some());
    wire.peer.reply = Reply::Silent;
    let long = "x".repeat(600);
    let now = wire.now();
    let actions = wire
        .peer
        .responder
        .publish(
            &mut wire.peer.store,
            &Wire::target(StandardResource::DeviceInfo),
            device_info(&long),
            now,
        )
        .expect("publishes");
    wire.peer.send(&wire.fake, actions, now);
    wire.run(20);
    assert!(
        wire.held(StandardResource::DeviceInfo).is_some(),
        "the old data is held while the Get is out"
    );
    wire.step(PE_TIMEOUT.as_millis() as u64 + 100);
    wire.run(5);
    assert_eq!(wire.held(StandardResource::DeviceInfo), None);
}

/// The end of a Subscription is a request like another: past the peer's count it
/// waits for room and then goes out.
#[test]
fn an_unsubscribe_past_the_peers_simultaneous_requests_waits_and_goes_out() {
    let mut wire = Wire::taking(subscribable(), 1);
    let lease = wire.subscribed(StandardResource::LocalOn);
    wire.peer.reply = Reply::Silent;
    let mut get = wire.listed(StandardResource::DeviceInfo).fetch();
    wire.run(10);
    drop(lease);
    wire.run(10);
    assert_ne!(wire.peer.asked.last(), Some(&Asked::Unsubscribe));
    wire.peer.reply = Reply::Serve;
    wire.step(PE_TIMEOUT.as_millis() as u64 + 100);
    wire.run(60);
    assert_eq!(wire.result(&mut get), Some(Err(PeerError::TimedOut)));
    assert_eq!(wire.peer.asked.last(), Some(&Asked::Unsubscribe));
    assert_eq!(wire.peer.responder.subscriptions().count(), 0);
}

/// A lease that outlives its released port drops without sending and without
/// hanging.
#[test]
fn a_lease_dropped_after_its_port_was_released_sends_nothing() {
    let mut wire = Wire::new(subscribable());
    let lease = wire.subscribed(StandardResource::LocalOn);
    drop(wire.port.take());
    wire.run(5);
    assert_eq!(
        lease.presence(),
        Presence::Lost(SubscriptionCause::PortLost)
    );
    let asked = wire.peer.asked.len();
    drop(lease);
    wire.run(5);
    assert_eq!(wire.peer.asked.len(), asked);
}

// --- A device's state: the fullState of its State resource (M2-111) ---

mod state {
    use tutti_midi_ci::{
        CallError, MediaType, OpaqueBody, PeData, PeState, PeStateEntry, PeText, RequestRefused,
        ResourceStore, ResourceTarget, StandardResource, StateId,
    };
    use tutti_midi_device::{Learned, SavedDevice};
    use tutti_session::Peer as _;
    use tutti_session::{PeFailure, PeerError, PeerState, SavedPeer};

    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use tutti_midi_device::EndpointId;

    use super::{RAW, Wire, store};

    /// Polls `future` between the session's steps until it resolves. The bound is
    /// simulated milliseconds, not time: it guards a request that never resolves.
    fn drive<F: Future>(wire: &mut Wire, future: F) -> F::Output {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..2000 {
            if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
                return out;
            }
            wire.step(1);
        }
        panic!("the request never resolved");
    }

    fn full_state() -> StateId {
        StateId::FULL_STATE
    }

    /// A store that serves `fullState` holding `bytes`.
    fn serving(bytes: &[u8]) -> ResourceStore {
        let mut store = store();
        store.declare_states();
        store
            .put_state(
                PeStateEntry::new(full_state(), PeText::new("Full state").unwrap()),
                PeState::octets(bytes.to_vec()),
            )
            .expect("declared");
        store
    }

    fn held(wire: &Wire) -> Vec<u8> {
        let target =
            ResourceTarget::entry(StandardResource::State, full_state().resource_id()).unwrap();
        match wire.peer.store.get(&target) {
            Some(PeData::State(state)) => match state.body() {
                OpaqueBody::Binary(binary) => binary.bytes().to_vec(),
                OpaqueBody::Json(_) => panic!("binary expected"),
            },
            other => panic!("the device holds no state: {other:?}"),
        }
    }

    fn peer(wire: &Wire) -> tutti_session::ListedPeer {
        wire.port().info().peers()[0].clone()
    }

    /// **A save resolves the bytes the device holds** (M2-111 §3): with the media
    /// type it declared, as the state of this device.
    #[test]
    fn a_save_lands_the_bytes_and_media_type_the_device_holds() {
        let mut wire = Wire::new(serving(&[1, 2, 3]));
        let device = peer(&wire);
        let state = drive(&mut wire, device.save_state()).expect("saved");
        assert_eq!(state.bytes(), [1, 2, 3]);
        assert_eq!(*state.media_type(), MediaType::OCTET_STREAM);
    }

    /// **A save is the state of the device it was taken from**, so a restore to
    /// another device is refused.
    #[test]
    fn a_save_names_the_device_it_came_from() {
        let mut wire = Wire::new(serving(&[1]));
        let device = peer(&wire);
        let state = drive(&mut wire, device.save_state()).expect("saved");
        assert_eq!(*state.peer(), SavedPeer::Device(device.device().clone()));
    }

    /// **A restore is a Set the device keeps**: a save after it reads the bytes
    /// back.
    #[test]
    fn a_restore_is_a_set_the_device_keeps_and_a_save_reads_back() {
        let mut wire = Wire::new(serving(&[1, 2, 3]));
        let device = peer(&wire);
        let saved = drive(&mut wire, device.save_state()).expect("saved");
        let other = PeerState::new(saved.peer().clone(), MediaType::OCTET_STREAM, vec![9, 8]);
        let restore = device.restore_state(other).expect("the same device");
        drive(&mut wire, restore).expect("restored");
        assert_eq!(held(&wire), [9, 8], "the device keeps what was set");
        let state = drive(&mut wire, device.save_state()).expect("saved");
        assert_eq!(state.bytes(), [9, 8]);
    }

    /// **A state saved from another device is refused at the call**, whatever the
    /// bytes: nothing is sent to the device.
    #[test]
    fn a_state_of_another_device_is_refused_and_nothing_is_set() {
        let mut wire = Wire::new(serving(&[1, 2, 3]));
        let device = peer(&wire);
        let identity = device
            .device()
            .learned()
            .identity()
            .copied()
            .expect("the device told its identity");
        let mut other_identity = identity;
        other_identity.model = [tutti_ump::U7::of(99); 2];
        let other = SavedDevice::new(
            device.device().info().clone(),
            Learned::new().identified(other_identity),
        );
        let state = PeerState::new(SavedPeer::Device(other), MediaType::OCTET_STREAM, vec![7]);
        assert!(device.restore_state(state).is_err());
        wire.run(60);
        assert_eq!(held(&wire), [1, 2, 3]);
        assert!(
            !wire
                .peer
                .asked
                .iter()
                .any(|a| matches!(a, super::Asked::Set(_)))
        );
    }

    /// **A device whose ResourceList has no State resource fails the save and the
    /// restore with that**, named, as a call that was not sent.
    #[test]
    fn a_device_without_a_state_resource_fails_with_it_named() {
        let mut wire = Wire::new(store());
        let device = peer(&wire);
        let named = PeerError::Refused(PeFailure::NotSent(CallError::Refused(
            RequestRefused::NotListed(StandardResource::State.into()),
        )));
        let state = PeerState::new(
            SavedPeer::Device(device.device().clone()),
            MediaType::OCTET_STREAM,
            vec![1],
        );
        assert_eq!(drive(&mut wire, device.save_state()), Err(named.clone()));
        let restore = device.restore_state(state).expect("the same device");
        assert_eq!(drive(&mut wire, restore), Err(named));
    }

    /// **A future resolves in the session's updates, not by itself**: polled with
    /// no update it stays pending, and the updates that send the Get and read the
    /// answer make it ready.
    #[test]
    fn a_save_is_pending_until_the_session_updates() {
        let mut wire = Wire::new(serving(&[1, 2]));
        let device = peer(&wire);
        let mut save = pin!(device.save_state());
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..3 {
            assert!(
                save.as_mut().poll(&mut cx).is_pending(),
                "no update has run"
            );
        }
        let state = drive(&mut wire, save).expect("saved");
        assert_eq!(state.bytes(), [1, 2]);
    }

    /// **Two saves asked together share one Get and one answer**: both resolve to
    /// the same state, and the device is asked once.
    #[test]
    fn two_saves_asked_together_share_one_get_and_one_answer() {
        let mut wire = Wire::new(serving(&[3, 4]));
        let device = peer(&wire);
        let (first, second) = (device.save_state(), device.save_state());
        let first = drive(&mut wire, first).expect("saved");
        let second = drive(&mut wire, second).expect("saved");
        assert_eq!(first, second);
        let gets = wire
            .peer
            .asked
            .iter()
            .filter(|a| matches!(a, super::Asked::Get(name) if name == "State"))
            .count();
        assert_eq!(gets, 1, "one Get answered both: {:?}", wire.peer.asked);
    }

    /// **A save whose device goes away resolves to `Disconnected`, and never
    /// hangs**: the device never answers, is unplugged, and the future ends.
    #[test]
    fn a_save_whose_device_goes_away_resolves_to_disconnected() {
        let mut wire = Wire::new(serving(&[1]));
        wire.peer.reply = super::Reply::Silent;
        let device = peer(&wire);
        let save = device.save_state();
        wire.run(20);
        wire.fake.unplug(EndpointId::from_raw(RAW));
        assert_eq!(drive(&mut wire, save), Err(PeerError::Disconnected));
    }

    /// **A restore whose device goes away mid-request resolves to
    /// `Disconnected`**, as a save does.
    #[test]
    fn a_restore_whose_device_goes_away_resolves_to_disconnected() {
        let mut wire = Wire::new(serving(&[1]));
        wire.peer.reply = super::Reply::Silent;
        let device = peer(&wire);
        let state = PeerState::new(
            SavedPeer::Device(device.device().clone()),
            MediaType::OCTET_STREAM,
            vec![5],
        );
        let restore = device.restore_state(state).expect("the same device");
        wire.run(20);
        wire.fake.unplug(EndpointId::from_raw(RAW));
        assert_eq!(drive(&mut wire, restore), Err(PeerError::Disconnected));
    }

    /// **A restore whose port is released resolves to `Released`**: the entry the
    /// handle came from is gone.
    #[test]
    fn a_restore_whose_port_is_released_resolves_to_released() {
        let mut wire = Wire::new(serving(&[1]));
        wire.peer.reply = super::Reply::Silent;
        let device = peer(&wire);
        let state = PeerState::new(
            SavedPeer::Device(device.device().clone()),
            MediaType::OCTET_STREAM,
            vec![5],
        );
        let restore = device.restore_state(state).expect("the same device");
        wire.run(20);
        drop(wire.port.take());
        assert_eq!(drive(&mut wire, restore), Err(PeerError::Released));
    }

    /// **A `ListedPeer` kept after its peer left fails a save with
    /// `Disconnected`**: the port no longer lists the peer it asks.
    #[test]
    fn a_listed_peer_kept_after_its_peer_left_resolves_a_save_to_disconnected() {
        let mut wire = Wire::new(serving(&[1]));
        let device = peer(&wire);
        let muid = wire.peer.muid;
        for ump in (tutti_midi_ci::CiMessage::InvalidateMuid {
            header: tutti_midi_ci::CiHeader::new(muid),
            target: muid,
        })
        .packets(tutti_ump::MidiGroup::FIRST)
        .unwrap()
        {
            let now = wire.now();
            assert!(wire.fake.send_input(EndpointId::from_raw(RAW), ump, now));
        }
        wire.run(20);
        assert!(wire.port().info().peers().is_empty(), "the peer left");
        // The call itself ends the request: no update has run since it was made.
        let mut save = pin!(device.save_state());
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(
            save.as_mut().poll(&mut cx),
            Poll::Ready(Err(PeerError::Disconnected))
        );
    }

    /// **A save dropped before the device answers is harmless**: the answer goes
    /// nowhere, and the next save of the same device resolves.
    #[test]
    fn a_dropped_save_leaves_the_next_one_working() {
        let mut wire = Wire::new(serving(&[4, 5]));
        let device = peer(&wire);
        drop(device.save_state());
        wire.run(60);
        let state = drive(&mut wire, device.save_state()).expect("saved");
        assert_eq!(state.bytes(), [4, 5]);
    }

    /// **A save whose session is dropped resolves to `Disconnected`**: the future
    /// outlives everything that could answer it.
    #[test]
    fn a_save_whose_session_is_dropped_resolves_to_disconnected() {
        let wire = Wire::new(serving(&[1]));
        let save = peer(&wire).save_state();
        drop(wire);
        let mut cx = Context::from_waker(Waker::noop());
        let mut save = pin!(save);
        assert_eq!(
            save.as_mut().poll(&mut cx),
            Poll::Ready(Err(PeerError::Disconnected))
        );
    }
}

// ---- Resources named by a resId, pages, partial Sets and the typed Resources ----

fn json(text: &str) -> PeJson {
    PeJson::try_from(text.as_bytes()).expect("json")
}

/// The Property Data `text` of `resource`.
fn data(resource: impl Into<PeResource>, text: &str) -> PeData {
    PeData::decode(resource, &json(text)).expect("the Resource's data")
}

fn id(text: &str) -> ResourceId {
    ResourceId::new(text).expect("a resId")
}

/// A store of `resource`, declared as its defaults say, holding `text`.
fn holding(resource: StandardResource, text: &str) -> ResourceStore {
    let mut store = ResourceStore::new();
    store.declare(ResourceEntry::standard(resource).build().unwrap());
    store.put(None, data(resource, text)).expect("declared");
    store
}

/// What a Get of `resource` returns from a peer whose store holds `text` of it.
fn fetched(resource: StandardResource, text: &str) -> PeData {
    let mut wire = Wire::new(holding(resource, text));
    let mut request = wire.listed(resource).fetch();
    wire.run(60);
    match wire.result(&mut request) {
        Some(Ok(data)) => data,
        other => panic!("the data: {other:?}"),
    }
}

/// M2-105 section 4.3 Table 11: ChannelList lands typed, a Channel and a Bank and
/// Program Change for each entry.
#[test]
fn a_fetched_channel_list_is_typed_with_its_channels_and_programs() {
    let PeData::ChannelList(list) = fetched(
        StandardResource::ChannelList,
        r#"[{"title":"Lead","channel":1,"programTitle":"Piano + Strings","bankPC":[1,0,76]},
        {"title":"Drums","channel":10,"programTitle":"GM2 Jazz Drum Set","bankPC":[0,0,33]}]"#,
    ) else {
        panic!("ChannelList");
    };
    let [lead, drums] = list.entries() else {
        panic!("two entries");
    };
    assert_eq!((lead.title.as_str(), lead.channel.get()), ("Lead", 1));
    let program = lead.bank_program.expect("bankPC");
    assert_eq!(
        (
            program.bank.msb.get(),
            program.bank.lsb.get(),
            program.program.get()
        ),
        (1, 0, 76)
    );
    assert_eq!(drums.channel.get(), 10);
}

/// M2-106 section 2.2: ModeList lands typed, a `modeId` and a title for each mode.
#[test]
fn a_fetched_mode_list_is_typed_with_its_mode_ids() {
    let PeData::ModeList(list) = fetched(
        StandardResource::ModeList,
        r#"[{"modeId":"singleChannelMode","title":"Single MIDI Channel Mode",
        "description":"This describes a single Program that plays one source."},
        {"modeId":"multiChannelMode","title":"Multiple MIDI Channel Mode"}]"#,
    ) else {
        panic!("ModeList");
    };
    let [single, multi] = list.entries() else {
        panic!("two entries");
    };
    assert_eq!(single.mode_id.as_str(), "singleChannelMode");
    assert!(single.description.is_some());
    assert_eq!(multi.title.as_str(), "Multiple MIDI Channel Mode");
}

/// M2-106 section 3.2: CurrentMode is the `modeId` in use.
#[test]
fn a_fetched_current_mode_is_the_mode_id() {
    let PeData::CurrentMode(mode) = fetched(StandardResource::CurrentMode, r#""multiChannelMode""#)
    else {
        panic!("CurrentMode");
    };
    assert_eq!(mode.0.as_str(), "multiChannelMode");
}

/// M2-108 sections 3.2 and 4.2: the Basic Channels are written 1 to 16.
#[test]
fn fetched_basic_channels_are_written_1_to_16() {
    let PeData::BasicChannelRx(rx) = fetched(StandardResource::BasicChannelRx, "1") else {
        panic!("BasicChannelRx");
    };
    assert_eq!(rx.0, MidiChannel::of(0));
    let PeData::BasicChannelTx(tx) = fetched(StandardResource::BasicChannelTx, "16") else {
        panic!("BasicChannelTx");
    };
    assert_eq!(tx.0, MidiChannel::of(15));
}

/// M2-117 section 2.1.2 Table 6: AllCtrlList lands typed, the Channel, default
/// and parameter path of each controller.
#[test]
fn a_fetched_all_ctrl_list_is_typed_with_its_controllers() {
    let PeData::AllCtrlList(list) = fetched(
        StandardResource::AllCtrlList,
        r#"[{"title":"Volume","ctrlType":"cc","channel":1,"default":4294967295,
        "paramPath":"/volume","ctrlIndex":[7,39],"ctrlMapId":"volumeDb"},
        {"title":"Hold Pedal","ctrlType":"cc","channel":1,"default":0,"ctrlIndex":[67],
        "typeHint":"momentary"}]"#,
    ) else {
        panic!("AllCtrlList");
    };
    let [volume, hold] = list.entries() else {
        panic!("two entries");
    };
    assert_eq!(volume.ctrl.title.as_str(), "Volume");
    assert_eq!(volume.channel.get(), 1);
    assert_eq!(volume.ctrl.default, Some(ControlValue::MAX));
    assert_eq!(volume.ctrl.param_path.as_ref().unwrap().as_str(), "/volume");
    assert_eq!(hold.ctrl.default, Some(ControlValue::MIN));
}

/// M2-111 section 2.3 Table 3: StateList lands typed, the id, revision, time and
/// size of each state.
#[test]
fn a_fetched_state_list_is_typed_with_its_states() {
    let PeData::StateList(list) = fetched(
        StandardResource::StateList,
        r#"[{"title":"User Programs","stateId":"userPrograms","stateRev":"ahd822nkdla",
        "timestamp":1583330400,"description":"all","size":300}]"#,
    ) else {
        panic!("StateList");
    };
    let [entry] = list.entries() else {
        panic!("one entry");
    };
    assert_eq!(entry.state_id.as_str(), "userPrograms");
    assert_eq!(entry.rev.as_ref().unwrap().as_str(), "ahd822nkdla");
    assert_eq!(entry.timestamp.unwrap().get(), 1_583_330_400);
    assert_eq!(entry.size.unwrap().get(), 300);
}

/// M2-103 section 8.4: a Resource named `X-` is the manufacturer's, and its Property
/// Data lands as JSON, `PeOpaque`.
#[test]
fn a_fetched_custom_resource_is_opaque_json() {
    let program_edit = CustomResource::new("X-ProgramEdit").unwrap();
    let name = PeResource::from(program_edit.clone());
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::custom(
            program_edit.clone(),
            json(r#"{"title":"Program Edit","type":"object"}"#),
        )
        .build()
        .unwrap(),
    );
    store
        .put(None, data(&name, r#"{"name":"PIANO 4","lfoSpeed":30}"#))
        .expect("declared");
    let mut wire = Wire::new(store);
    let mut request = wire.listed(&name).fetch();
    wire.run(60);
    let Some(Ok(PeData::Opaque(opaque))) = wire.result(&mut request) else {
        panic!("opaque data");
    };
    assert_eq!(
        opaque.body().json(),
        Some(&json(r#"{"name":"PIANO 4","lfoSpeed":30}"#))
    );
}

/// M2-103 section 11: a Subscription to ExternalSync resolves a live lease and the
/// peer is asked to start it.
#[test]
fn a_subscription_to_external_sync_is_live_and_the_peer_is_asked() {
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::standard(StandardResource::ExternalSync)
            .can_subscribe(true)
            .build()
            .unwrap(),
    );
    store
        .put(None, PeData::ExternalSync(PeExternalSync(true)))
        .expect("declared");
    let mut wire = Wire::new(store);
    let _lease = wire.subscribed(StandardResource::ExternalSync);
    assert_eq!(
        wire.peer.asked.first(),
        Some(&Asked::Subscribe("ExternalSync".to_owned()))
    );
    assert_eq!(
        wire.held(StandardResource::ExternalSync),
        Some(PeData::ExternalSync(PeExternalSync(true)))
    );
}

/// A store of the states `held`, each an octet stream under its `stateId`, with the
/// State entry M2-111 section 3.4 gives: Mcoded7 only, so a call must encode by it.
fn states(held: &[(&str, u8)]) -> ResourceStore {
    let mut store = ResourceStore::new();
    store.declare_states();
    for (name, byte) in held {
        let entry = PeStateEntry::new(
            StateId::new(name).unwrap(),
            PeText::new(name).expect("a title"),
        );
        store
            .put_state(entry, PeState::octets(vec![*byte]))
            .expect("declared");
    }
    store
}

/// M2-103 section 8.5 and M2-111 section 3: State is named by a `resId`: a Get and a
/// Full Set through the handle of an entry reach that entry of the peer's store.
#[test]
fn a_state_is_fetched_and_written_by_its_res_id() {
    let store = states(&[("buffer", 1)]);
    let mut wire = Wire::new(store);
    let state = wire
        .listed(StandardResource::State)
        .with_res_id(id("buffer"));

    let mut get = state.fetch();
    wire.run(60);
    assert_eq!(
        wire.result(&mut get),
        Some(Ok(PeData::State(PeState::octets(vec![1]))))
    );

    let mut set = state.write(PeData::State(PeState::octets(vec![9])));
    wire.run(60);
    let result = wire.result(&mut set);
    let Some(Ok(status)) = result else {
        panic!("a status: {result:?}");
    };
    assert_eq!(status.code(), 200);
    let target = ResourceTarget::entry(StandardResource::State, id("buffer")).unwrap();
    assert_eq!(
        wire.peer.store.get(&target),
        Some(&PeData::State(PeState::octets(vec![9])))
    );
    assert_eq!(
        wire.peer.asked,
        [
            Asked::Get("State".to_owned()),
            Asked::Set("State".to_owned())
        ]
    );
}

/// M2-103 section 8.5: the entries of a Resource are different data: a Get with
/// one `resId` does not return another's.
#[test]
fn a_res_id_names_one_entry_of_the_resource() {
    let store = states(&[("one", 1), ("two", 2)]);
    let mut wire = Wire::new(store);
    let mut get = wire
        .listed(StandardResource::State)
        .with_res_id(id("two"))
        .fetch();
    wire.run(60);
    assert_eq!(
        wire.result(&mut get),
        Some(Ok(PeData::State(PeState::octets(vec![2]))))
    );
}

/// M2-103 section 8.5: a Resource that has no entries takes no `resId`: the call
/// ends at the handle as not sent, and the peer hears nothing.
#[test]
fn a_res_id_on_a_resource_with_no_entries_is_not_sent() {
    let mut wire = Wire::new(store());
    let mut request = wire
        .listed(StandardResource::LocalOn)
        .with_res_id(id("x"))
        .fetch();
    let Some(Err(PeerError::Refused(PeFailure::NotSent(CallError::Refused(refused))))) =
        wire.result(&mut request)
    else {
        panic!("not sent");
    };
    wire.run(30);
    assert!(
        matches!(refused, RequestRefused::ResIdUnused(_)),
        "{refused:?}"
    );
    assert!(wire.peer.asked.is_empty());
}

/// A store whose ProgramList entry `factory` holds five Programs, 0-based Program
/// Change numbers 0 to 4.
fn programs() -> ResourceStore {
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::standard(StandardResource::ProgramList)
            .build()
            .unwrap(),
    );
    let titles = ["Piano", "Organ", "Bass", "Strings", "Brass"];
    let items: Vec<String> = titles
        .iter()
        .enumerate()
        .map(|(n, title)| format!(r#"{{"title":"{title}","bankPC":[0,0,{n}]}}"#))
        .collect();
    store
        .put(
            Some(id("factory")),
            data(
                StandardResource::ProgramList,
                &format!("[{}]", items.join(",")),
            ),
        )
        .expect("declared");
    store
}

fn titles(data: PeData) -> Vec<String> {
    let PeData::ProgramList(list) = data else {
        panic!("ProgramList");
    };
    list.entries()
        .iter()
        .map(|entry| entry.title.as_str().to_owned())
        .collect()
}

/// M2-107 section 2.2: a ProgramList is named by a `resId`, and the Get of the whole
/// list returns every Program.
#[test]
fn a_program_list_is_fetched_by_its_res_id() {
    let mut wire = Wire::new(programs());
    let mut request = wire
        .listed(StandardResource::ProgramList)
        .with_res_id(id("factory"))
        .fetch();
    wire.run(60);
    let Some(Ok(list)) = wire.result(&mut request) else {
        panic!("the list");
    };
    assert_eq!(titles(list), ["Piano", "Organ", "Bass", "Strings", "Brass"]);
}

/// M2-103 section 8.6.2: a Get with a page returns the `limit` entries from `offset`.
#[test]
fn a_paged_fetch_returns_the_entries_of_the_page() {
    let mut wire = Wire::new(programs());
    let listed = wire
        .listed(StandardResource::ProgramList)
        .with_res_id(id("factory"));
    let page = PePage {
        offset: 1,
        limit: NonZeroU32::new(2).unwrap(),
    };
    let mut request = listed.fetch_page(page);
    wire.run(60);
    let Some(Ok(list)) = wire.result(&mut request) else {
        panic!("the page");
    };
    assert_eq!(titles(list), ["Organ", "Bass"]);
}

/// M2-103 section 8.6.2: only a List Resource has pages: a paged Get of one that is
/// no list ends at the handle as not sent.
#[test]
fn a_paged_fetch_of_a_resource_that_is_no_list_is_not_sent() {
    let mut wire = Wire::new(store());
    let page = PePage {
        offset: 0,
        limit: NonZeroU32::new(1).unwrap(),
    };
    let mut request = wire.listed(StandardResource::LocalOn).fetch_page(page);
    wire.run(30);
    let result = wire.result(&mut request);
    let Some(Err(PeerError::Refused(PeFailure::NotSent(CallError::Refused(refused))))) = result
    else {
        panic!("not sent: {result:?}");
    };
    assert!(
        matches!(refused, RequestRefused::NotPaginable(_)),
        "{refused:?}"
    );
    assert!(wire.peer.asked.is_empty());
}

/// M2-103 section 10: a Partial Set changes the properties its pointers name and
/// leaves the others.
#[test]
fn a_partial_write_changes_the_properties_it_names() {
    let program_edit = CustomResource::new("X-ProgramEdit").unwrap();
    let name = PeResource::from(program_edit.clone());
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::custom(
            program_edit.clone(),
            json(r#"{"title":"Program Edit","type":"object"}"#),
        )
        .can_set(CanSet::Partial)
        .build()
        .unwrap(),
    );
    store
        .put(None, data(&name, r#"{"name":"PIANO 4","lfoSpeed":30}"#))
        .expect("declared");
    let mut wire = Wire::new(store);
    let update = PartialUpdate::new().with(
        JsonPointer::new("/lfoSpeed").expect("a pointer"),
        PartialValue::Integer(45),
    );
    let mut request = wire.listed(&name).write_partial(update);
    wire.run(60);
    let Some(Ok(status)) = wire.result(&mut request) else {
        panic!("a status");
    };
    assert_eq!(status.code(), 200);
    let held = wire
        .peer
        .store
        .get(&ResourceTarget::try_from(name).unwrap())
        .and_then(|data| data.to_json());
    assert_eq!(held, Some(json(r#"{"name":"PIANO 4","lfoSpeed":45}"#)));
}

/// M2-103 section 14.2: a Partial Set of an entry that declares only a Full Set
/// ends at the handle as not sent, and the peer hears nothing.
#[test]
fn a_partial_write_of_a_resource_that_takes_only_full_sets_is_not_sent() {
    let mut wire = Wire::new(store());
    let update = PartialUpdate::new().with(
        JsonPointer::new("/x").expect("a pointer"),
        PartialValue::Bool(true),
    );
    let mut request = wire.listed(StandardResource::LocalOn).write_partial(update);
    wire.run(30);
    let result = wire.result(&mut request);
    let Some(Err(PeerError::Refused(PeFailure::NotSent(CallError::Refused(refused))))) = result
    else {
        panic!("not sent: {result:?}");
    };
    assert!(
        matches!(refused, RequestRefused::CannotSet { .. }),
        "{refused:?}"
    );
    assert!(wire.peer.asked.is_empty());
}

/// M2-103 section 7.2: a call is encoded in what the entry lists: a Subscribe of an
/// entry that lists only Mcoded7, by `resId`, is started in Mcoded7.
#[test]
fn a_subscribe_encodes_by_the_encodings_the_entry_lists() {
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::standard(StandardResource::State)
            .encodings(vec![PeEncoding::Mcoded7])
            .media_types(vec![MediaType::OCTET_STREAM])
            .can_subscribe(true)
            .build()
            .unwrap(),
    );
    let mut wire = Wire::new(store);
    let _request = wire
        .listed(StandardResource::State)
        .with_res_id(id("buffer"))
        .subscribe();
    wire.run(60);
    assert_eq!(
        wire.peer.asked.first(),
        Some(&Asked::Subscribe("State".to_owned()))
    );
    assert_eq!(wire.peer.encoded.first(), Some(&PeEncoding::Mcoded7));
}

/// M2-103 section 7.2: an entry that lists ASCII among others is called in ASCII, not
/// in the first it lists.
#[test]
fn an_entry_that_lists_ascii_is_called_in_ascii() {
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::standard(StandardResource::LocalOn)
            .encodings(vec![PeEncoding::Mcoded7, PeEncoding::Ascii])
            .build()
            .unwrap(),
    );
    store.put(None, on(false)).expect("declared");
    let mut wire = Wire::new(store);
    let mut request = wire.listed(StandardResource::LocalOn).fetch();
    wire.run(60);
    assert_eq!(wire.result(&mut request), Some(Ok(on(false))));
    assert_eq!(wire.peer.encoded, [PeEncoding::Ascii]);
}

/// M2-103 section 8.6.2: a page of a List Resource whose entry does not declare
/// `canPaginate` ends at the handle as not sent, and the peer hears nothing.
#[test]
fn a_page_of_a_list_whose_entry_does_not_paginate_is_not_sent() {
    let song_list = CustomResource::new("X-SongList").unwrap();
    let songs = PeResource::from(song_list.clone());
    let mut store = ResourceStore::new();
    store.declare(
        ResourceEntry::custom(
            song_list.clone(),
            json(r#"{"title":"Songs","type":"array"}"#),
        )
        .build()
        .unwrap(),
    );
    store
        .put(None, data(&songs, r#"["a","b"]"#))
        .expect("declared");
    let mut wire = Wire::new(store);
    let page = PePage {
        offset: 0,
        limit: NonZeroU32::new(1).unwrap(),
    };
    let mut request = wire.listed(&songs).fetch_page(page);
    wire.run(30);
    let result = wire.result(&mut request);
    let Some(Err(PeerError::Refused(PeFailure::NotSent(CallError::Refused(refused))))) = result
    else {
        panic!("not sent: {result:?}");
    };
    assert!(
        matches!(refused, RequestRefused::NotDeclaredPaginable(_)),
        "{refused:?}"
    );
    assert!(wire.peer.asked.is_empty());
}
