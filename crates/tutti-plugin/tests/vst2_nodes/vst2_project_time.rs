//! **A hosted plugin's project time is the lent tempo map's seconds at the
//! beat it is told**, through a real engine over the VST2 test plugin: the
//! engine renders a seek, a roll, a loop wrap and a stop over a stepped map,
//! and `samplePos` (what `audioMasterGetTime` answered on the block's call,
//! recorded by the plugin) is checked against the map's own figures.

#![cfg(feature = "vst2")]

use crate::vst2_in_process_transport::{
    SAMPLE_RATE, load_over, lock_probe, read_capture, reset_probe,
};
use tutti_buffers::{ChannelLayout, InterleavedMut, MaxBlock};
use tutti_engine::Engine;
use tutti_graph::{Editor, OutputPort, PortSource, testing::WireDeclared};
use tutti_graph_node::{NodeKey, Prepare};
use tutti_music::LoopRange;
use tutti_tempo::{TempoMap, TempoPoint, Transition};
use tutti_timeline::{LoopEdit, MotionCommand, Transport};
use tutti_units::{At, Beat, Bpm, SampleRate, Samples};

const BLOCK: usize = 64;

/// A plugin node over `map`, in a real engine at 48 kHz, and the transport
/// that drives it.
fn engine_over(map: TempoMap) -> (Engine, Transport, tutti_plugin_host::PluginHandle) {
    let transport = Transport::new(SampleRate::SR_48K);
    transport.settings().set_tempo_map(map);
    let (node, handle) = load_over(transport.settings().tempo_reader());
    let (mut ed, exec) = Editor::new(Prepare::new(
        SampleRate::SR_48K,
        MaxBlock::of(Samples::new(BLOCK)),
    ));
    let key = NodeKey(1);
    ed.insert(key, "plugin", node);
    ed.wire_declared_outputs(vec![PortSource::Node(OutputPort::new(key, 0))])
        .expect("wires");
    ed.commit().expect("the graph compiles");
    let engine = Engine::new(&transport, &mut ed, exec).expect("the engine builds");
    (engine, transport, handle)
}

/// One block through `engine`; what the plugin was told on it: `(beat,
/// samplePos)`.
fn block(engine: &Engine) -> (f64, f64) {
    let mut buf = vec![0.0f32; BLOCK];
    engine.process(&mut InterleavedMut::new(&mut buf, ChannelLayout::MONO).unwrap());
    let cap = read_capture();
    assert!(cap.time_info_present, "the plugin was answered");
    (cap.time_ppq_pos, cap.time_sample_pos)
}

/// 120 BPM on beats `[0, 4)`, then 60.
fn two_steps() -> TempoMap {
    let step = |beat: f64, bpm: f64| TempoPoint {
        beat: Beat::new(beat),
        tempo: Bpm::of(bpm),
        transition: Transition::Step,
    };
    TempoMap::new([step(0.0, 120.0), step(4.0, 60.0)]).expect("a map")
}

/// Seconds at `beat` over [`two_steps`]: half a second a beat to beat 4, then a
/// second a beat.
fn two_steps_seconds(beat: f64) -> f64 {
    if beat < 4.0 {
        beat * 0.5
    } else {
        2.0 + (beat - 4.0)
    }
}

/// **A seek, a roll, a loop wrap and a stop are each told the map's seconds
/// at the beat.** A seek to beat 6 is 4 s (192 000 frames), where counting
/// frames played since beat 0 at the tempo in force would say 144 000; the
/// next block is 64 frames on; a loop over `[3.5, 4.5)` entered at beat 4.4
/// wraps back into the 120 BPM segment, and every block's time is the stepped
/// map's at its beat; a stop holds the time it stopped at.
#[test]
fn a_live_engine_tells_the_plugin_the_maps_seconds_through_seek_wrap_and_stop() {
    let _lock = lock_probe();
    reset_probe();
    let (engine, transport, handle) = engine_over(two_steps());

    transport
        .motion()
        .send(MotionCommand::play_from(Beat::new(6.0)))
        .expect("room");
    assert_eq!(block(&engine), (6.0, 192_000.0), "the seek");
    let (beat, pos) = block(&engine);
    assert_eq!((beat, pos), (6.0 + 64.0 / 48_000.0, 192_064.0), "the roll");

    // The loop wraps once the playhead passes beat 4.5, from the 60 BPM
    // segment back to 3.5 in the 120 BPM one.
    transport
        .motion()
        .schedule(
            At::NextBlock,
            LoopEdit::over(LoopRange::new(Beat::new(3.5), Beat::new(4.5)).expect("a loop")),
        )
        .expect("room");
    transport
        .motion()
        .send(MotionCommand::play_from(Beat::new(4.4)))
        .expect("room");
    let mut last = f64::NEG_INFINITY;
    let mut wrapped = false;
    for i in 0..120 {
        let (beat, pos) = block(&engine);
        wrapped |= beat < last;
        last = beat;
        let want = (two_steps_seconds(beat) * SAMPLE_RATE).round();
        assert!(
            (pos - want).abs() <= 1.0,
            "block {i}: beat {beat}, {pos}, want {want}"
        );
    }
    assert!(wrapped, "the loop wrapped inside the run");

    transport
        .motion()
        .send(MotionCommand::stop_unfaded())
        .expect("room");
    let (beat, held) = block(&engine);
    assert_eq!(held, (two_steps_seconds(beat) * SAMPLE_RATE).round());
    assert_eq!(block(&engine), (beat, held), "a stopped transport holds");
    drop(handle);
}

/// **The engine and the plugin read one clock**: on a constant 93 BPM map the
/// playhead's seconds at a block's first frame are the seconds the plugin is
/// told for it, `samplePos / rate`, to within the rounding to a frame.
#[test]
fn the_engines_playhead_seconds_are_the_seconds_the_plugin_is_told() {
    let _lock = lock_probe();
    reset_probe();
    let (engine, transport, handle) =
        engine_over(TempoMap::constant(Bpm::of(93.0)).expect("a tempo"));
    transport
        .motion()
        .send(MotionCommand::play_from(Beat::new(5.0)))
        .expect("room");
    for i in 0..8 {
        let (_, pos) = block(&engine);
        let head = engine.block_clock().playhead();
        assert!(
            (head.seconds().get() - pos / SAMPLE_RATE).abs() <= 0.5 / SAMPLE_RATE + 1e-9,
            "block {i}: playhead {}, told {}",
            head.seconds().get(),
            pos / SAMPLE_RATE
        );
    }
    drop(handle);
}
