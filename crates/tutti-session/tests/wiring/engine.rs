//! The engine an offline session builds, rendered through declared nodes: a
//! sampler voice in time, the load and block counts, the output meter and the
//! taps, a re-rate, and what the device can take. (The click the builder
//! inserts is a session-owned node, tested in `session::click_tests`.)
//!
//! Each test stands on analytic figures (the tone a dry voice reads, a pitched
//! voice's fifth up) and on what needs no oracle (a voice's render at two
//! block sizes, which a voice's frames do not depend on). No test pins a past
//! render.

#[cfg(feature = "export")]
use crate::bounced::{bounced, first_frames};
use crate::committed::committed;
use crate::offline::offline_48k;
use std::sync::Arc;
use tutti_buffers::Interleaved;
use tutti_buffers::MaxBlock;
#[cfg(feature = "export")]
use tutti_fixtures::WavePlanes;
use tutti_graph_node::ForkByClone;

use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_graph::TapAlign;
use tutti_nodes::testing::Const;
use tutti_session::{
    CloseError, Graph, IntoPatch, KeyError, MainOutput, Mention, MissingSource, NodeDecl, Session,
    TapEndError, WireStart as _, Wires,
};
use tutti_timeline::MotionCommand;
use tutti_units::{Beat, SampleRate, Samples};

const RATE: f64 = 48_000.0;

/// `config` declared under "src" and wired, unfaded, to the main output.
fn to_main<C>(config: C) -> impl IntoPatch<&'static str, Graph>
where
    NodeDecl<&'static str, C>: IntoPatch<&'static str, Graph>,
{
    (
        NodeDecl::new("src", config),
        Mention::new("src").connect(MainOutput).unfaded(),
    )
}

/// A mono constant `level`, declared under "src" and wired to the main output:
/// both channels read it.
fn level(level: f32) -> impl IntoPatch<&'static str, Graph> {
    to_main(ForkByClone(Const::mono(level)))
}

/// `frames` stereo frames of `s` in `block`-frame device blocks, the
/// transport rolling from the first block.
fn run(s: &mut Session, block: usize, frames: usize) -> Vec<f32> {
    s.transport_handle().play().expect("room");
    let mut out = Vec::with_capacity(frames * 2);
    let mut buf = vec![0.0f32; block * 2];
    for _ in 0..frames.div_ceil(block) {
        s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
        out.extend_from_slice(&buf);
    }
    out.truncate(frames * 2);
    out
}

/// **The transport converts at the session's rate.** Its rate is not the
/// graph's: the engine's clock steps the beat at the graph's rate whatever
/// the transport holds, so the click above cannot see it. What reads it is
/// the conversion a host schedules against (a beat's frame, a time in
/// frames). At 120 BPM and 48 kHz a beat is 24 000 frames; a transport left
/// at its 44.1 kHz default would say 22 050.
#[test]
fn the_transport_converts_at_the_sessions_rate() {
    let s = offline_48k();
    assert_eq!(s.sample_rate(), SampleRate::of(RATE));
    let beat = (crate::tempo::effective(&s))
        .view(s.sample_rate())
        .frame_at_or_after(Beat::new(1.0));
    assert_eq!(beat.get(), 24_000, "one beat at 120 BPM and 48 kHz");
}

// ---- a clip reader through the builder's engine ---------------------------

/// The tone's frame `i`: 440 Hz at `RATE`.
fn tone_at(i: usize) -> f32 {
    (std::f32::consts::TAU * 440.0 * i as f32 / RATE as f32).sin()
}

