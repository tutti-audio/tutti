//! A SoundFont voice, driven by MIDI through the session: the whole chain
//! rendered, so a break anywhere between the declaration and the speaker
//! fails it.
//!
//! Every other MIDI
//! test asserts on the plumbing (`midi.rs`' stand-in synth logs the events
//! at its port, `general_midi.rs` reads the topology); these render a real
//! `SoundFontUnit` through the graph and measure the output.
//!
//! The `.sf2` is committed at `assets/soundfonts/TimGM6mb.sf2`, so a missing
//! one fails with the resolved path rather than skipping.
//!
//! The clip tests roll the transport from beat 0 at 120 BPM (24 000 frames a
//! beat); the property is that a note sounds on its beat and not before.

use std::sync::Arc;
use tutti_buffers::MaxBlock;
use tutti_fixtures::signal::rms;

use crate::common::{note, play};

use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_fixtures::midi;
use tutti_session::{
    Graph, IntoPatch, MainOutput, Mention, MidiRouteRule, MidiRoutes, NodeDecl, Session,
    SessionBuilder, Stamp, WireStart as _, Wires,
};
use tutti_sf2::SoundFont;
use tutti_soundfont::SoundFontConfig;
use tutti_ump::MidiChannel;
use tutti_units::{Beat, BeatDuration, SampleRate, Samples};

const RATE: SampleRate = SampleRate::SR_48K;

/// The repo's test soundfont, panicking with the resolved path when it is
/// missing (it is committed, so that is a broken checkout).
fn soundfont() -> Arc<SoundFont> {
    let path = tutti_fixtures::asset("soundfonts/TimGM6mb.sf2");
    Arc::new(
        SoundFont::open(path.as_path())
            .unwrap_or_else(|e| panic!("test soundfont at {} does not load: {e}", path.display())),
    )
}

