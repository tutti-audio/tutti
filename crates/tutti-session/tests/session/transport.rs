//! The transport: commands on exact frames, the position, and nodes that follow it.

use std::time::Instant;

use tutti_session::tutti_audio_device::TestDevice;

use crate::TestSample;
use crate::support::{DELAY, SPEAKERS, TestId, delay_node, session};
use crate::support::{session_builder, to_f32};
use tutti_graph_transport::{SyncedTransport, TransportReadings};
use tutti_session::NoControls;
use tutti_session::tutti_graph::{
    AudioOutput, Declaration, Io, Node, PrepareContext, PrepareError, Processor, Samples,
};
use tutti_session::tutti_timeline::tutti_music::{MeterChange, MeterMap, TimeSignature};
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::{At, CommandError, LoopRegion, Machine, PlayState, StopMode};
use tutti_session::{
    ApplyError, ChangeResult, Key, Offline, Patch, Speakers, TransportSource, Uncompared, node,
    wire,
};
use tutti_units::{Beat, Bpm, Frame};

/// One beat at 120 beats per minute and 48 kHz.
pub(crate) const BEAT: u64 = 24_000;

/// Puts out the beat it is at, and 0 while the transport is stopped.
struct BeatNumber(TransportSource);

struct BeatNumberProcessor {
    transport: SyncedTransport,
    out: AudioOutput,
}

impl Node<TestSample> for BeatNumber {
    fn prepare(
        &mut self,
        cx: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let out = declaration.audio_output(SPEAKERS);
        let (losses, _readings) = TransportReadings::new();
        let transport = SyncedTransport::new(self.0.clone(), losses, cx)
            .map_err(|error| PrepareError::Failed(error.into()))?;
        Ok((
            declaration,
            Box::new(BeatNumberProcessor { transport, out }),
        ))
    }
}

impl Processor<TestSample> for BeatNumberProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        let first = io.output_frame();
        let mut out = io.audio_output(self.out);
        let frames = out.plane_mut(0);
        let block = first..first + Samples::new(frames.len());
        self.transport.read(block, |transport| {
            let transport = transport.expect("the rates are equal");
            for (index, sample) in frames.iter_mut().enumerate() {
                let frame = first + Samples::new(index);
                let at = transport.at(frame).position_at(frame);
                *sample = match at.state {
                    PlayState::Playing => at.beat.get() as TestSample,
                    PlayState::Stopped => 0.0,
                };
            }
        });
    }
}

pub(crate) const BEATS: Key<NoControls, TestId> = Key::new(TestId::Other(1));

pub(crate) fn beats(source: TransportSource) -> Patch<TestId, TestSample> {
    node(BEATS, Uncompared(source), |source| {
        (BeatNumber(source.0.clone()), NoControls)
    })
}

fn render(offline: &mut Offline<TestId, TestSample>, frames: usize) -> Vec<f32> {
    let mut all = Vec::new();
    offline.render(Samples::new(frames), |block| {
        all.extend(to_f32(block.plane(0)));
    });
    all
}

/// The beat `frames` frames after beat 0.
fn beat_after(frames: usize) -> f32 {
    (frames as f64 / BEAT as f64) as f32
}

#[test]
fn a_command_takes_effect_on_its_frame() {
    let (session, mut offline) = session();
    let transport = session.transport();
    session
        .patch((beats(transport.source()), wire(BEATS, Speakers)))
        .unwrap();
    // In the middle of the second block.
    transport.play(At::Frame(Frame::new(700))).unwrap();
    transport
        .seek(Beat::new(8.0), At::Beat(Beat::new(0.01)))
        .unwrap();

    let heard = render(&mut offline, 1_500);
    // Beat 0.01 is 240 frames after the start.
    for (frame, beat) in heard.iter().enumerate() {
        let expected = match frame {
            0..700 => 0.0,
            700..940 => beat_after(frame - 700),
            _ => 8.0 + beat_after(frame - 940),
        };
        assert!(
            (beat - expected).abs() < 1e-5,
            "{frame}: {beat}, {expected}"
        );
    }
}

#[test]
fn a_song_starts_at_its_first_beat_behind_a_node_with_latency() {
    const LATENCY: usize = 600;
    let (session, mut offline) = session();
    let transport = session.transport();
    session
        .patch((
            (beats(transport.source()), delay_node(LATENCY)),
            (wire(BEATS, DELAY), wire(DELAY, Speakers)),
        ))
        .unwrap();
    transport.play(At::NextBlock).unwrap();

    let heard = render(&mut offline, 2_000);
    for (frame, beat) in heard.iter().enumerate() {
        let expected = beat_after(frame.saturating_sub(LATENCY));
        assert!(
            (beat - expected).abs() < 1e-6,
            "{frame}: {beat}, {expected}"
        );
    }
    let next = render(&mut offline, 1)[0];
    assert!((next - beat_after(2_000 - LATENCY)).abs() < 1e-6);
}

