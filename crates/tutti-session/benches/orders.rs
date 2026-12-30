//! Counts the blocks that sound while a patch is made, with another thread rendering.
//!
//! Two patches take turns, and neither sounds by itself: one has a silent node wired to the
//! speakers, the other a loud node that is wired to nothing. So a block that sounds has the values
//! or the clip of one patch with the wires of the other. It prints the counts and asserts nothing:
//! they depend on the machine and on what else runs on it.
//!
//! `cargo bench -p tutti-session --bench orders`

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tutti_param::{Controls, Param};
use tutti_session::tutti_buffers::AudioBuf;
use tutti_session::tutti_graph::{
    AudioOutput, ChannelMap, Declaration, Io, Node, PrepareContext, PrepareError, Processor,
    SampleRate, Samples,
};
use tutti_session::tutti_timeline::At;
use tutti_session::tutti_timeline::tutti_units::Beat;
use tutti_session::{
    ClipConfig, ClipControls, ClipSound, IntoPatch, Key, Offline, Patch, SavedValue, Session,
    Speakers, Values, clip, node, wire,
};
use tutti_units::Gain;

const BLOCK: usize = 64;
const PATCHES: usize = 1_000;

/// Puts out its level.
#[derive(Clone, Controls)]
struct LevelControls {
    level: Param<Gain>,
}

struct Level(LevelControls);

struct LevelProcessor(Param<Gain>, AudioOutput);

impl Node<f32> for Level {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
        let mut declaration = Declaration::new();
        let out = declaration.audio_output(ChannelMap::MONO);
        let processor = LevelProcessor(self.0.level.clone(), out);
        Ok((declaration, Box::new(processor)))
    }
}

impl Processor<f32> for LevelProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, f32>) {
        let (_, mut outputs) = io.audio();
        let level = self.0.load().get() as f32;
        outputs.get_mut(self.1).plane_mut(0).fill(level);
    }
}

const LEVEL: Key<LevelControls> = Key::new(1);

fn new_level() -> (Level, LevelControls) {
    let controls = LevelControls {
        level: Param::new(Gain::new(0.0)),
    };
    (Level(controls.clone()), controls)
}

/// The level node with the value `level`, and `others` nodes that make the graph slow to build.
fn level(level: f64, is_wired: bool, others: u32) -> impl IntoPatch<u32, f32> {
    let saved = [("level".to_owned(), SavedValue::Number(level))]
        .into_iter()
        .collect();
    let values: Values = [(*LEVEL.id(), saved)].into_iter().collect();
    let wires = is_wired.then(|| wire(LEVEL, Speakers));
    (
        node(LEVEL, (), |()| new_level()),
        values,
        wires,
        other_nodes(others),
    )
}

fn other_nodes(others: u32) -> Vec<Patch<u32, f32>> {
    let other = |id| {
        let key: Key<LevelControls> = Key::new(100 + id);
        node(key, (), |()| new_level())
    };
    (0..others).map(other).collect()
}

/// The sounds of the clip: silence and a constant.
fn sound(value: f32) -> ClipSound<f32> {
    let values = vec![value; 48_000 * 60];
    ClipSound::from(AudioBuf::from_mono(SampleRate::HZ_48000, &values))
}

/// A clip that plays `sound`, which a patch changes on the running node.
fn playing(sound: &ClipSound<f32>, is_wired: bool, others: u32) -> impl IntoPatch<u32, f32> {
    let key: Key<ClipControls> = Key::new(2);
    let wires = is_wired.then(|| wire(key, Speakers));
    let config = ClipConfig::new(Beat::ZERO);
    (clip(key, sound.clone(), config), wires, other_nodes(others))
}

/// Renders a block at a time until `is_over`, and returns the blocks that sound and the longest run
/// of them.
fn render(mut offline: Offline<u32, f32>, is_paced: bool, is_over: &AtomicBool) -> [u64; 3] {
    let period = Duration::from_nanos((BLOCK as u64) * 1_000_000_000 / 48_000);
    let mut next = Instant::now();
    let [mut blocks, mut sounding, mut run, mut longest] = [0_u64; 4];
    while !is_over.load(Ordering::Acquire) {
        if is_paced {
            thread::sleep(next.saturating_duration_since(Instant::now()));
            next += period;
        }
        let mut peak = 0.0_f32;
        offline.render(Samples::new(BLOCK), |planes| {
            peak = planes.plane(0).iter().fold(peak, |p, s| p.max(s.abs()));
        });
        blocks += 1;
        run = if peak > 0.001 { run + 1 } else { 0 };
        sounding += u64::from(run > 0);
        longest = longest.max(run);
    }
    [blocks, sounding, longest]
}

/// Makes the two patches in turn while another thread renders, and prints what was heard.
fn count(name: &str, is_paced: bool, others: u32, patch: impl Fn(&Session<u32, f32>, bool)) {
    let builder = Session::builder().speakers(ChannelMap::MONO);
    let (session, offline) = builder.offline().expect("no device is needed");
    patch(&session, true);
    let transport = session.transport();
    transport.play(At::NextBlock).expect("the session is open");
    let is_over = AtomicBool::new(false);
    let started = Instant::now();
    let [blocks, sounding, longest] = thread::scope(|scope| {
        let audio = scope.spawn(|| render(offline, is_paced, &is_over));
        for turn in 0..2 * PATCHES {
            // Not in step with the blocks.
            thread::sleep(Duration::from_micros(1_500 + (turn as u64 * 977) % 3_000));
            patch(&session, turn % 2 == 1);
        }
        is_over.store(true, Ordering::Release);
        audio.join().expect("the render thread")
    });
    let pace = if is_paced { "paced  " } else { "unpaced" };
    println!(
        "{name} {pace} others={others}: {blocks} blocks, {sounding} sounding, longest {longest} \
         ({:?} for {} patches)",
        started.elapsed(),
        2 * PATCHES,
    );
}

fn main() {
    let (quiet, loud) = (sound(0.0), sound(0.5));
    for is_paced in [true, false] {
        for others in [0, 400] {
            count("values", is_paced, others, |session, is_first| {
                let (value, is_wired) = if is_first { (0.0, true) } else { (1.0, false) };
                session
                    .patch(level(value, is_wired, others))
                    .expect("the patch fits");
            });
            count("clip  ", is_paced, others, |session, is_first| {
                let (sound, is_wired) = if is_first {
                    (&quiet, true)
                } else {
                    (&loud, false)
                };
                session
                    .patch(playing(sound, is_wired, others))
                    .expect("the patch fits");
            });
        }
    }
}