/// An offline stereo session with a SoundFont synth on the outputs.
fn rig() -> (Session, &'static str) {
    rig_over(Session::builder(), None::<MidiRoutes<&'static str>>)
}

/// A session built from `builder` with a SoundFont synth on the outputs, and
/// `routes` declared with it.
fn rig_over(
    builder: SessionBuilder,
    routes: impl IntoPatch<&'static str, Graph>,
) -> (Session, &'static str) {
    let mut s = builder
        .sample_rate(RATE)
        .max_block(MaxBlock::of(Samples::new(128)))
        .build()
        .expect("builds");
    // The dry pair; the unit's other outputs are sends.
    s.patch((
        routes,
        (
            NodeDecl::new(
                "synth",
                SoundFontConfig::new(soundfont()).expect("a font with a playable preset"),
            ),
            NodeDecl::new(
                "ears",
                tutti_graph_node::ForkByClone(tutti_nodes::testing::Through::new(
                    ChannelLayout::STEREO,
                )),
            ),
            Mention::new("synth")
                .output(0)
                .connect(Mention::new("ears").input(0)),
            Mention::new("synth")
                .output(1)
                .connect(Mention::new("ears").input(1)),
            Mention::new("ears").connect(MainOutput).unfaded(),
        ),
    ))
    .expect("patches");
    let _ = s.update();
    (s, "synth")
}

/// `frames` frames from the session, in 128-frame blocks.
fn render(s: &mut Session, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    let mut buf = vec![0.0f32; 128 * 2];
    for _ in 0..frames.div_ceil(128) {
        s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
        out.extend_from_slice(&buf);
    }
    out.truncate(frames * 2);
    out
}

/// **A declared note makes sound.** The end-to-end claim: `Midi::play_clip`
/// → clip node → event edge → engine beat→offset → SoundFont player →
/// samples. Silence here means a break anywhere along it.
#[test]
fn a_declared_note_produces_audio() {
    let (mut s, synth) = rig();
    s.midi()
        .play_clip(
            &synth,
            Beat::new(0.0),
            note(60, u16::MAX, Beat::new(0.0), BeatDuration::new(2.0)),
        )
        .expect("a synth takes a clip");
    let _ = s.update();
    play(&s);

    // Half a second at 120 BPM covers the note-on comfortably.
    let level = rms(&render(&mut s, 24_000));
    assert!(
        level > 1e-4,
        "a declared note must reach the speakers, got RMS {level}"
    );
}

/// **Silence before the note, sound after**: the scheduling is real, not a
/// note that fires the instant the clip is installed. Without this, "it made
/// noise" would pass equally for a source that ignored the beat entirely.
///
/// The clip's note is on beat 4 (frame 96 000 at 120 BPM / 48 kHz): the
/// first 4 000 frames are silent, and the 12 000 after the beat sound.
#[test]
fn the_note_waits_for_its_beat() {
    let (mut s, synth) = rig();
    s.midi()
        .play_clip(
            &synth,
            Beat::new(0.0),
            note(60, u16::MAX, Beat::new(4.0), BeatDuration::new(4.0)),
        )
        .expect("a synth takes a clip");
    let _ = s.update();
    play(&s);

    // Still well before beat 4.
    let before = rms(&render(&mut s, 4_000));
    // Roll up to the note, and render across it.
    render(&mut s, 96_000 - 4_000);
    let after = rms(&render(&mut s, 12_000));

    assert!(
        before < 1e-5,
        "nothing should sound before the note's beat, got RMS {before}"
    );
    assert!(
        after > 1e-4,
        "the note should sound once its beat arrives: {before} then {after}"
    );
}

/// **Live preview still reaches a synth that has a clip installed**: the
/// live input's queue node and the clip node both feed its event input,
/// merged by frame.
///
/// The clip is silent in this window by construction; `the_note_waits_for_its_beat`
/// covers it.
#[test]
fn preview_still_sounds_under_an_installed_clip() {
    let (mut s, synth) = rig();
    // A clip whose first note is far in the future, so anything audible in
    // the next quarter-second can only be the preview.
    s.midi()
        .play_clip(
            &synth,
            Beat::new(0.0),
            note(60, u16::MAX, Beat::new(100.0), BeatDuration::new(1.0)),
        )
        .expect("a synth takes a clip");
    let _ = s.update();
    play(&s);

    let quiet = rms(&render(&mut s, 6_000));
    assert!(
        quiet < 1e-5,
        "the clip's note is far away; expected silence"
    );

    // A live input on the synth, then a live note, as a keyboard sends it.
    let mut live = s.midi().input(&synth).expect("a synth takes a live input");
    let _ = s.update();
    live.push(
        Stamp::NextBlock,
        midi::note_on(MidiChannel::FIRST, 67, 0xFFFF),
    )
    .unwrap();

    let previewed = rms(&render(&mut s, 12_000));
    assert!(
        previewed > 1e-4,
        "live preview must still sound while a clip is installed, got RMS {previewed}"
    );
}

/// How loud a note on channel 2 of a hardware device sounds, with a rule
/// routing `channel` of every input to the synth: the input port's node feeds
/// the synth's event input, rendered through the graph.
#[cfg(feature = "midi-hardware")]
fn routed_level(channel: MidiChannel) -> f64 {
    use crate::common::{OpenPorts as _, next_block};
    use tutti_midi_device::EndpointId;
    use tutti_midi_hardware::test_support::{FakeBackend, persistent_endpoint};
    let (backend, fake) =
        FakeBackend::build_with(vec![persistent_endpoint(1, "Keys")], vec![], usize::MAX);
    let builder = Session::builder()
        .midi_hardware_over(backend, tutti_midi_hardware::MidiHardwareConfig::new());
    let routes = MidiRoutes::every_input().rule(MidiRouteRule::new().channel(channel).to("synth"));
    let (mut s, _) = rig_over(builder, routes);
    let keys = s.midi().devices().remove(0);
    let _port = s.open_input(keys).expect("opens");
    let _ = s.update();
    // The first blocks publish the clock the device's thread places arrivals by.
    render(&mut s, 512);
    assert!(fake.send_input(
        EndpointId::from_raw(1),
        midi::note_on(MidiChannel::of(1), 60, u16::MAX),
        next_block()
    ));
    rms(&render(&mut s, 12_000))
}

/// **A note from the hardware MIDI input, routed by a rule, sounds**, and one
/// on a channel no rule routes does not.
#[cfg(feature = "midi-hardware")]
#[test]
fn a_routed_hardware_note_sounds() {
    let level = routed_level(MidiChannel::of(1));
    assert!(
        level > 1e-4,
        "a note routed to the synth must sound, got RMS {level}"
    );
    let other = routed_level(MidiChannel::of(5));
    assert!(
        other < 1e-6,
        "a note on an unrouted channel must not, got RMS {other}"
    );
}
