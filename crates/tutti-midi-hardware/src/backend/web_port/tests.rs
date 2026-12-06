use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use tutti_graph_node::Offset;
use tutti_midi_device::{DeviceEvent, OsEndpointIdentity};
use tutti_midi_runtime::{Outgoing, SendAt};
use tutti_platform::Instant;
use tutti_ump::Ump;
use tutti_units::Losses;

use super::failure::{SendFailure, from_dom_exception};
use super::input::{Arrivals, departed, dom_time};
use super::output::{Outbound, dom_ms};
use super::ports::{PortSnapshot, devices, endpoint_id, endpoints};
use super::table::{Orphans, Table};
use crate::InputFault;
use crate::backend::hub::Registry;
use crate::backend::side::Side;
use crate::error::MidiHardwareError;
use crate::stamp::Paired;

fn port(id: &str, name: Option<&str>, connected: bool) -> PortSnapshot {
    PortSnapshot {
        id: id.to_owned(),
        name: name.map(str::to_owned),
        connected,
    }
}

/// **An id names an entry only in the table that minted it**: two tables never share an
/// id, so a call on another thread, whose table is another, finds nothing.
#[test]
fn an_id_is_found_only_in_the_table_that_holds_it() {
    let mut page = Table::default();
    let mut other = Table::default();
    let id = page.insert("access");
    let theirs = other.insert("elsewhere");
    assert_ne!(id, theirs);
    assert_eq!(page.get(id), Some(&"access"));
    assert_eq!(other.get(id), None);
    assert_eq!(page.get(theirs), None);
}

/// **Two ports with one name are told apart by a number**, as two ALSA or winmm ports are,
/// and the ids stay each port's own.
#[test]
fn ports_with_one_name_are_shown_under_distinct_names() {
    let listed = endpoints(
        Side::Input,
        &[
            port("a", Some("Pads"), true),
            port("b", Some("Pads"), true),
            port("c", Some("Keys"), true),
        ],
    );
    let names: Vec<_> = listed.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Pads", "Pads 2", "Keys"]);
    assert_ne!(listed[0].id, listed[1].id);
}

/// **An id released off the page thread is dropped by the page thread's sweep**, and an id
/// that belongs to another table stays queued for it.
#[test]
fn a_released_id_is_swept_by_the_table_that_holds_it_and_no_other() {
    let mut page = Table::default();
    let mut other = Table::default();
    let kept = page.insert(1_u8);
    let released = page.insert(2_u8);
    let theirs = other.insert(3_u8);
    let orphans = Arc::new(Orphans::new());
    let releaser = Arc::clone(&orphans);
    std::thread::spawn(move || {
        releaser.push(released);
        releaser.push(theirs);
    })
    .join()
    .unwrap();

    assert_eq!(page.sweep(&orphans), 1);
    assert_eq!(page.get(released), None);
    assert_eq!(page.get(kept), Some(&1));

    assert_eq!(
        other.get(theirs),
        Some(&3),
        "the other table's id waits for its sweep"
    );
    assert_eq!(other.sweep(&orphans), 1);
    assert_eq!(other.get(theirs), None);
    assert_eq!(page.sweep(&orphans), 0, "nothing is left queued");
}

/// **A `requestMIDIAccess` rejection is named by its DOMException**: the Web MIDI
/// API's NotAllowedError (and the Permissions API's SecurityError) is a denial,
/// NotSupportedError is no Web MIDI, and InvalidStateError, AbortError or any
/// other name is a failure that keeps its name.
#[test]
fn a_dom_exception_name_maps_to_its_web_midi_error() {
    assert!(matches!(
        from_dom_exception("NotAllowedError"),
        MidiHardwareError::WebMidiDenied
    ));
    assert!(matches!(
        from_dom_exception("SecurityError"),
        MidiHardwareError::WebMidiDenied
    ));
    assert!(matches!(
        from_dom_exception("NotSupportedError"),
        MidiHardwareError::WebMidiUnavailable
    ));
    for name in ["InvalidStateError", "AbortError", "SomethingNew"] {
        let error = from_dom_exception(name);
        assert!(
            matches!(&error, MidiHardwareError::WebMidiFailed { name: n } if n == name),
            "{error:?}"
        );
        assert!(error.to_string().ends_with(name), "{error}");
    }
}

