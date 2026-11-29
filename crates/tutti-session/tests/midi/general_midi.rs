//! `GeneralMidi` declares what it says: the nodes' shapes from the graph, the
//! wiring from renders (which send reaches the mix, what the fader takes with it).

use std::sync::Arc;
use tutti_buffers::MaxBlock;

use tutti_buffers::ChannelLayout;
use tutti_graph::NodeKey;
use tutti_midi_runtime::MidiKeys;
use tutti_nodes::{BusStripConfig, FreeverbConfig, ModDelayConfig};
use tutti_session::{
    GeneralMidi, Graph, InputPort, InstrumentDecl, IntoPatch, MainOutput, Mention, NodeMode,
    OutputPort, Session, WireStart,
};
use tutti_sf2::SoundFont;
use tutti_soundfont::SoundFontConfig;
use tutti_units::{Amplitude, SampleRate, Samples, Tail};

const RATE: SampleRate = SampleRate::SR_48K;

fn offline_session() -> Session {
    Session::builder()
        .sample_rate(RATE)
        .max_block(MaxBlock::of(Samples::new(128)))
        .build()
        .expect("an offline session builds")
}

/// The repository's test font, its first preset.
fn unit() -> SoundFontConfig {
    let path = tutti_fixtures::asset("soundfonts/TimGM6mb.sf2");
    let font = Arc::new(SoundFont::open(path.as_path()).expect("the test font parses"));
    SoundFontConfig::new(font).expect("a font with a playable preset")
}

/// The setup of `unit` under `"unit"`, `"chorus"`, `"reverb"` and `"strip"`, its
/// dry strip at `dry`, and its mix on the main output when `mixed`.
fn setup(
    unit: SoundFontConfig,
    dry: Amplitude,
    mixed: bool,
) -> impl IntoPatch<&'static str, Graph<f32>> {
    let setup = GeneralMidi::new(
        InstrumentDecl::new("unit", unit).initial_gain(dry),
        "chorus",
        "reverb",
        "strip",
    );
    (
        setup,
        mixed.then(|| Mention::new("strip").connect(MainOutput)),
    )
}

/// The node of the config `C` declared under `key`.
fn node<C: tutti_graph::NodeConfig<f32>>(session: &Session, key: &'static str) -> NodeKey {
    session.key::<C>(&key).expect("declared").erase()
}

/// The setup's nodes are the nodes it names, with the shapes the wiring needs:
/// the chorus stereo in and out, the reverb mono in and stereo out, the fader
/// stereo in and out (its sum is the graph's, so it is two inputs, not six), and
/// every wire it declares is made (none is left dormant).
#[test]
fn the_setup_declares_a_chorus_a_reverb_and_a_fader_of_the_right_widths() {
    let mut session = offline_session();
    let patched = session
        .patch(setup(unit(), Amplitude::UNITY, false))
        .expect("a SoundFont unit");
    assert!(patched.dormant.is_empty(), "{:?}", patched.dormant);
    let unit = node::<SoundFontConfig>(&session, "unit");
    let chorus = node::<ModDelayConfig>(&session, "chorus");
    let reverb = node::<FreeverbConfig>(&session, "reverb");
    let strip = node::<BusStripConfig>(&session, "strip");
    let graph = session.graph_ref();
    assert_eq!(graph.node_outputs(unit).unwrap(), 5);
    assert_eq!(
        (
            graph.node_inputs(chorus).unwrap(),
            graph.node_outputs(chorus).unwrap()
        ),
        (2, 2)
    );
    assert_eq!(
        (
            graph.node_inputs(reverb).unwrap(),
            graph.node_outputs(reverb).unwrap()
        ),
        (1, 2)
    );
    assert_eq!(
        (
            graph.node_inputs(strip).unwrap(),
            graph.node_outputs(strip).unwrap()
        ),
        (2, 2),
        "the fader"
    );
}