#[test]
fn the_position_is_the_one_heard_next() {
    let (session, mut offline) = session();
    let transport = session.transport();
    session
        .patch((beats(transport.source()), wire(BEATS, Speakers)))
        .unwrap();
    assert_eq!(transport.position().state, PlayState::Stopped);
    transport.play(At::NextBlock).unwrap();
    render(&mut offline, 3_000);
    let position = transport.position();
    assert_eq!(position.state, PlayState::Playing);
    assert_eq!(position.beat.get() as f32, render(&mut offline, 1)[0]);
}

#[test]
fn a_tempo_applies_to_what_follows() {
    let (session, mut offline) = session();
    let transport = session.transport();
    transport.play(At::NextBlock).unwrap();
    let double = TempoMap::constant(Bpm::new(240.0).unwrap());
    transport
        .set_tempo(double, At::Beat(Beat::new(1.0)))
        .unwrap();
    render(&mut offline, 2 * BEAT as usize);
    let position = transport.position();
    assert_eq!(position.tempo, Bpm::new(240.0).unwrap());
    assert!((position.beat.get() - 3.0).abs() < 1e-9, "{position:?}");
}

#[test]
fn a_command_ends_when_its_frame_is_heard() {
    let (session, mut offline) = session();
    let transport = session.transport();
    let applied = transport.play(At::Frame(Frame::new(1_000))).unwrap();
    render(&mut offline, 1_000);
    assert!(!applied.is_finished());
    render(&mut offline, 1);
    assert!(applied.is_finished());
    assert_eq!(applied.wait().unwrap(), ChangeResult::Applied);
}

#[test]
fn a_stop_replaces_a_play_that_waits() {
    let (session, mut offline) = session();
    let transport = session.transport();
    let play = transport.play(At::Frame(Frame::new(9_000))).unwrap();
    let stop = transport.stop(StopMode::Pause, At::NextBlock).unwrap();
    render(&mut offline, 10_000);
    assert_eq!(play.wait().unwrap(), ChangeResult::Replaced);
    assert_eq!(stop.wait().unwrap(), ChangeResult::Applied);
    assert_eq!(transport.position().beat, Beat::ZERO);
}

#[test]
fn a_command_that_can_never_apply_is_refused() {
    let (session, _offline) = session();
    let transport = session.transport();
    let play = transport.play(At::Beat(Beat::new(4.0)));
    assert!(matches!(play, Err(CommandError::PlayAtBeat(_))));
    let short = LoopRegion::new(Beat::ZERO, Beat::new(0.001)).unwrap();
    let short = transport.set_loop(Some(short), At::NextBlock);
    assert!(matches!(short, Err(CommandError::LoopTooShort { .. })));
}

#[test]
fn a_command_ends_when_the_session_is_closed() {
    let (session, offline) = session();
    let transport = session.transport();
    let before = transport.play(At::NextBar).unwrap();
    drop(offline);
    let after = transport.play(At::NextBar).unwrap();
    assert!(matches!(before.wait(), Err(ApplyError::Closed)));
    assert!(matches!(after.wait(), Err(ApplyError::Closed)));
}

#[test]
fn latency_that_is_gone_delays_nothing() {
    let (session, mut offline) = session();
    let transport = session.transport();
    let song = |last: Option<Patch<TestId, TestSample>>| {
        let end = if last.is_some() {
            wire(DELAY, Speakers)
        } else {
            wire(BEATS, Speakers)
        };
        let through = last.is_some().then(|| wire(BEATS, DELAY));
        session
            .patch((beats(transport.source()), last, through, end))
            .unwrap();
    };
    song(Some(delay_node(600)));
    render(&mut offline, 1_024);
    song(None);
    // A lower latency counts once the renderer runs the new graph. Commands wait for three blocks
    // after the patch, and none reaches back before that plus the old latency.
    render(&mut offline, 2_560);
    transport.play(At::NextBlock).unwrap();
    assert_eq!(render(&mut offline, 2), [0.0, beat_after(1)]);
}

/// Until the new graph is sure to run, three blocks on, the nodes of the old one are ahead by the
/// old latency.
#[test]
fn a_command_counts_the_latency_of_the_graph_that_still_runs() {
    let (session, mut offline) = session();
    let transport = session.transport();
    session
        .patch((delay_node(600), wire(DELAY, Speakers)))
        .unwrap();
    render(&mut offline, 64);
    session.patch(Patch::new()).unwrap();
    let play = transport.play(At::NextBlock).unwrap();
    render(&mut offline, 3 * 512 + 600);
    assert!(!play.is_finished());
    render(&mut offline, 1);
    assert!(play.is_finished());
}

#[test]
fn the_position_counts_the_commands_for_the_next_frame() {
    let (session, _offline) = session();
    let transport = session.transport();
    transport.play(At::NextBlock).unwrap();
    transport.seek(Beat::new(8.0), At::NextBlock).unwrap();
    let position = transport.position();
    assert_eq!(position.state, PlayState::Playing);
    assert_eq!(position.beat, Beat::new(8.0));
}