/// **A port is listed only while its state is `connected`** (W3C Web MIDI API,
/// `MIDIPortDeviceState`: a disconnected device should not appear in the maps), as a
/// MIDI 1.0 port named by `MIDIPort.id`, shown by its name or else its id.
/// Spec: webmidi/5.4/id#9
#[test]
fn only_connected_ports_are_listed_as_midi_1_ports_named_by_their_id() {
    let listed = endpoints(
        Side::Input,
        &[
            port("a", Some("Keystep"), true),
            port("b", Some("Gone"), false),
            port("c", None, true),
            port("d", Some("  "), true),
            port("a", Some("Twin"), true),
        ],
    );
    let names: Vec<_> = listed.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        ["Keystep", "c", "d"],
        "the repeated id is listed once"
    );
    assert_eq!(
        listed[0].identity,
        OsEndpointIdentity::WebMidi("a".to_owned())
    );
    assert_eq!(listed[0].capability, crate::capability::legacy());
    assert_eq!(listed[0].blocks_left_out, 0);
}

/// **An endpoint id differs between ports, and between an input and an output of one
/// id string.**
#[test]
fn an_endpoint_id_is_distinct_per_port_and_per_direction() {
    assert_ne!(endpoint_id(Side::Input, "x"), endpoint_id(Side::Input, "y"));
    assert_ne!(
        endpoint_id(Side::Input, "x"),
        endpoint_id(Side::Output, "x")
    );
    let listed = devices(&[port("x", Some("A"), true)], &[port("x", Some("A"), true)]);
    assert_eq!(listed.len(), 2, "an input and an output are two devices");
}

/// The page's ports, which a test changes as a browser's `MIDIAccess` does.
static PORTS: tutti_rt::Mutex<Vec<PortSnapshot>> = tutti_rt::Mutex::new(Vec::new());

fn present() -> Vec<tutti_midi_device::OsDevice> {
    devices(&PORTS.lock(), &[])
}