/// The peak of the mix of a setup whose dry strip is silent, with the chorus
/// send at `chorus` and the reverb send at `reverb` (CC 93 and CC 91), over the
/// blocks of a held note: only what passed an effect is left in it. The font
/// has no send of its own (its zone sets no effects-send generator), so a send
/// at 0 is silent.
fn wet_peak(chorus: u8, reverb: u8) -> f32 {
    use tutti_ump::{
        Address, CCNumber, Message, MidiChannel, MidiGroup, NoteNumber, NoteVelocity, U7, Ump,
        Voice1,
    };
    let mut session = offline_session();
    session
        .patch(setup(short_release_font(), Amplitude::SILENT, true))
        .expect("a SoundFont unit");
    let mut keys = session.take_keys(&"unit").expect("an instrument");
    let _ = session.update();
    for (controller, value) in [(93, chorus), (91, reverb)] {
        let message = Message::Midi1(
            Address {
                group: MidiGroup::FIRST,
                channel: MidiChannel::FIRST,
            },
            Voice1::ControlChange {
                controller: CCNumber::of(controller),
                value: U7::of(value),
            },
        );
        keys.push(tutti_session::Stamp::NextBlock, Ump::from(message))
            .expect("room");
    }
    keys.note_on(
        tutti_session::Stamp::NextBlock,
        MidiChannel::FIRST,
        NoteNumber::of(69),
        NoteVelocity::new(0xC800),
    )
    .expect("room");
    let mut peak = 0.0f32;
    for block in 0..200 {
        let p = peak_of_block(&mut session);
        if block >= 100 {
            peak = peak.max(p);
        }
    }
    peak
}

/// The sources of input `port` of `node`, sorted.
fn sources(session: &Session, node: NodeKey, port: usize) -> Vec<OutputPort> {
    let mut held = session
        .graph_ref()
        .sources(InputPort::new(node, port))
        .unwrap();
    held.sort();
    held
}

/// Each send goes to its effect, and each effect and the dry pair to the
/// fader's left and right inputs: the unit's outputs 2 and 3 are the chorus's
/// two inputs, 4 the reverb's one, and the fader's port 0 sums the dry strip's,
/// the chorus's and the reverb's left, port 1 their right (a set: the graph
/// sums it, in no order the test relies on). The dry strip carries the unit's
/// outputs 0 and 1.
#[test]
fn the_sends_feed_the_effects_and_the_effects_feed_the_fader() {
    let mut session = offline_session();
    session
        .patch(setup(unit(), Amplitude::UNITY, false))
        .expect("a SoundFont unit");
    let unit = node::<SoundFontConfig>(&session, "unit");
    let chorus = node::<ModDelayConfig>(&session, "chorus");
    let reverb = node::<FreeverbConfig>(&session, "reverb");
    let fader = node::<BusStripConfig>(&session, "strip");
    assert_eq!(sources(&session, chorus, 0), [OutputPort::new(unit, 2)]);
    assert_eq!(sources(&session, chorus, 1), [OutputPort::new(unit, 3)]);
    assert_eq!(sources(&session, reverb, 0), [OutputPort::new(unit, 4)]);
    for channel in [0, 1] {
        let held = sources(&session, fader, channel);
        let wet = [
            OutputPort::new(chorus, channel),
            OutputPort::new(reverb, channel),
        ];
        let dry: Vec<_> = held.iter().filter(|s| !wet.contains(s)).collect();
        assert_eq!(held.len(), 3, "fader input {channel}: {held:?}");
        assert!(wet.iter().all(|w| held.contains(w)), "{held:?}");
        let [dry] = dry[..] else {
            panic!("one dry source on fader input {channel}: {held:?}")
        };
        assert_eq!(dry.index(), channel, "the dry strip's own channel");
        assert_ne!(dry.node(), unit, "the dry pair passes the strip");
        assert_eq!(
            sources(&session, dry.node(), channel),
            [OutputPort::new(unit, channel)]
        );
    }
}

