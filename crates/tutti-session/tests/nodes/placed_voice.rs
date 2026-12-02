//! A placed voice declared in a patch: where it starts, how loud and how wide.

use crate::offline::offline_48k;
use std::sync::Arc;
use tutti_buffers::ChannelLayout;
use tutti_buffers::Interleaved;
use tutti_buffers::InterleavedMut;
use tutti_graph::NodeKey;
use tutti_sampler::{MemorySourceConfig, Placed, VoiceNodeConfig, VoiceWindow};
use tutti_session::{MainOutput, NodeDecl, OutputPort, Session};
use tutti_units::{Amplitude, Beat, SampleRate};

const RATE: f64 = 48_000.0;

/// One second of a constant mono wave.
fn level(value: f32) -> tutti_buffers::Wave {
    let mut wave = tutti_buffers::Wave::new(1, SampleRate::of(RATE));
    for _ in 0..RATE as usize {
        wave.append(Interleaved::new(&[value], wave.layout()).unwrap())
            .unwrap();
    }
    wave
}

/// `frames` stereo frames of the session, the transport rolling.
fn run(s: &mut Session, frames: usize) -> Vec<f32> {
    s.play().expect("room");
    let mut out = Vec::new();
    let mut buf = vec![0.0f32; 512 * 2];
    while out.len() < frames * 2 {
        s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
        out.extend_from_slice(&buf);
    }
    out.truncate(frames * 2);
    out
}

fn wire(s: &mut Session, clip: NodeKey) {
    for port in 0..2 {
        s.graph()
            .set_sources(MainOutput::channel(port), [OutputPort::new(clip, port)])
            .unwrap();
    }
}

/// A placed voice of the mono level wave from beat `at`, `gain` loud, `channels` wide,
/// declared in `s` and wired to both main channels.
fn declare(s: &mut Session, at: f64, gain: f64, channels: ChannelLayout) -> NodeKey {
    let source = MemorySourceConfig::new(Arc::new(level(0.5)), channels)
        .expect("a placeable wave")
        .window(VoiceWindow::from(Beat::new(at)))
        .gain(Amplitude::new(gain));
    let config = VoiceNodeConfig::placed(source).expect("a finite gain");
    s.patch(NodeDecl::new("voice", config)).expect("declares");
    s.key::<VoiceNodeConfig<f32, Placed>>(&"voice")
        .expect("declared")
        .erase()
}

/// **A placed voice is silent until its beat and plays its wave from it.** At 120 BPM
/// beat 1 is frame 24 000: the output is exactly zero before it, and holds
/// the wave's level (scaled by the voice's gain) on both channels from it.
#[test]
fn a_placed_voice_starts_on_its_beat_at_its_gain() {
    let mut s = offline_48k();
    let voice = declare(&mut s, 1.0, 0.5, ChannelLayout::STEREO);
    wire(&mut s, voice);
    let _ = s.update();
    let out = run(&mut s, 40_000);
    assert!(out[..2 * 24_000].iter().all(|&x| x == 0.0), "silent before");
    let after = out[2 * 24_000 + 2];
    assert!(after > 0.0, "audible from the beat");
    let first = out.iter().position(|&x| x != 0.0).expect("it plays") / 2;
    assert_eq!(first, 24_000, "on the frame of beat 1");
    // The gain is a scalar on the wave's level: half of the unscaled.
    let mut full = offline_48k();
    let whole = declare(&mut full, 1.0, 1.0, ChannelLayout::STEREO);
    wire(&mut full, whole);
    let _ = full.update();
    let unscaled = run(&mut full, 40_000)[2 * 24_000 + 2];
    assert!(
        (after - unscaled * 0.5).abs() < 1e-6,
        "{after} vs {unscaled}"
    );
}

/// **A placed voice is as wide as its config's width**: a mono wave placed at mono is a
/// one-output node, the same wave placed at stereo a two-output one.
#[test]
fn a_placed_voice_is_as_wide_as_its_config() {
    for (channels, outputs) in [(ChannelLayout::MONO, 1), (ChannelLayout::STEREO, 2)] {
        let mut s = offline_48k();
        let voice = declare(&mut s, 0.0, 1.0, channels);
        let width = s.graph().node_buses(voice).expect("in the graph").1.width();
        assert_eq!(width, outputs);
    }
}