#[test]
fn a_closed_session_never_has_too_many_commands() {
    let (session, offline) = session();
    let transport = session.transport();
    drop(offline);
    for _ in 0..=Machine::CAPACITY {
        let play = transport.play(At::NextBlock).unwrap();
        assert!(matches!(play.wait(), Err(ApplyError::Closed)));
    }
    let wrong = transport.play(At::Beat(Beat::new(4.0)));
    assert!(matches!(wrong, Err(CommandError::PlayAtBeat(_))));
}

/// The patch without latency waits, while the one with latency has just begun to run.
#[test]
fn a_waiting_patch_does_not_hide_the_latency_that_runs() {
    let (session, mut offline) = session();
    let transport = session.transport();
    session
        .patch((delay_node(600), wire(DELAY, Speakers)))
        .unwrap();
    offline.render(Samples::new(64), |_| {
        session.patch(Patch::new()).unwrap();
    });
    let play = transport.play(At::NextBlock).unwrap();
    render(&mut offline, 599);
    assert!(!play.is_finished());
}

#[test]
fn the_song_is_returned_once_it_has_taken_effect() {
    let (session, mut offline) = session();
    let transport = session.transport();
    let first_tempo_and_meter = (transport.tempo(), transport.meter());
    assert_eq!(transport.loop_region(), None);

    let tempo = TempoMap::constant(Bpm::new(90.0).unwrap());
    let waltz = TimeSignature::from_numbers(3, 4).unwrap();
    let meter = MeterMap::new([MeterChange::new(Beat::ZERO, waltz)]).unwrap();
    let region = LoopRegion::new(Beat::ZERO, Beat::new(6.0));
    transport.set_tempo(tempo.clone(), At::NextBlock).unwrap();
    transport.set_meter(meter.clone(), At::NextBlock).unwrap();
    transport.set_loop(region, At::NextBlock).unwrap();
    // They are for the next block, so they are in it before anything is rendered.
    assert_ne!(
        (transport.tempo(), transport.meter()),
        first_tempo_and_meter
    );
    assert_eq!(transport.tempo(), tempo);
    assert_eq!(transport.meter(), meter);
    assert_eq!(transport.loop_region(), region);
    render(&mut offline, 64);
    assert_eq!(transport.tempo(), tempo);
    assert_eq!(transport.meter(), meter);
    assert_eq!(transport.loop_region(), region);

    // A change for a later beat is not in it yet.
    transport.play(At::NextBlock).unwrap();
    let later_tempo = TempoMap::constant(Bpm::new(200.0).unwrap());
    transport
        .set_tempo(later_tempo.clone(), At::Beat(Beat::new(1.0)))
        .unwrap();
    render(&mut offline, 64);
    assert_eq!(transport.tempo(), tempo);
    render(&mut offline, 2 * BEAT as usize);
    assert_eq!(transport.tempo(), later_tempo);
}

/// A computer without a sound card renders nothing, and an app there still saves its song and
/// exports it.
#[test]
fn the_song_is_returned_without_a_sound_card() {
    let builder = session_builder().output_devices(Vec::<TestDevice>::new);
    let (session, mut driver) = builder.build::<TestId>().unwrap();
    driver.poll(Instant::now()).unwrap();
    let transport = session.transport();
    let tempo = TempoMap::constant(Bpm::new(90.0).unwrap());
    let region = LoopRegion::new(Beat::ZERO, Beat::new(6.0));
    transport.set_tempo(tempo.clone(), At::NextBlock).unwrap();
    transport.set_loop(region, At::NextBlock).unwrap();
    driver.poll(Instant::now()).unwrap();
    assert_eq!(transport.tempo(), tempo);
    assert_eq!(transport.loop_region(), region);

    // A second of the copy that is exported is a beat and a half of the song.
    let (export, mut offline) = crate::support::session();
    let to = export.transport();
    to.set_tempo(transport.tempo(), At::NextBlock).unwrap();
    to.play(At::NextBlock).unwrap();
    render(&mut offline, 48_000);
    assert_eq!(to.position().beat, Beat::new(1.5));
}

#[test]
fn what_is_given_after_a_patch_reads_at_once_offline() {
    let (session, mut offline) = session();
    let transport = session.transport();
    render(&mut offline, 2_000);
    session.patch(Patch::new()).unwrap();
    let play = transport.play(At::NextBlock).unwrap();
    let slow = TempoMap::constant(Bpm::new(60.0).unwrap());
    transport.set_tempo(slow.clone(), At::NextBlock).unwrap();
    assert_eq!(transport.tempo(), slow);
    // The position is what has been rendered.
    assert_eq!(transport.position().state, PlayState::Stopped);
    render(&mut offline, 3 * 512 + 1);
    assert!(play.is_finished());
    assert_eq!(transport.position().state, PlayState::Playing);
}