/// **A `statechange` that disconnects a port is a departure, and one that connects a port
/// is an arrival**: the watch looks again at the maps, and only the difference reaches
/// the device list's subscribers.
#[test]
fn a_statechange_looks_again_and_reports_each_departure_and_arrival() {
    let registry = Arc::new(Registry::new());
    *PORTS.lock() = vec![port("k", Some("Keys"), true), port("p", Some("Pads"), true)];
    let watching = Arc::clone(&registry);
    let devices = crate::Devices::open_over(
        &tutti_platform::Executor::new(),
        Box::new(crate::testing::Stub::new(move |sink| {
            Ok(watching.register(sink, present, || true))
        })),
    )
    .unwrap();
    let events = devices.subscribe();
    assert_eq!(events.initial().len(), 2);

    PORTS.lock()[1].connected = false;
    registry.look_all();
    let seen: Vec<_> = events.pending().collect();
    assert!(
        matches!(&seen[..], [DeviceEvent::Removed(info)] if info.name == "Pads"),
        "{seen:?}"
    );

    PORTS.lock()[1].connected = true;
    registry.look_all();
    let seen: Vec<_> = events.pending().collect();
    assert!(
        matches!(&seen[..], [DeviceEvent::Added(info)] if info.name == "Pads"),
        "{seen:?}"
    );
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// What `arrivals` hands `push` for one message: the UMP and the instant of each.
fn arrived(
    arrivals: &mut Arrivals,
    data: &[u8],
    stamp_ms: f64,
    seen: Instant,
    paired: Option<Paired>,
) -> Vec<(Ump, Instant)> {
    let mut got = Vec::new();
    arrivals.deliver(data, stamp_ms, seen, paired, |ump, at| got.push((ump, at)));
    got
}

/// **A DOMHighResTimeStamp is milliseconds**: 1500.5 is 1.5005 s, and a stamp that is
/// not a time (negative, NaN, infinite) is none.
#[test]
fn a_dom_time_stamp_is_milliseconds_and_a_non_time_is_none() {
    assert_eq!(dom_time(1500.5), Some(Duration::from_micros(1_500_500)));
    assert_eq!(dom_time(0.0), Some(Duration::ZERO));
    for bad in [-1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(dom_time(bad), None, "{bad}");
    }
}

/// **A message arrives as many milliseconds after the page clock's zero as its stamp
/// says, and as MIDI 1.0 UMP** (M2-104 section 7.3: type 2, group 0, status and channel, then
/// the two data bytes). The page clock read 1300 ms when `Instant` read `origin` + 300 ms (as the
/// message was handled), so the stamp 1250 ms is 250 ms after `origin`.
#[test]
fn a_note_on_arrives_as_midi1_ump_on_the_instant_its_stamp_gives() {
    let origin = Instant::now();
    let seen = origin + ms(300);
    let paired = Some(Paired::new(seen, ms(1300)));
    let got = arrived(&mut Arrivals::new(), &[0x90, 60, 100], 1250.0, seen, paired);
    assert_eq!(got, [(Ump([0x2090_3C64, 0, 0, 0]), origin + ms(250))]);
}

/// **A SysEx message arrives whole as SysEx7 packets** (M2-104 section 7.7: a payload of
/// four bytes is one Complete packet), each on the message's instant.
#[test]
fn a_sysex_message_arrives_as_sysex7_on_one_instant() {
    let origin = Instant::now();
    let got = arrived(
        &mut Arrivals::new(),
        &[0xF0, 0x7E, 0x7F, 0x06, 0x01, 0xF7],
        40.0,
        origin + ms(50),
        Some(Paired::new(origin + ms(50), ms(50))),
    );
    assert_eq!(
        got,
        [(Ump([0x3004_7E7F, 0x0601_0000, 0, 0]), origin + ms(40))]
    );
}

/// **A stamp that is not a time, or a clock that could not be read, arrives when the
/// message was seen**: an event is never in the future.
#[test]
fn a_stamp_that_is_not_a_time_or_an_unread_clock_arrives_when_seen() {
    let origin = Instant::now();
    let seen = origin + ms(100);
    let paired = Some(Paired::new(seen, ms(100)));
    for stamp in [f64::NAN, -5.0] {
        let got = arrived(&mut Arrivals::new(), &[0xF8], stamp, seen, paired);
        assert_eq!(got.len(), 1, "{stamp}");
        assert_eq!(got[0].1, seen, "{stamp}");
    }
    let got = arrived(&mut Arrivals::new(), &[0xF8], 90.0, seen, None);
    assert_eq!(got[0].1, seen);
}

/// **A stamp is placed by the pairing alone, so the handler's delay is not added to it**:
/// with the page clock and `Instant` equal at `os`, a stamp 5 ms before the reading lands 5
/// ms before `os`, one 5 ms after it (the pairing places nothing in the future) lands at
/// `os`, and neither lands at `seen`, 8 ms after the reading.
#[test]
fn a_stamp_lands_at_the_paired_instant_and_never_at_the_time_it_was_seen() {
    let os = Instant::now();
    let paired = Some(Paired::new(os, ms(1000)));
    let seen = os + ms(8);
    let mut arrivals = Arrivals::new();
    let before = arrived(&mut arrivals, &[0xF8], 995.0, seen, paired);
    let after = arrived(&mut arrivals, &[0xF8], 1005.0, seen, paired);
    assert_eq!(before[0].1, os - ms(5));
    assert_eq!(after[0].1, os);
}

/// **A port whose state is `disconnected` has stopped** (W3C Web MIDI API, `MIDIPortDeviceState`),
/// and one that is connected has not.
#[test]
fn a_disconnected_port_faults_its_input() {
    assert_eq!(
        departed(&port("a", Some("Keys"), false)),
        Some(InputFault::DriverClosed)
    );
    assert_eq!(departed(&port("a", Some("Keys"), true)), None);
}

/// **`send` throws TypeError for data that is not a message and NotAllowedError for SysEx
/// without permission** (both: the port cannot carry it, so refused), InvalidStateError for a
/// disconnected port (lost, and the output ends), and anything else is lost.
#[test]
fn a_thrown_send_is_counted_by_its_exception_name() {
    let of = SendFailure::from_dom_exception;
    assert_eq!(of("TypeError"), SendFailure::Invalid);
    assert_eq!(of("NotAllowedError"), SendFailure::Invalid);
    assert_eq!(of("InvalidAccessError"), SendFailure::Other);
    assert_eq!(of("InvalidStateError"), SendFailure::Disconnected);
    assert_eq!(of("QuotaExceededError"), SendFailure::Other);
    assert_eq!(SendFailure::Invalid.losses(), Losses::refused(1));
    assert_eq!(SendFailure::Disconnected.losses(), Losses::lost(1));
    assert_eq!(SendFailure::Other.losses(), Losses::lost(1));
    assert!(SendFailure::Disconnected.ends_output());
    assert!(!SendFailure::Invalid.ends_output() && !SendFailure::Other.ends_output());
}

fn outgoing(send: SendAt, ump: Ump) -> Outgoing {
    Outgoing::new(Offset::ZERO, send, ump)
}

/// What an [`Outbound`] gave `send` for `events`, and how often it read the pairing.
fn sent(
    out: &mut Outbound,
    events: &[Outgoing],
    paired: Paired,
    failing: Option<SendFailure>,
) -> (Vec<(Vec<u8>, Option<Duration>)>, usize) {
    let reads = Cell::new(0);
    let mut got = Vec::new();
    let _ = out.queue(
        events,
        || {
            reads.set(reads.get() + 1);
            Some(paired)
        },
        |bytes, at| {
            got.push((bytes.to_vec(), at));
            failing.map_or(Ok(()), Err)
        },
    );
    (got, reads.get())
}

/// **A packet due at an instant is sent with the page clock's reading at that instant**
/// (`send`'s timestamp: ms on `performance.now()`); one due now has none, and the pairing is
/// read once for a batch and not at all when nothing is timed. The clock read 5 s when
/// `Instant` read `os`, so 20 ms after `os` is 5020 ms, and an instant before the clock's
/// zero is not a time before it.
/// Spec: webmidi/5.4.2/send#11
#[test]
fn a_timed_packet_is_sent_at_the_clock_reading_of_its_instant() {
    let os = Instant::now();
    let paired = Paired::new(os, Duration::from_secs(5));
    let note_on = Ump([0x2090_3C64, 0, 0, 0]);
    let (mut out, _) = Outbound::new();
    let events = [
        outgoing(SendAt::At(os + ms(20)), note_on),
        outgoing(SendAt::Now, note_on),
        outgoing(SendAt::At(os), note_on),
    ];
    let (got, reads) = sent(&mut out, &events, paired, None);
    let note = vec![0x90, 60, 100];
    assert_eq!(
        got,
        [
            (note.clone(), Some(ms(5020))),
            (note.clone(), None),
            (note, Some(ms(5000)))
        ]
    );
    assert_eq!(reads, 1);
    assert_eq!(dom_ms(ms(5020)), 5020.0);
    let (_, reads) = sent(&mut out, &events[1..2], paired, None);
    assert_eq!(reads, 0, "a packet due now needs no clock");
}

/// **A MIDI 2.0 Note On is sent as the MIDI 1.0 bytes it translates to** (M2-104 Appendix D.3:
/// velocity 0xC000 is 0x60), a SysEx7 message as one framed message at its last packet, and
/// a message with no MIDI 1.0 form is counted and not sent.
/// Spec: webmidi/5.4.2/send#4
#[test]
fn midi2_is_narrowed_and_sysex_is_joined_before_it_is_sent() {
    let os = Instant::now();
    let paired = Paired::new(os, Duration::ZERO);
    let (mut out, counts) = Outbound::new();
    let events = [
        outgoing(SendAt::Now, Ump([0x4090_3C00, 0xC000_0000, 0, 0])),
        outgoing(SendAt::Now, Ump([0x3016_0102, 0x0304_0506, 0, 0])),
        outgoing(SendAt::Now, Ump([0x3031_0700, 0, 0, 0])),
        outgoing(SendAt::Now, Ump([0xD000_0000, 0, 0, 0])),
    ];
    let (got, _) = sent(&mut out, &events, paired, None);
    assert_eq!(
        got,
        [
            (vec![0x90, 0x3C, 0x60], None),
            (vec![0xF0, 1, 2, 3, 4, 5, 6, 7, 0xF7], None)
        ]
    );
    assert_eq!(counts.total(), Losses::refused(1));
}

/// **A message the browser refuses is counted by why, and every message is taken**: a send
/// that throws is not tried again.
#[test]
fn a_refused_send_is_counted_and_the_batch_is_taken() {
    let paired = Paired::new(Instant::now(), Duration::ZERO);
    let (mut out, counts) = Outbound::new();
    let events = [outgoing(SendAt::Now, Ump([0x2090_3C64, 0, 0, 0])); 2];
    let taken = out.queue(
        &events,
        || Some(paired),
        |_, _| Err(SendFailure::Disconnected),
    );
    assert_eq!(taken.packets(), 2);
    assert_eq!(counts.total(), Losses::lost(2));
    sent(&mut out, &events[..1], paired, Some(SendFailure::Invalid));
    assert_eq!(counts.total(), Losses::lost(2) + Losses::refused(1));
}

/// **Every message is sent with its own status byte** (WebMIDI §5.4.2: running status is not
/// allowed in the data): two Note Ons on one channel in one batch are two sends of
/// `0x90 note velocity`, never `0x90 note velocity note velocity` or a bare data pair.
/// Spec: webmidi/5.4.2/send#5
#[test]
fn two_same_status_messages_are_sent_each_with_its_status_byte() {
    let paired = Paired::new(Instant::now(), Duration::ZERO);
    let (mut out, _) = Outbound::new();
    let events = [
        outgoing(SendAt::Now, Ump([0x2090_3C64, 0, 0, 0])),
        outgoing(SendAt::Now, Ump([0x2090_4064, 0, 0, 0])),
    ];
    let (got, _) = sent(&mut out, &events, paired, None);
    assert_eq!(
        got,
        [(vec![0x90, 60, 100], None), (vec![0x90, 64, 100], None)]
    );
}