/// **Each send reaches the mix through its own effect.** With the dry strip
/// silent, a note whose chorus send is up (and reverb send down) is heard, one
/// whose reverb send is up (and chorus send down) is heard, and one with both
/// sends down is exact silence: the unit's outputs 3 and 4 feed the effects and
/// the effects feed the fader, and nothing else does.
#[test]
fn each_send_reaches_the_mix_through_its_own_effect() {
    assert!(wet_peak(127, 0) > 1e-4, "the chorus send is heard");
    assert!(wet_peak(0, 127) > 1e-4, "the reverb send is heard");
    assert_eq!(wet_peak(0, 0), 0.0, "no send, no wet path");
}

/// Nothing is wired to the graph's outputs: the mix is the host's to place, so
/// a second setup does not take the first's. A note through a setup whose mix
/// is not wired to the main output is silent there.
#[test]
fn the_setup_does_not_take_the_graphs_outputs() {
    let mut session = offline_session();
    session
        .patch(setup(unit(), Amplitude::UNITY, false))
        .expect("a SoundFont unit");
    let mut keys = session.take_keys(&"unit").expect("an instrument");
    let _ = session.update();
    keys.note_on(
        tutti_session::Stamp::NextBlock,
        tutti_ump::MidiChannel::FIRST,
        tutti_ump::NoteNumber::of(69),
        tutti_ump::NoteVelocity::new(0xC800),
    )
    .expect("room");
    for _ in 0..100 {
        assert_eq!(peak_of_block(&mut session), 0.0);
    }
}

/// Every stage declares its own tail, so an export keeps the release and then
/// the room: the unit's is the release alone, the chorus's the 5 ms of its
/// line, the reverb's the ceiling of its bank (the room at its largest, past 10 s at 48 kHz;
/// the room it holds is reported per block), and the fader's none (the graph's sum has no tail of its own).
#[test]
fn every_stage_declares_its_own_tail() {
    let mut session = offline_session();
    session
        .patch(setup(unit(), Amplitude::UNITY, false))
        .expect("a SoundFont unit");
    let _ = session.update();
    let graph = session.graph_ref();
    let frames = |node| match graph.node_tail(node).unwrap() {
        Tail::Finite(n) => n.get(),
        other => panic!("{node:?}: {other:?}"),
    };
    let seconds = |node| frames(node) as f64 / RATE.get();
    assert!(
        seconds(node::<SoundFontConfig>(&session, "unit")) > 50.0,
        "the longest release in the font"
    );
    assert_eq!(frames(node::<ModDelayConfig>(&session, "chorus")), 240);
    assert!(
        seconds(node::<FreeverbConfig>(&session, "reverb")) > 10.0,
        "the room at its largest"
    );
    assert_eq!(
        graph
            .node_tail(node::<BusStripConfig>(&session, "strip"))
            .unwrap(),
        Tail::None
    );
}

