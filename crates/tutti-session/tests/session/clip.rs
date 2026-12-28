//! Clips on the timeline of the session.

use crate::TestSample;
use crate::support::session_builder;
use crate::support::{mono_sound, to_f32};
use tutti_session::tutti_buffers::{AudioBuf, ChannelCount};
use tutti_session::tutti_graph::{SampleRate, Samples};
use tutti_session::tutti_nodes_clip::{
    ClipError, ClipFade, ClipInterpolation, Law, SampleLayout, VocoderSettings,
};
use tutti_session::tutti_timeline::tutti_tempo::TempoMap;
use tutti_session::tutti_timeline::{At, SecondsPerBeat, Segment, StopMode, TimeMap};
use tutti_session::{
    ChangeResult, ClipConfig, ClipControls, ClipLosses, ClipPitch, ClipSound, IntoPatch, Key,
    NoControls, Offline, PatchError, Session, Speakers, Uncompared, clip, node, wire,
};
use tutti_units::{Beat, BeatDuration, Bpm, Gain, Seconds};

use std::sync::Arc;
use std::thread;

use crate::support::Delay;
use tutti_rt_lock::Mutex;

const CLIP: Key<ClipControls<TestSample>> = Key::new(1);

/// The frames of a beat at 120 beats a minute.
const BEAT: usize = 24_000;

/// Frame `n` is `(n + 1) / 65536`.
fn ramp_value(frame: usize) -> f32 {
    (frame + 1) as f32 / 65_536.0
}

fn ramp() -> ClipSound<TestSample> {
    let values: Vec<f32> = (0..2 * BEAT).map(ramp_value).collect();
    ClipSound::from(mono_sound(SampleRate::HZ_48000, &values))
}

/// Ten beats of `value`.
fn steady(value: f32) -> ClipSound<TestSample> {
    ClipSound::from(mono_sound(SampleRate::HZ_48000, &vec![value; 10 * BEAT]))
}

fn at(beat: f64) -> ClipConfig {
    ClipConfig::new(Beat::new(beat))
}

fn song(
    sound: &ClipSound<TestSample>,
    config: ClipConfig,
) -> impl IntoPatch<u32, TestSample> + use<> {
    (clip(CLIP, sound.clone(), config), wire(CLIP, Speakers))
}

