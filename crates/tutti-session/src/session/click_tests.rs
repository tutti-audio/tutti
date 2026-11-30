//! The click the builder inserts, rendered from the builder's own wiring: its
//! onsets on the beat grid, its accents under the project meter, and the rate
//! the graph runs at. The click is a session-owned node no declaration names,
//! so these tests wire it over the `pub(crate)` graph.
//!
//! Each test stands on analytic figures (onset frames at 120 BPM and 48 kHz).

use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_music::{MeterChange, MeterMap, TimeSignature};
use tutti_nodes::MetronomeMode;
use tutti_timeline::MotionCommand;
use tutti_units::{Amplitude, Beat, SampleRate};

use crate::{MainOutput, OutputPort, Session};

/// An offline session at 48 kHz.
fn offline_48k() -> Session {
    Session::builder()
        .sample_rate(SampleRate::SR_48K)
        .build()
        .expect("builds")
}

/// `frames` stereo frames of `s` in `block`-frame device blocks, the
/// transport rolling from the first block, and (with `seek`) a locate to
/// beat 0.75 between two blocks past the first 60 000 frames.
fn run(s: &mut Session, frames: usize, block: usize, seek: bool) -> Vec<f32> {
    let transport = s.transport_handle();
    transport.play().expect("room");
    let mut out = Vec::with_capacity(frames * 2);
    let mut buf = vec![0.0f32; block * 2];
    let mut located = !seek;
    while out.len() < frames * 2 {
        // A seek between two blocks, past the first second: the beat clock
        // has to follow the transport, not just count frames.
        if !located && out.len() >= 2 * 60_000 {
            located = true;
            transport
                .schedule(
                    tutti_units::At::NextBlock,
                    MotionCommand::Locate {
                        beat: tutti_units::Beat::new(0.75),
                        fade: tutti_timeline::FadeOut::Immediate,
                        then: tutti_timeline::AfterLocate::Keep,
                    },
                )
                .expect("room");
        }
        s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
        out.extend_from_slice(&buf);
    }
    out.truncate(frames * 2);
    out
}

/// The session's click at full volume on every beat, on both main
/// outputs, rolling from the first block: `frames` stereo frames in
/// 512-frame device blocks, with a seek past the first second.
///
/// The click has no inputs: it reads its block's `Env`.
fn render_click(frames: usize) -> Vec<f32> {
    let mut s = offline_48k();
    s.set((
        s.click().mode().to(MetronomeMode::Always),
        s.click().volume().to(Amplitude::new(1.0)),
    ))
    .unwrap();
    let click = s.click_node().expect("the builder inserts the click");
    for port in 0..2 {
        s.graph()
            .set_sources(MainOutput::channel(port), [OutputPort::new(click, port)])
            .unwrap()
            .unfaded();
    }
    let _ = s.update();
    run(&mut s, frames, 512, true)
}

/// Frames on which the left channel starts sounding after two silent frames (or the
/// start). One zero frame is not silence: a click's sine reads an exact zero where its
/// phase wraps to a whole cycle. A sine below a quarter of the rate never reads two exact
/// zeros in a row, so two silent frames are silence.
fn onsets(stereo: &[f32]) -> Vec<usize> {
    let left: Vec<f32> = stereo.iter().step_by(2).copied().collect();
    (1..left.len())
        .filter(|&f| left[f] != 0.0 && left[f.saturating_sub(2)..f].iter().all(|&x| x == 0.0))
        .chain((left.first().is_some_and(|&x| x != 0.0)).then_some(0))
        .collect()
}

/// **The builder's engine clicks on every beat, across a seek.** The click reads the
/// beat of every frame from its block's `Env` (the transport the engine's
/// own `TransportClock` reports). The transport starts before the first
/// block, so the play gate opens on the first frame.
///
/// The onsets, analytically: at 120 BPM a beat is 24 000 frames, the seek
/// lands on the 118th 512-frame block (frame 60 416) at beat 0.75, and the
/// next beat is a quarter beat (6 000 frames) later; a click is heard from
/// the frame after its beat (its first sample is `sin(0)`). The locate
/// itself clicks too (60 417): it moves the whole beat from 2 to 0, which
/// the click takes for a new beat.
#[test]
fn the_click_sounds_on_every_beat_across_the_seek() {
    let frames = 3 * 48_000;
    let rendered = render_click(frames);
    assert_eq!(
        onsets(&rendered),
        vec![1, 24_001, 48_001, 60_417, 66_417, 90_417, 114_417, 138_417],
        "a click on every beat, across the seek"
    );
}

/// The session's click at full volume on both outputs under `meter`,
/// rolling from beat 5 (the click is `render_click`'s), `frames` stereo
/// frames in 512-frame device blocks.
fn render_click_under(meter: MeterMap, frames: usize) -> Vec<f32> {
    let mut s = offline_48k();
    s.set((
        s.click().mode().to(MetronomeMode::Always),
        s.click().volume().to(Amplitude::new(1.0)),
        s.transport_handle().meter().to(meter),
    ))
    .unwrap();
    let click = s.click_node().expect("the builder inserts the click");
    for port in 0..2 {
        s.graph()
            .set_sources(MainOutput::channel(port), [OutputPort::new(click, port)])
            .unwrap()
            .unfaded();
    }
    let _ = s.update();
    s.transport_handle()
        .schedule(
            tutti_units::At::NextBlock,
            MotionCommand::play_from(Beat::new(5.0)),
        )
        .expect("room");
    let mut out = Vec::with_capacity(frames * 2);
    let mut buf = vec![0.0f32; 512 * 2];
    while out.len() < frames * 2 {
        s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
        out.extend_from_slice(&buf);
    }
    out.truncate(frames * 2);
    out
}

/// **The session's click accents the bar the project's meter changes to, on
/// the change's frame.** Rolling from beat 5 under 4/4 then 3/4 from beat
/// 6.5 at 120 BPM and 48 kHz (24 000 frames a beat): clicks on beats 5 and 6,
/// then a bar begins at 6.5 (frame 36 000, mid-block) and is accented, 7.5
/// and 8.5 are its other beats, and 9.5 begins the next bar. Each is heard a
/// frame after its beat (its first sample is `sin(0)`); an accent peaks at
/// 1.0 and the others at 0.7.
#[test]
fn the_session_click_accents_follow_the_project_meter_from_its_change() {
    let meter = MeterMap::new([
        MeterChange::new(Beat::new(0.0), TimeSignature::of(4, 4)),
        MeterChange::new(Beat::new(6.5), TimeSignature::of(3, 4)),
    ]);
    let rendered = render_click_under(meter, 120_000);
    let got = onsets(&rendered);
    assert_eq!(got, vec![1, 24_001, 36_001, 60_001, 84_001, 108_001]);
    let left: Vec<f32> = rendered.iter().step_by(2).copied().collect();
    let accents: Vec<bool> = got
        .iter()
        .map(|&f| {
            left[f..f + 1_440]
                .iter()
                .fold(0.0f32, |m, x| m.max(x.abs()))
                > 0.85
        })
        .collect();
    assert_eq!(accents, [false, false, true, false, false, true]);
}

/// **The graph runs at the rate it was built at.** At 120 BPM and 48 kHz
/// the click lands every 24 000 frames. Every unit inserted is prepared at
/// the graph's rate, so a graph left at its 44.1 kHz default would click
/// every 22 050 frames.
#[test]
fn the_graph_runs_at_the_rate_it_was_built_at() {
    let on = onsets(&render_click(50_000));
    assert_eq!(on, vec![1, 24_001, 48_001]);
}