/// The ring-out of 3a holds against the per-node tails: a note let go through
/// the whole setup (unit, chorus, reverb, the fader's sum) is heard no later than the sum
/// of the tails along the path says, the unit's release, the longest of the
/// chorus's and reverb's, and no sooner than the release alone could end it (the
/// reverb rings on past the voice, so the room is in the figure).
///
/// The font is one zone with a 0.25 s release (-2400 timecents), the sends at
/// full level (CC 91 and CC 93 at 127) so both effects carry the note. "Heard"
/// is the last frame at or above 1e-4 (-80 dBFS) on either channel.
///
/// The unit's own tail is pinned by `tutti-soundfont`'s `ring_out` suite.
#[test]
fn a_note_through_the_setup_rings_out_within_the_summed_tails() {
    use tutti_buffers::InterleavedMut;
    use tutti_fixtures::sf2::{Inst, Preset, bytes, generator};
    use tutti_session::Stamp;
    use tutti_ump::{
        Address, CCNumber, Message, MidiChannel, MidiGroup, NoteNumber, NoteVelocity, U7, Ump,
        Voice1,
    };

    let font = Arc::new(
        SoundFont::open(bytes(
            &[Preset {
                name: "p",
                bank: 0,
                program: 0,
                zones: vec![(vec![], 0)],
            }],
            &[Inst {
                name: "i",
                zones: vec![vec![(generator::RELEASE_VOL_ENV, -2400)]],
            }],
        ))
        .expect("the built font parses"),
    );
    let config = SoundFontConfig::new(font).expect("a font with a playable preset");
    let mut session = offline_session();
    session
        .patch(setup(config, Amplitude::UNITY, true))
        .expect("a SoundFont unit");
    let mut keys = session.take_keys(&"unit").expect("an instrument");
    let _ = session.update();
    let tail = |node| match session.graph_ref().node_tail(node).unwrap() {
        Tail::Finite(n) => n.get(),
        other => panic!("{node:?}: {other:?}"),
    };
    let unit = node::<SoundFontConfig>(&session, "unit");
    let summed = tail(unit)
        + tail(node::<ModDelayConfig>(&session, "chorus"))
            .max(tail(node::<FreeverbConfig>(&session, "reverb")));
    let release = tail(unit);
    assert!(
        release > 11_000 && release < 13_000,
        "about 0.25 s: {release}"
    );

    let channel = MidiChannel::FIRST;
    for controller in [91, 93] {
        let message = Message::Midi1(
            Address {
                group: MidiGroup::FIRST,
                channel,
            },
            Voice1::ControlChange {
                controller: CCNumber::of(controller),
                value: U7::of(127),
            },
        );
        keys.push(Stamp::NextBlock, Ump::from(message))
            .expect("room");
    }
    keys.note_on(
        Stamp::NextBlock,
        channel,
        NoteNumber::of(69),
        NoteVelocity::new(0xC800),
    )
    .expect("room");
    let mut heard = Vec::new();
    let block = |session: &mut Session, heard: &mut Vec<f32>| {
        let mut buf = vec![0.0f32; 128 * 2];
        session.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
        let _ = session.update();
        heard.extend(buf.chunks(2).map(|f| f[0].abs().max(f[1].abs())));
    };
    while heard.len() < 48_000 {
        block(&mut session, &mut heard);
    }
    let off = heard.len();
    keys.note_off(Stamp::NextBlock, channel, NoteNumber::of(69))
        .expect("room");
    while heard.len() < off + summed + 20_000 {
        block(&mut session, &mut heard);
    }
    let last = heard.iter().rposition(|&s| s >= 1e-4).expect("it sounds") + 1;
    let rang = last - off;
    println!("RINGOUT through the setup: rang {rang} frames, summed tails {summed}");
    assert!(rang <= summed + 128, "rang {rang}, declared {summed}");
    assert!(
        rang > release,
        "the room rings on past the voice: {rang} vs {release}"
    );
}

/// The config of a font of one zone with a 0.25 s release.
fn short_release_font() -> SoundFontConfig {
    use tutti_fixtures::sf2::{Inst, Preset, bytes, generator};
    let font = Arc::new(
        SoundFont::open(bytes(
            &[Preset {
                name: "p",
                bank: 0,
                program: 0,
                zones: vec![(vec![], 0)],
            }],
            &[Inst {
                name: "i",
                zones: vec![vec![(generator::RELEASE_VOL_ENV, -2400)]],
            }],
        ))
        .expect("the built font parses"),
    );
    SoundFontConfig::new(font).expect("a font with a playable preset")
}

/// A setup on that font, its mix on the graph's outputs, and the unit's keys.
fn short_release_setup(dry: Amplitude) -> (Session, MidiKeys) {
    let mut session = offline_session();
    session
        .patch(setup(short_release_font(), dry, true))
        .expect("a SoundFont unit");
    let keys = session.take_keys(&"unit").expect("an instrument");
    let _ = session.update();
    (session, keys)
}