/// A session that plays `sound` as `config` says, from beat 0 on.
fn playing(
    sound: &ClipSound<TestSample>,
    config: ClipConfig,
) -> (Session<u32, TestSample>, Offline<u32, TestSample>) {
    let (session, offline) = session_builder().offline().unwrap();
    session.patch(song(sound, config)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    (session, offline)
}

/// Returns the next `frames` frames of the left speaker.
fn render(offline: &mut Offline<u32, TestSample>, frames: usize) -> Vec<f32> {
    let mut left = Vec::new();
    offline.render(Samples::new(frames), |block| {
        left.extend(to_f32(block.plane(0)));
    });
    left
}

/// Returns the largest step between two frames that follow each other.
fn largest_step(values: &[f32]) -> f32 {
    let steps = values.windows(2).map(|pair| (pair[1] - pair[0]).abs());
    steps.fold(0.0, f32::max)
}

#[test]
fn a_clip_plays_its_sound_at_its_beat() {
    let (_session, mut offline) = playing(&ramp(), at(1.0));
    let heard = render(&mut offline, 4 * BEAT);
    assert!(heard[..BEAT].iter().all(|value| *value == 0.0));
    for frame in [0, 1, 1_000, 2 * BEAT - 1] {
        assert_eq!(heard[BEAT + frame], ramp_value(frame), "{frame}");
    }
    assert!(heard[3 * BEAT + 64..].iter().all(|value| *value == 0.0));
}

#[test]
fn a_clip_follows_the_transport() {
    let (session, mut offline) = playing(&ramp(), at(1.0));
    session
        .transport()
        .seek(Beat::new(1.5), At::NextBlock)
        .unwrap();
    let heard = render(&mut offline, 1_000);
    assert_eq!(heard[500], ramp_value(BEAT / 2 + 500));
    session
        .transport()
        .stop(StopMode::Pause, At::NextBlock)
        .unwrap();
    let heard = render(&mut offline, 1_000);
    assert!(heard[64..].iter().all(|value| *value == 0.0));
}

#[test]
fn each_part_of_the_configuration_is_heard() {
    let sound = ramp();
    let all = SampleLayout::new(sound.frames()).unwrap();
    let second_half = all
        .with_region(Samples::new(BEAT)..Samples::new(2 * BEAT))
        .unwrap();
    let fade = ClipFade::new(Seconds::new(0.25), Law::Linear);
    let double_speed = TimeMap::<Beat>::new([Segment {
        start: BeatDuration::ZERO,
        source: Seconds::ZERO,
        slope: SecondsPerBeat::new(1.0).unwrap(),
    }]);
    let clip = || at(0.0);
    // The frame 6000 is the middle of a fade of a quarter of a second at either end of one beat.
    let one_beat = clip().with_length(BeatDuration::new(1.0));
    for (config, frame, expected) in [
        (clip().with_layout(second_half), 100, ramp_value(BEAT + 100)),
        (clip().with_gain(Gain::new(0.5)), 100, ramp_value(100) / 2.0),
        (one_beat.clone(), BEAT + 100, 0.0),
        (clip().with_fade_in(fade), 6_000, ramp_value(6_000) / 2.0),
        (
            one_beat.with_fade_out(fade),
            18_000,
            ramp_value(18_000) / 2.0,
        ),
        (clip().with_map(double_speed.unwrap()), 100, ramp_value(200)),
    ] {
        let (_session, mut offline) = playing(&sound, config.clone());
        let heard = render(&mut offline, 2 * BEAT)[frame];
        assert!((heard - expected).abs() < 1e-4, "{heard}: {config:?}");
    }
}

#[test]
fn the_interpolation_is_heard() {
    let values: Vec<f32> = (0..BEAT).map(|frame| (frame as f32 * 1.7).sin()).collect();
    let sound = ClipSound::from(mono_sound(SampleRate::HZ_48000, &values));
    let slower = TimeMap::<Beat>::new([Segment {
        start: BeatDuration::ZERO,
        source: Seconds::ZERO,
        slope: SecondsPerBeat::new(0.35).unwrap(),
    }]);
    let config = at(0.0).with_map(slower.unwrap());
    let [cubic, sinc] = [ClipInterpolation::Cubic, ClipInterpolation::Sinc].map(|interpolation| {
        let (_session, mut offline) = playing(
            &sound,
            config
                .clone()
                .with_pitch(ClipPitch::FollowsSpeed(interpolation)),
        );
        render(&mut offline, 1_000)
    });
    assert_ne!(cubic, sinc);
}

#[test]
fn another_configuration_changes_the_clip_without_a_jump() {
    let quiet_sound = steady(0.5);
    let (session, mut offline) = playing(&quiet_sound, at(0.0));
    let before = render(&mut offline, 1_000);
    let loud = steady(0.9);
    let applied = session.patch(song(&loud, at(0.0))).unwrap().applied;
    let after = render(&mut offline, 1_000);
    assert_eq!(applied.wait().unwrap(), ChangeResult::Applied);
    assert_eq!((before[999], after[999]), (0.5, 0.9));
    let heard = [&before[900..], &after].concat();
    assert!(largest_step(&heard) < 0.02, "{}", largest_step(&heard));

    // The first one again, and then the second.
    session.patch(song(&quiet_sound, at(0.0))).unwrap();
    assert_eq!(render(&mut offline, 1_000)[999], 0.5);
    session.patch(song(&loud, at(0.0))).unwrap();
    assert_eq!(render(&mut offline, 1_000)[999], 0.9);

    // Moved away.
    session.patch(song(&loud, at(5.0))).unwrap();
    let moved = render(&mut offline, 1_000);
    assert_eq!(moved[999], 0.0);
    assert!(largest_step(&moved) < 0.02);
}

#[test]
fn a_refused_patch_leaves_the_clip_as_it_is() {
    let sound = steady(0.5);
    let (session, mut offline) = playing(&sound, at(0.0));
    render(&mut offline, 1_000);
    // The clip can play this. The graph refuses the wire after that.
    let quiet = at(0.0).with_gain(Gain::new(0.1));
    let patch = (
        clip(CLIP, sound.clone(), quiet.clone()),
        wire(CLIP.output(1), Speakers),
    );
    let refused = session.patch(patch).unwrap_err();
    assert!(matches!(
        refused,
        PatchError::MissingOutput { id: 1, index: 1 }
    ));
    assert_eq!(render(&mut offline, 1_000), [0.5; 1_000]);
    // So the same clip in a good patch is still a change.
    session.patch(song(&sound, quiet)).unwrap();
    let heard = render(&mut offline, 1_000)[999];
    assert!((heard - 0.05).abs() < 1e-6, "{heard}");
}

#[test]
fn what_the_app_sets_stays_until_a_patch_gives_another_value() {
    let sound = steady(0.5);
    let gained = |gain: f64| at(0.0).with_gain(Gain::new(gain));
    let (session, mut offline) = playing(&sound, at(0.0));
    let mut heard =
        |session: &Session<u32, TestSample>, sound: &ClipSound<TestSample>, config: ClipConfig| {
            session.patch(song(sound, config)).unwrap();
            render(&mut offline, 1_000)[999]
        };
    let assert_near = |heard: f32, value: f32| assert!((heard - value).abs() < 1e-6, "{heard}");
    let controls = session.controls(CLIP).unwrap();
    controls.now().set(gained(0.5)).unwrap();
    // The same patch again, and one that changes something else.
    assert_near(heard(&session, &sound, at(0.0)), 0.25);
    let longer = at(0.0).with_length(BeatDuration::new(9.0));
    assert_near(heard(&session, &sound, longer), 0.25);
    // A sound with other channels makes a new node, which has the value too.
    let samples = vec![0.5; 20 * BEAT];
    let block = tutti_session::tutti_buffers::Interleaved::new(&samples, ChannelCount::STEREO);
    let stereo = ClipSound::from(AudioBuf::from_interleaved(
        SampleRate::HZ_48000,
        block.unwrap(),
    ));
    assert_near(heard(&session, &stereo, at(0.0)), 0.25);
    assert_eq!(controls.now().config().gain.get(), 0.5);
    // Another gain in the patch takes over.
    assert_near(
        heard(&session, &stereo, at(0.0).with_gain(Gain::new(0.8))),
        0.4,
    );
}

#[test]
fn a_sound_that_the_app_sets_stays_until_a_patch_gives_another() {
    let sound = steady(0.5);
    let apps = steady(0.25);
    let (session, mut offline) = playing(&sound, at(0.0));
    let controls = session.controls(CLIP).unwrap();
    controls.now().set_sound(apps.clone(), at(0.0)).unwrap();
    let mut patch = |sound: &ClipSound<TestSample>, config: ClipConfig| {
        session.patch(song(sound, config)).unwrap();
        render(&mut offline, 10_000);
        controls.now().sound()
    };
    // The same patch again, one with another config, and one that needs a new node, for a clip
    // that keeps its pitch.
    assert_eq!(patch(&sound, at(0.0)), apps);
    let longer = at(0.0).with_length(BeatDuration::new(9.0));
    assert_eq!(patch(&sound, longer), apps);
    let kept = at(0.0).with_pitch(ClipPitch::Kept(VocoderSettings::new()));
    assert_eq!(patch(&sound, kept.clone()), apps);
    assert_eq!(controls.now().config().pitch, kept.pitch);
    // Another sound in the patch takes over.
    let other = steady(0.75);
    assert_eq!(patch(&other, kept), other);
}

#[test]
fn a_sound_with_other_channels_makes_a_new_node() {
    let (session, mut offline) = playing(&steady(0.5), at(0.0));
    let (left, right) = (vec![0.25; BEAT], vec![0.75; BEAT]);
    let interleaved: Vec<TestSample> = left
        .iter()
        .zip(&right)
        .flat_map(|(left, right)| [*left, *right])
        .collect();
    let block = tutti_session::tutti_buffers::Interleaved::new(&interleaved, ChannelCount::STEREO);
    let stereo = AudioBuf::from_interleaved(SampleRate::HZ_48000, block.unwrap());
    session
        .patch(song(&ClipSound::from(stereo), at(0.0)))
        .unwrap();
    let mut last = [0.0; 2];
    offline.render(Samples::new(1_000), |block| {
        last = [0, 1].map(|plane| *block.plane(plane).last().unwrap());
    });
    assert_eq!(last, [0.25, 0.75]);
}

#[test]
fn a_clip_that_cannot_play_is_refused() {
    let (session, _offline) = session_builder().offline::<u32>().unwrap();
    let refuse = |sound: &ClipSound<TestSample>, config| match session.patch(song(sound, config)) {
        Err(refused @ PatchError::Clip { id: 1, .. }) => {
            assert!(std::error::Error::source(&refused).is_some());
            let PatchError::Clip { error, .. } = refused else {
                unreachable!();
            };
            error
        }
        other => panic!("{other:?}"),
    };
    let empty = ClipSound::from(AudioBuf::<TestSample>::from_mono(SampleRate::HZ_48000, &[]));
    assert!(matches!(
        refuse(&empty, at(0.0)),
        ClipError::InvalidLayout(_)
    ));
    let slow = ClipSound::from(mono_sound(SampleRate::HZ_44100, &[0.0; 10]));
    assert!(matches!(refuse(&slow, at(0.0)), ClipError::Rate { .. }));
    let nowhere = refuse(&ramp(), at(f64::NAN));
    assert!(matches!(nowhere, ClipError::Start));
    let fade = ClipFade::new(Seconds::new(0.1), Law::Linear);
    let endless = refuse(&ramp(), at(0.0).with_fade_out(fade));
    assert!(matches!(endless, ClipError::FadeOutWithoutEnd));
    // A clip that is there is refused in the same way, and stays.
    session.patch(song(&ramp(), at(0.0))).unwrap();
    assert!(matches!(refuse(&slow, at(0.0)), ClipError::Rate { .. }));
    assert!(session.controls(CLIP).is_ok());
}

#[test]
fn what_a_faster_tempo_silences_is_counted() {
    // A segment lasts 240 frames at 120 beats a minute, and 32 at 900, which is too short.
    let short_segments = TimeMap::<Beat>::new([0.0, 0.01, 0.02].map(|start| Segment {
        start: BeatDuration::new(start),
        source: Seconds::new(start / 2.0),
        slope: SecondsPerBeat::new(0.5).unwrap(),
    }));
    let sound = steady(0.5);
    let config = at(0.0).with_map(short_segments.unwrap());
    let (session, mut offline) = playing(&sound, config);
    let clip = session.controls(CLIP).unwrap();
    render(&mut offline, 1_000);
    assert_eq!(clip.now().losses(), ClipLosses::default());
    let fast = TempoMap::constant(Bpm::new(900.0).unwrap());
    session
        .transport()
        .stop(StopMode::Pause, At::NextBlock)
        .unwrap();
    session
        .transport()
        .seek(Beat::new(0.0), At::NextBlock)
        .unwrap();
    session.transport().set_tempo(fast, At::NextBlock).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    render(&mut offline, 1_000);
    let losses = clip.now().losses();
    assert_ne!(losses.out_of_range, Samples::ZERO);
    // The node stays with another configuration, and so does what it has counted.
    session
        .patch(song(&sound, at(0.0).with_gain(Gain::new(0.5))))
        .unwrap();
    assert!(clip.now().losses().out_of_range >= losses.out_of_range);
}

/// The clip checks a change when the patch is planned, and takes it once the patch is accepted.
/// The tempo can change in between, as it does here while the same patch builds another node.
#[test]
fn a_change_that_the_clip_refused_after_all_is_asked_for_again() {
    const OTHER: Key<NoControls> = Key::new(2);
    let (session, offline) = session_builder().offline().unwrap();
    let sound = steady(0.5);
    let map = TimeMap::<Beat>::new([Segment {
        start: BeatDuration::ZERO,
        source: Seconds::ZERO,
        slope: SecondsPerBeat::new(0.5).unwrap(),
    }]);
    let config = at(0.0).with_map(map.unwrap());
    session.patch(song(&sound, config.clone())).unwrap();
    let louder = config.with_gain(Gain::new(2.0));
    let parts = (session.transport(), Arc::new(Mutex::new(offline)));
    let too_fast = node(OTHER, Uncompared(parts), |parts| {
        let (transport, offline) = &parts.0;
        let tempo = TempoMap::constant(Bpm::new(10_000_000.0).unwrap());
        transport.set_tempo(tempo, At::NextBlock).unwrap();
        offline.lock().render(Samples::new(64), |_| {});
        (Delay(0), NoControls)
    });
    session
        .patch((song(&sound, louder.clone()), too_fast))
        .unwrap();
    let controls = session.controls(CLIP).unwrap();
    assert_eq!(controls.now().config().gain, Gain::UNITY);
    let refused = session.patch(song(&sound, louder)).unwrap_err();
    assert!(matches!(
        refused,
        PatchError::Clip {
            id: 1,
            error: ClipError::Speed { .. },
        }
    ));
}

/// What another thread sets while a patch runs is there after it, beside what the patch changes.
/// Here it is set as the same patch builds another node, after it has planned the clip.
#[test]
fn what_is_set_while_a_patch_runs_stays() {
    const OTHER: Key<NoControls> = Key::new(2);
    let (session, _offline) = session_builder().offline().unwrap();
    let sound = steady(0.5);
    session.patch(song(&sound, at(0.0))).unwrap();
    let controls = session.controls(CLIP).unwrap().now().clone();
    let setter = node(OTHER, Uncompared(controls.clone()), |controls| {
        thread::scope(|scope| {
            scope.spawn(|| {
                let louder = controls.0.config().with_gain(Gain::new(2.0));
                controls.0.set(louder).unwrap();
            });
        });
        (Delay(0), NoControls)
    });
    session.patch((song(&sound, at(1.0)), setter)).unwrap();
    assert_eq!(controls.config().gain, Gain::new(2.0));
    assert_eq!(controls.config().start, Beat::new(1.0));
}