/// One sampler voice on a second of the tone, placed at beat 0 and pitched
/// by `cents`. It reads the transport from its blocks' `Env`.
fn voice(cents: f64) -> tutti_sampler::VoicePoolConfig<f32> {
    use tutti_sampler::testing::placed_config;
    use tutti_sampler::{SlotId, VoiceNodeConfig, VoicePoolConfig, VoiceWindow};
    let mut wave = tutti_buffers::Wave::new(1, SampleRate::of(RATE));
    for i in 0..RATE as usize {
        wave.append(Interleaved::new(&[tone_at(i)], wave.layout()).unwrap())
            .unwrap();
    }
    let source = placed_config(
        Arc::new(wave),
        VoiceWindow::from(tutti_units::Beat::new(0.0)),
    );
    let row = VoiceNodeConfig::placed(source)
        .expect("a finite gain and a nonempty width")
        .pitch(tutti_units::Cents::new(cents));
    let config = VoicePoolConfig::new(ChannelLayout::STEREO).expect("a stereo pool");
    config.row(SlotId(1), row).expect("a row in the table")
}

/// An offline session with one sampler voice ([`voice`]) on both main
/// outputs, the transport rolling from the first block: `frames` stereo
/// frames in `block`-frame device blocks.
fn render_voice(cents: f64, frames: usize, block: usize) -> Vec<f32> {
    let mut s = offline_48k();
    s.patch(to_main(voice(cents))).expect("patches");
    let _ = s.update();
    run(&mut s, block, frames)
}

/// **A sampler voice plays in time through the builder's engine**, at
/// `block`-frame device blocks with a rolling transport: the dry voice is
/// the tone it plays, to the bit, on both channels; the voice a fifth up
/// is a fifth up and renders the same bits as at 64-frame blocks.
fn a_voice_plays_in_time(block: usize) {
    let frames = 24_000;
    // The dry voice is pinned to the tone itself, the pitched one to its
    // fifth up and to its render at 64-frame blocks.
    for cents in [0.0f64, 700.0] {
        let rendered = render_voice(cents, frames, block);
        let peak = rendered.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.5, "{block}-frame blocks, {cents} cents: silent");
        if cents == 0.0 {
            for (i, s) in rendered.as_chunks::<2>().0.iter().enumerate() {
                let want = tone_at(i).to_bits();
                assert!(
                    s[0].to_bits() == want && s[1].to_bits() == want,
                    "{block}-frame blocks: frame {i} read {s:?}, the tone is {}",
                    tone_at(i)
                );
            }
        } else {
            // A fifth up from 440 Hz is
            // 440 · 2^(7/12) ≈ 659.26 Hz. Past the vocoder's first few
            // thousand frames, within 1% (a semitone is 6%).
            let left: Vec<f32> = rendered.iter().step_by(2).copied().collect();
            let want = 440.0 * 2f64.powf(7.0 / 12.0);
            let got = dominant_frequency(&left, 4_096);
            assert!(
                (got - want).abs() < want * 1e-2,
                "{block}-frame blocks: {got} Hz, a fifth up is {want} Hz"
            );
            let by64 = render_voice(cents, frames, 64);
            if let Some(i) = by64
                .iter()
                .zip(&rendered)
                .position(|(a, b)| a.to_bits() != b.to_bits())
            {
                panic!(
                    "{block}-frame blocks, {cents} cents: parts from 64-frame blocks at \
                     frame {} (channel {}): {} vs {}",
                    i / 2,
                    i % 2,
                    rendered[i],
                    by64[i]
                );
            }
        }
    }
}

#[test]
fn a_voice_plays_in_time_at_every_device_block_size() {
    for block in [256, 512] {
        a_voice_plays_in_time(block);
    }
}

/// The dominant frequency of `x[from..]` between 500 and 900 Hz: the peak
/// of its Hann-windowed spectrum, scanned in quarter-hertz steps. A
/// tolerance check on it is portable (a last-ulp libm difference moves no
/// peak).
fn dominant_frequency(x: &[f32], from: usize) -> f64 {
    use std::f64::consts::TAU;
    let w = &x[from..];
    let n = w.len() as f64;
    let power = |f: f64| {
        let (re, im) = w
            .iter()
            .enumerate()
            .fold((0.0f64, 0.0f64), |(re, im), (i, &s)| {
                let hann = 0.5 - 0.5 * (TAU * i as f64 / n).cos();
                let phase = TAU * f * i as f64 / RATE;
                (
                    re + f64::from(s) * hann * phase.cos(),
                    im - f64::from(s) * hann * phase.sin(),
                )
            });
        re * re + im * im
    };
    (0..1_600)
        .map(|quarter| 500.0 + f64::from(quarter) * 0.25)
        .map(|f| (f, power(f)))
        .fold(
            (0.0, 0.0),
            |best, now| if now.1 > best.1 { now } else { best },
        )
        .0
}

