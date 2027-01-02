//! Clips that keep their pitch at another speed.

use crate::TestSample;
use crate::support::session_builder;
use crate::support::{mono_sound, to_f32};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::support::play_once;
use tutti_session::tutti_buffers::AudioBuf;
use tutti_session::tutti_graph::{SampleRate, Samples};
use tutti_session::tutti_nodes_clip::{ClipError, ClipInterpolation};
use tutti_session::tutti_stream::MemorySource;
use tutti_session::tutti_timeline::{At, SecondsPerBeat, Segment, TimeMap};
use tutti_session::{
    ClipConfig, ClipControls, ClipLosses, ClipPitch, ClipSound, IntoPatch, Key, Offline,
    PatchError, Session, Speakers, VocoderSettings, clip, wire,
};
use tutti_units::{Beat, BeatDuration, Gain, Seconds};

const CLIP: Key<ClipControls<TestSample>> = Key::new(1);

/// The frames of a beat at 120 beats a minute.
const BEAT: usize = 24_000;

/// The frames of a wave of the tone.
const WAVE: usize = 100;

/// Twenty beats of a tone, or of silence from frame `end` on.
fn tone_until(end: usize) -> AudioBuf<TestSample> {
    let angle = |frame: usize| frame as f32 * std::f32::consts::TAU / WAVE as f32;
    let mut values: Vec<f32> = (0..20 * BEAT)
        .map(|frame| 0.5 * angle(frame).sin())
        .collect();
    values[end..].fill(0.0);
    mono_sound(SampleRate::HZ_48000, &values)
}

fn tone() -> AudioBuf<TestSample> {
    tone_until(20 * BEAT)
}

/// A sound from beat 0 on, `speed` times as fast as it was recorded.
fn at_speed(speed: f64, pitch: ClipPitch) -> ClipConfig {
    let map = TimeMap::<Beat>::new([Segment {
        start: BeatDuration::ZERO,
        source: Seconds::ZERO,
        slope: SecondsPerBeat::new(0.5 * speed).unwrap(),
    }]);
    ClipConfig::new(Beat::ZERO)
        .with_map(map.unwrap())
        .with_pitch(pitch)
}

fn song(
    sound: &ClipSound<TestSample>,
    config: ClipConfig,
) -> impl IntoPatch<u32, TestSample> + use<> {
    (clip(CLIP, sound.clone(), config), wire(CLIP, Speakers))
}

fn render(offline: &mut Offline<u32, TestSample>, frames: usize) -> Vec<f32> {
    let mut left = Vec::new();
    offline.render(Samples::new(frames), |block| {
        left.extend(to_f32(block.plane(0)));
    });
    left
}

/// Waits until a clip that keeps its pitch is ready, and plays the song.
fn play(session: &Session<u32, TestSample>, offline: &mut Offline<u32, TestSample>) {
    let clip = session.controls(CLIP).unwrap();
    assert!(!clip.now().is_ready());
    for _ in 0..20 {
        render(offline, 512);
        if clip.now().is_ready() {
            session.transport().play(At::NextBlock).unwrap();
            return;
        }
    }
    panic!("it is never ready");
}

/// Returns how often the values go from below zero to above.
fn count_waves(values: &[f32]) -> usize {
    let pairs = values.windows(2);
    pairs.filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0).count()
}

#[test]
fn a_kept_pitch_is_the_same_at_any_speed() {
    let sound = ClipSound::from(tone());
    for speed in [0.5, 1.0, 2.0] {
        let waves = [
            ClipPitch::Kept(VocoderSettings::new()),
            ClipPitch::FollowsSpeed(ClipInterpolation::default()),
        ]
        .map(|pitch| {
            let (session, mut offline) = session_builder().offline().unwrap();
            session.patch(song(&sound, at_speed(speed, pitch))).unwrap();
            match pitch {
                ClipPitch::Kept(_) => play(&session, &mut offline),
                _ => {
                    // It has nothing to prepare, so it is ready before any block.
                    assert!(session.controls(CLIP).unwrap().now().is_ready());
                    session.transport().play(At::NextBlock).unwrap();
                }
            }
            let heard = render(&mut offline, BEAT);
            let losses = session.controls(CLIP).unwrap().now().losses();
            assert_eq!(losses, ClipLosses::default());
            count_waves(&heard) as f64
        });
        let as_recorded = (BEAT / WAVE) as f64;
        for (count, expected) in waves.into_iter().zip([as_recorded, as_recorded * speed]) {
            assert!(
                (count - expected).abs() <= 3.0,
                "{waves:?} at speed {speed}"
            );
        }
    }
}

#[test]
fn a_clip_with_a_kept_pitch_lasts_as_long_as_its_map_says() {
    // Two beats of tone and then silence, at half speed.
    let sound = ClipSound::from(tone_until(2 * BEAT));
    let (session, mut offline) = session_builder().offline().unwrap();
    let config = at_speed(0.5, ClipPitch::Kept(VocoderSettings::new()));
    session.patch(song(&sound, config)).unwrap();
    play(&session, &mut offline);
    let heard = render(&mut offline, 6 * BEAT);
    let last_loud = heard.iter().rposition(|value| value.abs() > 0.1).unwrap();
    assert!(last_loud.abs_diff(4 * BEAT) < 1_500, "{last_loud}");
}