fn peak_of_block(session: &mut Session) -> f32 {
    use tutti_buffers::InterleavedMut;
    let mut buf = vec![0.0f32; 128 * 2];
    session.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
    let _ = session.update();
    buf.iter().fold(0.0f32, |m, s| m.max(s.abs()))
}

/// The fader after the sum takes the effects with it: after the dry note has
/// ended and only the reverb rings (heard, before the mute), muting the setup
/// makes the mix exact silence from the second block on (`NodeMode::Muted` on
/// `out()`). The instrument's own gain is the dry level and does not touch the
/// effects.
#[test]
fn muting_the_setup_silences_the_wet_path_too() {
    use tutti_ump::{
        Address, CCNumber, Message, MidiChannel, MidiGroup, NoteNumber, NoteVelocity, U7, Ump,
        Voice1,
    };
    let (mut session, mut keys) = short_release_setup(Amplitude::UNITY);
    let at = tutti_session::Stamp::NextBlock;
    let mut cc = |controller: u8| {
        let message = Message::Midi1(
            Address {
                group: MidiGroup::FIRST,
                channel: MidiChannel::FIRST,
            },
            Voice1::ControlChange {
                controller: CCNumber::of(controller),
                value: U7::of(127),
            },
        );
        keys.push(at, Ump::from(message)).expect("room");
    };
    cc(91);
    keys.note_on(
        at,
        MidiChannel::FIRST,
        NoteNumber::of(69),
        NoteVelocity::new(0xC800),
    )
    .expect("room");
    for _ in 0..200 {
        peak_of_block(&mut session);
    }
    keys.note_off(at, MidiChannel::FIRST, NoteNumber::of(69))
        .expect("room");
    // 0.25 s release is 12000 frames; the room rings past it.
    for _ in 0..(12_000 * 3 / 2 / 128) {
        peak_of_block(&mut session);
    }
    let wet = peak_of_block(&mut session);
    assert!(
        wet > 1e-4,
        "only the reverb is left, and it is heard: {wet}"
    );

    // The instrument's gain is the dry level: zero leaves the reverb heard.
    session
        .patch(setup(short_release_font(), Amplitude::SILENT, true))
        .expect("the dry level is a value");
    for _ in 0..2 {
        peak_of_block(&mut session);
    }
    assert!(
        peak_of_block(&mut session) > 1e-4,
        "the dry strip is not the fader"
    );

    let fader = session
        .key::<BusStripConfig>(&"strip")
        .expect("the fader is declared");
    session
        .set(fader.mode().to(NodeMode::Muted))
        .expect("the fader is in the graph");
    // The mode reaches the node with the update after the first block, and
    // its fade is two blocks.
    for _ in 0..3 {
        peak_of_block(&mut session);
    }
    for block in 0..8 {
        assert_eq!(peak_of_block(&mut session), 0.0, "muted, block {block}");
    }
}

/// A patch without the setup takes every node it declared out, and the graph
/// is as an empty session's: the unit, its queue and strip, the chorus, the
/// reverb and the fader are gone, and the node count is back to what it was.
#[test]
fn a_patch_without_the_setup_leaves_nothing() {
    let mut session = offline_session();
    let before = session.graph_ref().node_count();
    session
        .patch(setup(unit(), Amplitude::UNITY, true))
        .expect("a SoundFont unit");
    assert!(session.graph_ref().node_count() > before);
    let patched = session
        .patch(Option::<GeneralMidi<&'static str>>::None)
        .expect("an empty patch");
    let mut removed = patched.removed;
    removed.sort_unstable();
    assert_eq!(removed, ["chorus", "reverb", "strip", "unit"]);
    assert_eq!(session.graph_ref().node_count(), before);
}