/// An offline session's [`Session::render`] feeds its load and block counts,
/// one block per call.
#[test]
fn an_offline_render_feeds_the_load_and_the_block_counts() {
    let mut s = offline_48k();
    let mut block = vec![0.0f32; 128 * 2];
    for _ in 0..4 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    }
    assert_eq!(s.blocks().get().blocks, 4);
    let mean = s.load().get().get();
    assert!(mean > 0.0, "a render takes some time");
}

/// A session's main output meter is an op in its plan, declared and on from the
/// build: [`Session::render`] feeds it as a device callback would.
#[test]
fn an_offline_render_feeds_the_main_output_meter() {
    let mut s = offline_48k();
    let mut meter = s.take_main_output_meter().expect("declared at the build");
    s.patch(level(0.5)).unwrap();
    let _ = s.update();
    let mut block = vec![0.0f32; 128 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    let r = meter.read();
    assert!((r[0].peak.get() - 0.5).abs() < 1e-6, "{r:?}");
    assert!((r[1].rms.get() - 0.5).abs() < 1e-6, "{r:?}");
    assert_eq!(r[0].frames, Samples::new(128));
}

/// Opening a tap or a meter on an end the session lacks is refused, with the
/// end named, and opens nothing: an undeclared key is `KeyError::Undeclared`,
/// a port its node lacks is `MissingSource::Port`. A node declared since the
/// last update is accepted (the edited graph is what is checked).
#[test]
fn opening_a_tap_or_meter_on_a_missing_source_is_refused() {
    let mut s = offline_48k();
    s.patch(level(0.5)).unwrap();
    assert_eq!(
        s.open_meter(&[Mention::new("ghost").output(0)], TapAlign::Raw)
            .err(),
        Some(TapEndError::Key(KeyError::Undeclared("ghost")))
    );
    let missing = s
        .open_tap(
            &[Mention::new("src").output(1)],
            tutti_graph::TapOptions::new(Samples::new(64)).align(TapAlign::Raw),
        )
        .err();
    assert!(
        matches!(
            missing,
            Some(TapEndError::Missing(MissingSource::Port {
                port: 1,
                width: 1,
                ..
            }))
        ),
        "{missing:?}"
    );
    s.open_meter(&[Mention::new("src").output(0)], TapAlign::Raw)
        .expect("it exists, uncommitted");
    s.open_main_output_tap(Samples::new(64))
        .expect("the outputs exist");
}

/// A track meter declared on a node's port reads that node; a second meter on
/// the same port is its own consumer; and removing a node leaves the channel
/// on silence while the graph still commits.
#[test]
fn a_track_meter_reads_a_nodes_port_and_goes_with_the_node() {
    let mut s = offline_48k();
    let patch = |with_b: bool| {
        (
            NodeDecl::new("a", ForkByClone(Const::mono(0.5))),
            with_b.then(|| NodeDecl::new("b", ForkByClone(Const::mono(0.25)))),
            Mention::new("a").connect(MainOutput).unfaded(),
        )
    };
    s.patch(patch(true)).unwrap();
    // The meters are the only edit of the second update.
    let _ = s.update();
    let mut track = s
        .open_meter(&[Mention::new("a").output(0)], TapAlign::Raw)
        .expect("the sources exist");
    let mut other = s
        .open_meter(
            &[Mention::new("a").output(0), Mention::new("b").output(0)],
            TapAlign::Raw,
        )
        .expect("the sources exist");
    track.enable();
    other.enable();
    let _ = s.update();
    let mut block = vec![0.0f32; 64 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    assert_eq!(track.channels(), 1);
    assert_eq!(track.read()[0].peak.get(), 0.5);
    let o = other.read();
    assert_eq!((o[0].peak.get(), o[1].peak.get()), (0.5, 0.25));

    s.patch(patch(false)).unwrap();
    let _ = s.update();
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    let o = other.read();
    assert_eq!((o[0].peak.get(), o[1].peak.get()), (0.5, 0.0));
}

/// A dropped meter reader is closed by the `Reclaim` phase: the meter's op
/// leaves the plan at the commit after it, and the main output meter's (held by
/// the session) stays.
#[test]
fn a_dropped_meter_reader_leaves_the_plan_at_the_reclaim_phase() {
    let mut s = offline_48k();
    s.patch(level(0.5)).unwrap();
    let _ = s.update();
    let track = s
        .open_meter(&[Mention::new("src").output(0)], TapAlign::Raw)
        .expect("the sources exist");
    assert_eq!(committed(&s.update()), 1, "the meter's plan");
    drop(track);
    assert_eq!(
        committed(&s.update()),
        0,
        "the reclaim of this update closed it; the plan is the next commit's"
    );
    assert_eq!(committed(&s.update()), 1, "the meter's op left the plan");
    assert_eq!(committed(&s.update()), 0, "and nothing more");
}

/// Closing a meter takes its op out of the next plan now, with the reader
/// still held; closing it again, or one never opened, names the meter that
/// is not open, and a dropped reader's meter (closed by the `Reclaim` phase)
/// is not open either.
#[test]
fn closing_a_meter_names_one_that_is_not_open() {
    let mut s = offline_48k();
    s.patch(level(0.5)).unwrap();
    let _ = s.update();
    let end = [Mention::new("src").output(0)];
    let track = s
        .open_meter(&end, TapAlign::Raw)
        .expect("the sources exist");
    let _ = s.update();

    s.close_meter(track.id()).unwrap();
    assert_eq!(
        s.close_meter(track.id()),
        Err(CloseError::Meter(track.id())),
        "closed already"
    );
    assert_eq!(
        committed(&s.update()),
        1,
        "the track's op left with the close"
    );

    let dropped = s
        .open_meter(&end, TapAlign::Raw)
        .expect("the sources exist");
    let id = dropped.id();
    let _ = s.update();
    drop(dropped);
    let _ = s.update();
    assert_eq!(
        s.close_meter(id),
        Err(CloseError::Meter(id)),
        "the reclaim of the update closed it"
    );
}

/// Closing the heard tap with none opened, or twice, is a no-op.
#[test]
fn closing_the_heard_tap_with_none_open_is_a_no_op() {
    let mut s = offline_48k();
    // None was opened.
    s.close_heard_tap();
    let tap = s.open_heard_tap(Samples::new(64));
    s.close_heard_tap();
    // Closed already.
    s.close_heard_tap();
    let mut block = vec![0.0f32; 64 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    assert_eq!(tap.available(), Samples::new(0), "closed before it wrote");
    drop(tap);
}

/// A tap on an offline session's outputs is fed by [`Session::render`]: a
/// 64-frame block leaves 64 frames in the tap, each the output's analytic
/// value (a constant 0.5 on the left, silence on the right), in order.
#[test]
fn an_offline_render_feeds_an_output_tap() {
    let mut s = offline_48k();
    s.patch(to_main(ForkByClone(Const::frame(&[0.5, 0.0]))))
        .unwrap();
    // The tap is the only edit of the second update.
    let _ = s.update();
    let mut tap = s
        .open_main_output_tap(Samples::new(1_024))
        .expect("the sources exist")
        .into_reader();
    assert_eq!(tap.width(), 2);
    let _ = s.update();
    let mut block = vec![0.0f32; 64 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());

    assert_eq!(tap.available(), Samples::new(64));
    let mut got = vec![f32::NAN; 64 * 2];
    let layout = tap.layout();
    assert_eq!(
        tap.pop_into(InterleavedMut::new(&mut got, layout).unwrap())
            .unwrap(),
        Samples::new(64)
    );
    assert!(
        got.as_chunks::<2>().0.iter().all(|f| *f == [0.5, 0.0]),
        "{got:?}"
    );
    assert_eq!(tap.take_lost(), Samples::new(0));
}

/// An output tap follows the outputs when they are re-wired: lane 0 reads
/// the new source from the next commit on.
#[test]
fn an_output_tap_follows_a_rewired_output() {
    let mut s = offline_48k();
    let patch = |from: &'static str| {
        (
            NodeDecl::new("a", ForkByClone(Const::mono(0.5))),
            NodeDecl::new("b", ForkByClone(Const::mono(0.25))),
            Mention::new(from).connect(MainOutput).unfaded(),
        )
    };
    s.patch(patch("a")).unwrap();
    let mut tap = s
        .open_main_output_tap(Samples::new(1_024))
        .expect("the sources exist")
        .into_reader();
    let _ = s.update();
    let mut block = vec![0.0f32; 64 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    s.patch(patch("b")).unwrap();
    let _ = s.update();
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());

    let mut got = vec![f32::NAN; 128 * 2];
    let layout = tap.layout();
    assert_eq!(
        tap.pop_into(InterleavedMut::new(&mut got, layout).unwrap())
            .unwrap(),
        Samples::new(128)
    );
    let left: Vec<f32> = got.iter().step_by(2).copied().collect();
    assert!(left[..64].iter().all(|&x| x == 0.5), "before: {left:?}");
    assert!(left[64..].iter().all(|&x| x == 0.25), "after: {left:?}");
}

/// A tap whose reader was dropped is closed by the next `Reclaim` phase and
/// leaves the plan at the commit after it.
#[test]
fn a_dropped_reader_leaves_the_plan_at_the_reclaim_phase() {
    let mut s = offline_48k();
    let tap = s
        .open_main_output_tap(Samples::new(64))
        .expect("the sources exist")
        .into_reader();
    assert_eq!(committed(&s.update()), 1, "the tap's plan");
    drop(tap);
    assert_eq!(
        committed(&s.update()),
        0,
        "the reclaim of this update closed it; the plan is the next commit's"
    );
    assert_eq!(committed(&s.update()), 1, "the tap's op left the plan");
}

/// A source that plays 0.5 only while the transport rolls, as every
/// transport-gated source (a clip, a click, a sampler voice) does.
#[derive(Clone, PartialEq)]
struct Gated;

impl tutti_graph_node::Node for Gated {
    fn shape(&self) -> tutti_graph_node::Shape {
        tutti_graph_node::Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &tutti_graph_node::Prepare) {}
    fn process(
        &mut self,
        cx: &tutti_graph_node::Cx<'_>,
        mut io: tutti_graph_node::Io<'_>,
    ) -> tutti_graph_node::Status {
        for k in cx.env.offsets() {
            io.output(0)[k.index()] = if cx.env.transport_at(k).playing {
                0.5
            } else {
                0.0
            };
        }
        tutti_graph_node::Status::Modified
    }
    fn reset(&mut self) {}
}

/// **What a take sees across a transport stop and start.** A tap is the
/// graph's signal before the engine's declick fader. A transport-gated source
/// (a clip, a click, a sampler voice) stops on the stop's frame, so at a
/// declicked stop the tap steps from the source's whole level to silence in
/// one frame while the engine's output buffer has faded to it over the declick (10 ms):
/// a recording through a tap has a click at every stop of such a source, which
/// the old post-fader capture did not. A source that keeps running through the
/// stop (live input, a reverb tail) has none. At a start the output has no fade
/// either (`Play` is not declicked), so the output and the tap step alike.
/// The post-fade write is the fix for the stop (not in this change).
///
/// This is a characterisation, so it fails if
/// the declick stops being a ramp in the output, or the tap stops being
/// pre-fade (a tap fed after the fader would ramp too).
#[test]
fn a_tap_steps_at_a_transport_stop_where_the_output_fades() {
    use tutti_units::{At, Frame};
    let mut s = offline_48k();
    s.patch(to_main(ForkByClone(Gated))).unwrap();
    let mut tap = s
        .open_main_output_tap(Samples::new(16_384))
        .expect("the sources exist")
        .into_reader();
    let _ = s.update();
    let motion = s.transport_handle();
    motion.play().expect("room");
    motion
        .schedule(At::Frame(Frame::new(2_000)), MotionCommand::stop())
        .expect("room");
    motion
        .schedule(At::Frame(Frame::new(4_000)), MotionCommand::Play)
        .expect("room");
    let (mut heard, mut tapped) = (Vec::new(), Vec::new());
    let mut block = vec![0.0f32; 64 * 2];
    for _ in 0..100 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
        heard.extend(block.iter().step_by(2));
    }
    let mut got = vec![0.0f32; 6_400 * 2];
    let layout = tap.layout();
    let n = tap
        .pop_into(InterleavedMut::new(&mut got, layout).unwrap())
        .unwrap()
        .get();
    tapped.extend(got[..n * 2].iter().step_by(2));
    assert_eq!(tapped.len(), heard.len());
    let step = |x: &[f32], from: usize, to: usize| {
        x[from..to]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max)
    };
    // Around the stop at frame 2000, and at the start at frame 4000.
    let (out_stop, tap_stop) = (step(&heard, 1_500, 2_500), step(&tapped, 1_500, 2_500));
    let (out_start, tap_start) = (step(&heard, 3_500, 4_500), step(&tapped, 3_500, 4_500));
    println!("stop: output {out_stop}, tap {tap_stop}; start: output {out_start}, tap {tap_start}");
    assert!(
        out_stop < 0.01,
        "the declick ramps the output at a stop: {out_stop}"
    );
    assert!(
        (tap_stop - 0.5).abs() < 1e-6,
        "the tap steps by the whole level: {tap_stop}"
    );
    assert!((out_start - 0.5).abs() < 1e-6 && (tap_start - 0.5).abs() < 1e-6);
}

