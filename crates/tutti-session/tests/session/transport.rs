//! The transport: commands on exact frames, the position, and nodes that follow it.

use std::collections::VecDeque;

use crate::support::{SPEAKERS, session};
use tutti_nodes_control::{SyncedTransport, TransportSource};
use tutti_param::{Controls, ParamList};
use tutti_session::tutti_graph::{
    AudioInput, AudioOutput, Declaration, Io, Latency, Node, PrepareContext, PrepareError,
    Processor, Samples,
};
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::{At, CommandError, LoopRegion, PlayState, StopMode};
use tutti_session::{ApplyError, ChangeResult, Key, Offline, Patch, Speakers, node, wire};
use tutti_units::{Beat, Bpm, Frame};

/// One beat at 120 beats per minute and 48 kHz.
const BEAT: u64 = 24_000;

#[derive(Clone)]
struct NoControls;

impl Controls for NoControls {
    fn list(&self, _: &mut ParamList) {}
}

/// Puts out the beat it is at, and 0 while the transport is stopped.
struct BeatNumber(TransportSource);

struct BeatNumberProcessor {
    transport: SyncedTransport,
    out: AudioOutput,
}

impl Node<f32> for BeatNumber {
    fn prepare(
        &mut self,
        cx: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
        let mut declaration = Declaration::new();
        let out = declaration.audio_output(SPEAKERS);
        let transport = SyncedTransport::new(self.0.clone(), Default::default(), cx)
            .map_err(|error| PrepareError::Failed(error.into()))?;
        Ok((
            declaration,
            Box::new(BeatNumberProcessor { transport, out }),
        ))
    }
}

impl Processor<f32> for BeatNumberProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, f32>) {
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
                    PlayState::Playing => at.beat.get() as f32,
                    PlayState::Stopped => 0.0,
                };
            }
        });
    }
}

const BEATS: Key<NoControls, u32> = Key::new(1);
const LATE: Key<NoControls, u32> = Key::new(2);

fn beats(source: TransportSource) -> Patch<u32> {
    node(BEATS, (), move |()| (BeatNumber(source), NoControls))
}

fn render(offline: &mut Offline<u32>, frames: usize) -> Vec<f32> {
    let mut all = Vec::new();
    offline.render(Samples::new(frames), |block| {
        all.extend_from_slice(block.plane(0));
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

/// Delays the signal, and says so.
struct Late(usize);

struct LateProcessor {
    port: (AudioInput, AudioOutput),
    line: VecDeque<f32>,
}

impl Node<f32> for Late {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
        let mut declaration = Declaration::new();
        let input = declaration.audio_input(SPEAKERS);
        let output = declaration.audio_output(SPEAKERS);
        declaration.set_latency(Latency::new(Samples::new(self.0)).unwrap());
        let mut line = VecDeque::with_capacity(self.0 + 1);
        line.extend(std::iter::repeat_n(0.0, self.0));
        let port = (input, output);
        Ok((declaration, Box::new(LateProcessor { port, line })))
    }
}

impl Processor<f32> for LateProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, f32>) {
        let (inputs, mut outputs) = io.audio();
        let input = inputs.get(self.port.0);
        let mut output = outputs.get_mut(self.port.1);
        for (from, to) in input.plane(0).iter().zip(output.plane_mut(0)) {
            self.line.push_back(*from);
            *to = self.line.pop_front().expect("one was put in");
        }
    }
}

#[test]
fn a_song_starts_at_its_first_beat_behind_a_node_with_latency() {
    const LATENCY: usize = 600;
    let (session, mut offline) = session();
    let transport = session.transport();
    let late = node(LATE, (), |()| (Late(LATENCY), NoControls));
    session
        .patch((
            (beats(transport.source()), late),
            wire(BEATS, LATE),
            wire(LATE, Speakers),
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
fn a_command_ends_when_its_frame_is_reached() {
    let (session, mut offline) = session();
    let transport = session.transport();
    let applied = transport.play(At::Frame(Frame::new(1_000))).unwrap();
    render(&mut offline, 999);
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