#[test]
fn a_streamed_clip_with_a_kept_pitch_sounds_as_a_loaded_one() {
    let render_all = |to_sound: &dyn Fn(&Session<u32, TestSample>) -> ClipSound<TestSample>| {
        let (session, mut offline) = session_builder().offline().unwrap();
        let sound = to_sound(&session);
        let config = at_speed(1.5, ClipPitch::Kept(VocoderSettings::new()));
        session.patch(song(&sound, config.clone())).unwrap();
        play(&session, &mut offline);
        let mut heard = render(&mut offline, 2 * BEAT);
        session
            .transport()
            .seek(Beat::new(7.0), At::NextBlock)
            .unwrap();
        heard.extend(render(&mut offline, BEAT));
        session
            .patch(song(&sound, config.with_gain(Gain::new(0.5))))
            .unwrap();
        heard.extend(render(&mut offline, BEAT));
        let losses = session.controls(CLIP).unwrap().now().losses();
        assert_eq!(losses.not_loaded, Samples::ZERO);
        (heard, losses)
    };
    let (loaded, losses) = render_all(&|_| ClipSound::from(tone()));
    let (streamed, streamed_losses) = render_all(&|session| {
        let audio = tone();
        let open = move || Ok::<_, io::Error>(MemorySource::new(audio.clone()));
        session.stream(open).wait().unwrap()
    });
    assert!(loaded.iter().any(|value| value.abs() > 0.4));
    let first_other = loaded.iter().zip(&streamed).position(|(a, b)| a != b);
    assert_eq!(first_other, None);
    assert_eq!(streamed_losses, losses);
}

#[test]
fn another_pitch_or_speed_is_heard_in_the_song_that_plays() {
    let sound = ClipSound::from(tone());
    let (session, mut offline) = session_builder().offline().unwrap();
    let kept = at_speed(2.0, ClipPitch::Kept(VocoderSettings::new()));
    session.patch(song(&sound, kept.clone())).unwrap();
    play(&session, &mut offline);
    let mut count = |config: ClipConfig| {
        session.patch(song(&sound, config)).unwrap();
        render(&mut offline, BEAT / 4);
        count_waves(&render(&mut offline, BEAT))
    };
    let as_recorded = BEAT / WAVE;
    let follows_speed = count(at_speed(
        2.0,
        ClipPitch::FollowsSpeed(ClipInterpolation::default()),
    ));
    assert!(
        follows_speed.abs_diff(2 * as_recorded) <= 3,
        "{follows_speed}"
    );
    let is_kept_again = count(kept.clone());
    assert!(is_kept_again.abs_diff(as_recorded) <= 3, "{is_kept_again}");
    // A refused change leaves the clip as it is.
    let too_fast = at_speed(5.0, ClipPitch::Kept(VocoderSettings::new()));
    let refused = session.patch(song(&sound, too_fast)).unwrap_err();
    assert!(matches!(
        refused,
        PatchError::Clip {
            id: 1,
            error: ClipError::Speed { .. }
        }
    ));
    let heard = render(&mut offline, BEAT);
    assert!(count_waves(&heard).abs_diff(as_recorded) <= 3);
    session
        .patch(song(&sound, kept.with_gain(Gain::new(0.0))))
        .unwrap();
    assert_eq!(render(&mut offline, 1_000)[999], 0.0);
}

#[test]
fn what_cannot_be_read_is_told_by_the_fault_and_not_counted() {
    let (session, mut offline) = session_builder().offline().unwrap();
    let open_count = AtomicUsize::new(0);
    let audio = tone();
    // It opens once, to be looked at.
    let open = move || match open_count.fetch_add(1, Ordering::SeqCst) {
        0 => Ok(MemorySource::new(audio.clone())),
        _ => Err(io::Error::other("the disk is gone")),
    };
    let sound = session.stream(open).wait().unwrap();
    let config = at_speed(1.5, ClipPitch::Kept(VocoderSettings::new()));
    // The sound keeps the source that it was looked at with for the first clip: one of another
    // session takes it, so that the clip of the song has to open its own.
    play_once(&sound, &config);
    session.patch(song(&sound, config)).unwrap();
    session.transport().play(At::NextBlock).unwrap();
    assert_eq!(render(&mut offline, 1_000), [0.0; 1_000]);
    let clip = session.controls(CLIP).unwrap();
    assert!(clip.now().fault().is_some());
    assert_eq!(clip.now().losses(), ClipLosses::default());
}

#[test]
fn another_gain_does_not_start_a_clip_again() {
    let render_with = |change: fn(ClipConfig) -> ClipConfig| {
        let sound = ClipSound::from(tone());
        let (session, mut offline) = session_builder().offline().unwrap();
        let config = at_speed(1.3, ClipPitch::Kept(VocoderSettings::new()));
        session.patch(song(&sound, config.clone())).unwrap();
        play(&session, &mut offline);
        render(&mut offline, BEAT);
        session.patch(song(&sound, change(config))).unwrap();
        render(&mut offline, BEAT)
    };
    let unchanged = render_with(|config| config);
    let quieter = render_with(|config| config.with_gain(Gain::new(0.5)));
    // The old gain fades out first.
    let pairs = unchanged.iter().zip(&quieter).skip(2_000);
    let first_other = pairs
        .map(|(a, b)| (a / 2.0 - b).abs())
        .position(|error| error > 1e-5);
    assert_eq!(first_other, None);
}