/// **The heard tap carries the fade at a stop.** The same render as
/// `a_tap_steps_at_a_transport_stop_where_the_output_fades`, read through the
/// tap after the fader: it is the engine's output buffer bit for bit on both channels (the f32 buffer `render` fills, not the device's bytes)
/// (an invariant of this one render, not a second render), so its largest step
/// across the stop is the declick's ramp (about 0.001) where the plan tap's
/// is the source's whole level (0.5). A take recorded through it has no click.
#[test]
fn the_heard_tap_carries_the_fade_at_a_stop() {
    use tutti_units::{At, Frame};
    let mut s = offline_48k();
    s.patch(to_main(ForkByClone(Gated))).unwrap();
    let mut plan = s
        .open_main_output_tap(Samples::new(16_384))
        .expect("the sources exist")
        .into_reader();
    let mut heard = s.open_heard_tap(Samples::new(16_384));
    let _ = s.update();
    let motion = s.transport_handle();
    motion.play().expect("room");
    motion
        .schedule(At::Frame(Frame::new(2_000)), MotionCommand::stop())
        .expect("room");
    motion
        .schedule(At::Frame(Frame::new(4_000)), MotionCommand::Play)
        .expect("room");
    let mut device = Vec::new();
    let mut block = vec![0.0f32; 64 * 2];
    for _ in 0..100 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
        device.extend_from_slice(&block);
    }
    let mut tapped = vec![0.0f32; 6_400 * 2];
    assert_eq!(
        heard
            .pop_into(InterleavedMut::new(&mut tapped, heard.layout()).unwrap())
            .unwrap(),
        Samples::new(6_400)
    );
    let bits = |x: &[f32]| x.iter().map(|s| s.to_bits()).collect::<Vec<_>>();
    assert_eq!(
        bits(&tapped),
        bits(&device),
        "the tap is what the engine rendered"
    );
    let mut unfaded = vec![0.0f32; 6_400 * 2];
    let layout = plan.layout();
    plan.pop_into(InterleavedMut::new(&mut unfaded, layout).unwrap())
        .unwrap();
    let step = |x: &[f32]| {
        x.iter()
            .step_by(2)
            .skip(1_500)
            .take(1_000)
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max)
    };
    let (faded, cliff) = (step(&tapped), step(&unfaded));
    println!("stop: heard tap {faded}, plan tap {cliff}");
    assert!(faded < 0.01, "the heard tap ramps: {faded}");
    assert!((cliff - 0.5).abs() < 1e-6, "the plan tap steps: {cliff}");
}

