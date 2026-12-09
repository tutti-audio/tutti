//! `EchoWatch`: a message heard is an echo when the session sent an equal one
//! at most the window before.
//!
//! The oracle is the rule: equal content (kind, Song Position value, Full
//! Message time), heard at `t` for one sent at `s` with `s <= t <= s + WINDOW`.

use tutti_midi_runtime::EchoWatch;
use tutti_ump::{
    Flex, FlexTempo, Message, MidiGroup, Sysex7Packets, Sysex7Payload, System, U14, Ump,
};
use tutti_units::Seconds;

const G: MidiGroup = MidiGroup::FIRST;
const OTHER: MidiGroup = MidiGroup::masked(2);

fn at(seconds: f64) -> Seconds {
    Seconds::new(seconds)
}

fn system(group: MidiGroup, message: System) -> Ump {
    Message::System(group, message).into()
}

fn full(group: MidiGroup, seconds: u8) -> Vec<Ump> {
    Sysex7Packets::from_payload(
        group,
        Sysex7Payload::of(&[0x7F, 0x7F, 0x01, 0x01, 0x20, 0, seconds, 0]),
    )
    .collect()
}

/// **A message repeated inside the window is an echo; outside it, or before
/// it was sent, it is not.** Start sent at 1.000 s: heard at 1.000 and 1.049 it
/// is an echo; at 1.051 it is not (the window is 50 ms); heard at 0.999, before
/// the send, it is not.
#[test]
fn a_repeat_inside_the_window_is_an_echo_and_outside_it_is_not() {
    for (heard, echo) in [(1.0, true), (1.049, true), (1.051, false), (0.999, false)] {
        let mut watch = EchoWatch::new();
        watch.sent(system(G, System::Start), at(1.0));
        assert_eq!(
            watch.heard(system(G, System::Start), at(heard), Seconds::ZERO),
            echo,
            "heard at {heard}"
        );
    }
}

/// **A message nothing was sent for is never an echo**, and neither is one of
/// another content: a Stop for a Start, a Song Position of another value, a
/// Full Message of another time.
#[test]
fn content_must_match() {
    let mut watch = EchoWatch::new();
    assert!(
        !watch.heard(system(G, System::Start), at(1.0), Seconds::ZERO),
        "nothing sent"
    );
    watch.sent(system(G, System::Start), at(2.0));
    watch.sent(system(G, System::SongPosition(U14::of(8))), at(2.0));
    for ump in full(G, 3) {
        watch.sent(ump, at(2.0));
    }
    assert!(!watch.heard(system(G, System::Stop), at(2.01), Seconds::ZERO));
    assert!(!watch.heard(system(G, System::Continue), at(2.01), Seconds::ZERO));
    assert!(!watch.heard(
        system(G, System::SongPosition(U14::of(9))),
        at(2.01),
        Seconds::ZERO
    ));
    let heard: Vec<bool> = full(G, 4)
        .into_iter()
        .map(|u| watch.heard(u, at(2.01), Seconds::ZERO))
        .collect();
    assert!(heard.iter().all(|&h| !h), "a Full Message of another time");

    assert!(watch.heard(
        system(G, System::SongPosition(U14::of(8))),
        at(2.01),
        Seconds::ZERO
    ));
    let heard: Vec<bool> = full(G, 3)
        .into_iter()
        .map(|u| watch.heard(u, at(2.02), Seconds::ZERO))
        .collect();
    assert_eq!(
        heard,
        [false, true],
        "a Full Message is heard when it completes"
    );
}

/// **The Group is not part of the content**: an echo that comes back on another
/// Group of the wire (a device that maps Groups) is the same message.
#[test]
fn an_echo_may_come_back_on_another_group() {
    let mut watch = EchoWatch::new();
    watch.sent(system(G, System::Continue), at(1.0));
    assert!(watch.heard(system(OTHER, System::Continue), at(1.01), Seconds::ZERO));
}

/// **Timing Clocks are never read**: sent and heard at once, a Timing Clock is
/// not an echo, because a locked peer's ticks are the session's by construction.
#[test]
fn timing_clocks_are_not_read() {
    let mut watch = EchoWatch::new();
    watch.sent(system(G, System::TimingClock), at(1.0));
    assert!(!watch.heard(system(G, System::TimingClock), at(1.001), Seconds::ZERO));
}

/// **What left long ago is forgotten**: a hundred Starts sent a second apart
/// leave only the last in the watch, and a Start heard a minute after the last
/// is not an echo of any.
#[test]
fn what_left_long_ago_is_forgotten() {
    let mut watch = EchoWatch::new();
    for second in 0..100 {
        watch.sent(system(G, System::Start), at(f64::from(second)));
    }
    assert!(watch.heard(system(G, System::Start), at(99.01), Seconds::ZERO));
    assert!(!watch.heard(system(G, System::Start), at(160.0), Seconds::ZERO));
}

/// **A Flex Set Tempo is an echo when its field is the same**: the tempo the
/// session stated comes back, and a different tempo does not.
#[test]
fn a_set_tempo_is_an_echo_of_the_same_field() {
    let tempo =
        |field: u32| -> Ump { Message::Flex(G, Flex::SetTempo(FlexTempo::new(field))).into() };
    let mut watch = EchoWatch::new();
    watch.sent(tempo(45_112_782), at(1.0));
    assert!(watch.heard(tempo(45_112_782), at(1.005), Seconds::ZERO));
    assert!(!watch.heard(tempo(50_000_000), at(1.005), Seconds::ZERO));
}

/// **An arrival placed up to a block late is still the echo**: an echo that
/// left at 1.000 s and was heard at 1.058 s (the window of 50 ms and most of a
/// 10 ms block late) is matched with the block, and missed without it.
#[test]
fn the_window_holds_the_inputs_block() {
    let block = Seconds::new(0.01);
    let mut watch = EchoWatch::new();
    watch.sent(system(G, System::Start), at(1.0));
    assert!(watch.heard(system(G, System::Start), at(1.058), block));
    assert!(!watch.heard(system(G, System::Start), at(1.058), Seconds::ZERO));
    assert!(!watch.heard(system(G, System::Start), at(1.061), block));
}
