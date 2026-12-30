//! That a patch gives nothing new to the running nodes before it has sent its graph.
//!
//! These are in the crate because they render on the renderer alone: [`Offline::render`] takes the
//! lock of the graph before each block, which a patch holds from before it builds until it has
//! sent, so through it nothing can be rendered in between.
//!
//! [`Offline::render`]: crate::Offline::render

use std::hint::spin_loop;
use std::thread;
use std::time::{Duration, Instant};

use tutti_graph::{
    AudioOutput, ChannelMap, Declaration, Io, Node, PrepareContext, PrepareError, Processor,
    SampleRate, Samples,
};
use tutti_param::{Controls, Param};
use tutti_timeline::At;
use tutti_timeline::tutti_units::{Beat, Gain};

use crate::{
    ClipConfig, ClipControls, ClipSound, IntoPatch, Key, Offline, Patch, SavedValue, Session,
    Speakers, Values, clip, node, wire,
};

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

fn new_level() -> (Level, LevelControls) {
    let controls = LevelControls {
        level: Param::new(Gain::new(0.0)),
    };
    (Level(controls.clone()), controls)
}

const LEVEL: Key<LevelControls> = Key::new(1);

/// Enough other nodes that the graph takes milliseconds to build.
fn slow_to_build() -> Vec<Patch<u32, f32>> {
    let other = |id| {
        let key: Key<LevelControls> = Key::new(100 + id);
        node(key, (), |()| new_level())
    };
    (0_u32..1_000).map(other).collect()
}

fn new_session() -> (Session<u32, f32>, Offline<u32, f32>) {
    let builder = Session::builder().speakers(ChannelMap::MONO);
    builder.offline().expect("no device is needed")
}

/// Sends `patch` on another thread, and renders one block on the renderer alone as soon as
/// `has_changed`. Returns the loudest sample of the block.
fn render_once_changed(
    session: &Session<u32, f32>,
    offline: &mut Offline<u32, f32>,
    patch: impl IntoPatch<u32, f32> + Send,
    has_changed: impl Fn() -> bool,
) -> f32 {
    thread::scope(|scope| {
        scope.spawn(|| session.patch(patch).expect("the patch fits"));
        let started = Instant::now();
        while !has_changed() {
            assert!(started.elapsed() < Duration::from_secs(60), "no change");
            spin_loop();
        }
        let mut peak = 0.0_f32;
        offline.renderer.render(Samples::new(64), |_, _, planes| {
            peak = planes.plane(0).iter().fold(peak, |p, s| p.max(s.abs()));
        });
        peak
    })
}

/// A value of a patch that unwires its node is never heard through the wire.
#[test]
fn a_value_is_stored_once_the_graph_is_sent() {
    let (session, mut offline) = new_session();
    let level = || node(LEVEL, (), |()| new_level());
    let song = || (level(), wire(LEVEL, Speakers), slow_to_build());
    session.patch(song()).expect("the patch fits");
    offline.render(Samples::new(64), |_| {});
    let running = session.controls(LEVEL).expect("it is there");
    let knob = running.now().level.clone();

    let saved = [("level".to_owned(), SavedValue::Number(1.0))]
        .into_iter()
        .collect();
    let values: Values = [(*LEVEL.id(), saved)].into_iter().collect();
    let unwired = (level(), values, slow_to_build());
    let peak = render_once_changed(&session, &mut offline, unwired, || knob.load().get() == 1.0);
    assert_eq!(peak, 0.0);
}

/// The same for the change of a clip that is kept.
#[test]
fn a_kept_clip_changes_once_the_graph_is_sent() {
    const CLIP: Key<ClipControls> = Key::new(2);
    let (session, mut offline) = new_session();
    let values = vec![0.5; 48_000];
    let audio = tutti_buffers::AudioBuf::from_mono(SampleRate::HZ_48000, &values);
    let sound = ClipSound::from(audio);
    let playing = |gain| {
        let config = ClipConfig::new(Beat::ZERO).with_gain(Gain::new(gain));
        clip(CLIP, sound.clone(), config)
    };
    let song = (playing(0.0), wire(CLIP, Speakers), slow_to_build());
    session.patch(song).expect("the patch fits");
    let transport = session.transport();
    transport.play(At::NextBlock).expect("the session is open");
    offline.render(Samples::new(4_800), |_| {});
    let running = session.controls(CLIP).expect("it is there");
    let controls = running.now().clone();

    let unwired = (playing(1.0), slow_to_build());
    let peak = render_once_changed(&session, &mut offline, unwired, || {
        controls.config().gain.get() == 1.0
    });
    assert_eq!(peak, 0.0);
}