/// Offline, a block `render` pulls is written whole; a fork (what an export
/// renders) has no write into the live tap.
#[cfg(feature = "export")]
#[test]
fn render_feeds_the_heard_tap_and_a_fork_does_not() {
    let mut s = offline_48k();
    s.patch(level(0.5)).unwrap();
    let _ = s.update();
    let first = s.open_heard_tap(Samples::new(8));
    // The latest open wins: the first reader ends.
    let tap = s.open_heard_tap(Samples::new(1_024));
    let mut block = vec![0.0f32; 64 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    assert_eq!(tap.available(), Samples::new(64));
    let _ = s.update();
    assert!(first.writer_gone(), "superseded: its writer was freed");
    assert_eq!(first.available(), Samples::new(0));
    // An export renders a fork, without the engine: nothing reaches the tap.
    let forked = bounced(&mut s, first_frames(64))
        .expect("forks")
        .into_main_output()
        .to_planes();
    assert_eq!(tap.available(), Samples::new(64), "the fork wrote nothing");
    assert_eq!(forked, [[0.5; 64], [0.5; 64]]);
}

/// A project the device has no place for is refused when the session is built,
/// not rendered silent: a six-channel project on a five-channel interface would
/// lose a channel, and neither width has an order to fold it by. Widened, or
/// into a device whose width has one, it builds.
#[test]
fn a_project_the_device_cannot_take_is_refused_at_build() {
    let build = |floor: usize, device: u16| {
        Session::builder()
            .outputs_floor(ChannelLayout::clamped(floor))
            .sample_rate(SampleRate::of(RATE))
            .outputs(ChannelLayout::from(device))
            .max_block(MaxBlock::of(Samples::new(256)))
            .build()
    };
    assert!(matches!(
        build(6, 5),
        Err(tutti_session::Error::Output(
            tutti_buffers::FoldError::Unplaced { channel: 5, .. }
        ))
    ));
    assert!(matches!(build(8, 7), Err(tutti_session::Error::Output(_))));
    for (floor, device) in [(6, 6), (6, 2), (2, 5), (2, 3), (5, 7)] {
        assert!(build(floor, device).is_ok(), "{floor} on {device}");
    }
}

/// **A re-rate on an offline session moves the session with the graph.**
/// `sample_rate()` reads the new rate, and a command stamped in frames
/// after the call is in the new rate's frames: a stop at frame 22 050 lands
/// 0.5 s in, which is beat 1.0 at 120 BPM, not where the engine's adoption
/// of the rate would put a frame count taken to be 48 kHz.
#[test]
fn a_re_rate_moves_the_session_and_stamps_commands_in_the_new_frames() {
    use tutti_units::{At, Frame};

    let mut s = offline_48k();
    s.set_sample_rate(SampleRate::SR_44K1).expect("re-rates");
    assert_eq!(s.sample_rate(), SampleRate::SR_44K1);
    let motion = s.transport_handle();
    motion.play().expect("room");
    motion
        .schedule(At::Frame(Frame::new(22_050)), MotionCommand::stop_unfaded())
        .expect("room");
    let mut block = vec![0.0f32; 441 * 2];
    for _ in 0..100 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    }
    assert!(!s.playhead().playing(), "the stop landed");
    assert!(
        (s.playhead().beat().get() - 1.0).abs() < 1e-9,
        "the stop lands 0.5 s in, beat 1.0, not at beat {}",
        s.playhead().beat().get()
    );
}
