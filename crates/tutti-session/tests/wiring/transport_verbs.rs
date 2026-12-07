//! The session's transport verbs: `set_tempo`, `locate`, `play`, `stop` and
//! the one timed form, `schedule`.

use tutti_buffers::InterleavedMut;
use tutti_buffers::{ChannelLayout, MaxBlock};
use tutti_music::LoopRange;
use tutti_session::Session;
use tutti_session::Target;
use tutti_timeline::{FadeOut, MotionCommand};
use tutti_timeline::{LoopRegion, TimedError};
use tutti_units::{Beat, Bpm, Frame, SampleRate, Samples};

fn offline() -> Session {
    Session::builder()
        .max_block(MaxBlock::of(Samples::new(1_000)))
        .build()
        .expect("builds")
}

/// A block of the offline session in beats at 60 BPM: the playhead describes a
/// render call's first frame, so it stands one block behind the frames rendered.
const BLOCK_BEATS: f64 = 1_000.0 / 48_000.0;

fn render(s: &mut Session, frames: usize) {
    let mut block = vec![0.0f32; 1_000 * 2];
    for _ in 0..frames / 1_000 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    }
}

/// **The verbs drive the playhead on the project's tempo.** At 60 BPM a beat
/// is one second: a locate to beat 2 then a play, and one second rendered, is
/// the playhead at beat 3; a stop holds it there.
#[test]
fn locate_play_and_stop_move_the_playhead_on_the_set_tempo() {
    let mut s = offline();
    crate::tempo::set_tempo(&mut s, Bpm::of(60.0)).expect("not following");
    s.locate(Beat::new(2.0)).unwrap();
    s.play().unwrap();
    render(&mut s, 48_000);
    let beat = s.playhead().beat().get();
    assert!((beat - (3.0 - BLOCK_BEATS)).abs() < 1e-3, "{beat}");

    s.stop(FadeOut::Immediate).unwrap();
    render(&mut s, 2_000);
    let held = s.playhead().beat().get();
    render(&mut s, 10_000);
    assert_eq!(s.playhead().beat().get(), held, "stopped");
}

/// **A scheduled play starts on its frame, not at the next block**: a play
/// scheduled at frame 24 000 of a 60 BPM transport leaves the playhead at
/// half a beat after one second.
#[test]
fn a_scheduled_play_starts_on_its_frame() {
    let mut s = offline();
    crate::tempo::set_tempo(&mut s, Bpm::of(60.0)).expect("not following");
    s.schedule(Frame::new(24_000), MotionCommand::Play).unwrap();
    render(&mut s, 48_000);
    let beat = s.playhead().beat().get();
    assert!((beat - (0.5 - BLOCK_BEATS)).abs() < 1e-3, "{beat}");
}

/// **A beat schedules as it stands**: a stop scheduled at beat 1 of a rolling
/// 60 BPM transport halts the playhead there.
#[test]
fn a_stop_scheduled_at_a_beat_halts_there() {
    let mut s = offline();
    crate::tempo::set_tempo(&mut s, Bpm::of(60.0)).expect("not following");
    s.schedule(Beat::new(1.0), MotionCommand::stop_unfaded())
        .unwrap();
    s.play().unwrap();
    render(&mut s, 3_000);
    render(&mut s, 45_000);
    render(&mut s, 5_000);
    let beat = s.playhead().beat().get();
    assert!((beat - 1.0).abs() < 1e-3, "{beat}");
    assert!(!s.playhead().playing(), "the stop landed");
}

/// **The session's playhead is one read of the last block.** At 60 BPM a beat
/// is a second: a locate to beat 2 and a play, then two 1 000-frame blocks,
/// reads rolling at the second block's first frame, beat 2 + 1 000 / 48 000,
/// frame 1 000 and seconds equal to the beat. A stop reads stopped with its
/// beat, frame and seconds from that same block.
#[test]
fn the_playhead_is_one_read_of_the_last_block() {
    let mut s = offline();
    crate::tempo::set_tempo(&mut s, Bpm::of(60.0)).expect("not following");
    s.locate(Beat::new(2.0)).unwrap();
    s.play().unwrap();
    render(&mut s, 2_000);
    let p = s.playhead();
    assert!(p.playing());
    assert_eq!(p.frame(), Frame::new(1_000));
    assert!((p.beat().get() - (2.0 + 1_000.0 / 48_000.0)).abs() < 1e-9);
    assert!((p.seconds().get() - p.beat().get()).abs() < 1e-9);
    assert!(p.at().is_some());

    s.stop(FadeOut::Immediate).unwrap();
    render(&mut s, 1_000);
    let p = s.playhead();
    assert!(
        !p.playing(),
        "the stop and the beat it left are one snapshot"
    );
    assert_eq!(p.frame(), Frame::new(2_000));
    assert!((p.beat().get() - (2.0 + 2_000.0 / 48_000.0)).abs() < 1e-9);
    assert_eq!(
        p.beat_now(p.at().unwrap() + 500_000),
        p.beat(),
        "stopped holds"
    );
}

/// **A session that renders nothing has a resting playhead**, a value and not
/// a panic: stopped at the origin with no clock reading, and `beat_now` holds
/// the origin.
#[test]
fn a_session_that_has_not_rendered_reads_a_resting_playhead() {
    let s = Session::builder()
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds");
    let p = s.playhead();
    assert!(!p.playing());
    assert_eq!(
        (p.beat(), p.frame(), p.at()),
        (Beat::new(0.0), Frame::new(0), None)
    );
    assert_eq!(s.beat_now(), Beat::new(0.0));
}

/// **Setting the loop target wraps a rolling render at the loop's end.** At 60 BPM a beat is
/// one second (48 000 frames): looping beats 0 to 1 and rolling for 1.5 s ends
/// at beat 0.5 (frame 72 000 is half a pass past the wrap at frame 48 000),
/// where an unlooped transport would read beat 1.5.
#[test]
fn a_set_loop_target_wraps_a_rolling_render_at_the_loops_end() {
    let mut looped = offline();
    crate::tempo::set_tempo(&mut looped, Bpm::of(60.0)).expect("not following");
    let range = LoopRange::try_from(Beat::new(0.0)..Beat::new(1.0)).unwrap();
    looped
        .set(
            looped
                .transport_handle()
                .looping()
                .to(LoopRegion::new(range, true)),
        )
        .unwrap();
    let _published = looped.update();
    looped.play().unwrap();
    render(&mut looped, 72_000);
    let beat = looped.playhead().beat().get();
    assert!((beat - (0.5 - BLOCK_BEATS)).abs() < 1e-3, "looped: {beat}");

    let mut free = offline();
    crate::tempo::set_tempo(&mut free, Bpm::of(60.0)).expect("not following");
    free.play().unwrap();
    render(&mut free, 72_000);
    let beat = free.playhead().beat().get();
    assert!(
        (beat - (1.5 - BLOCK_BEATS)).abs() < 1e-3,
        "unlooped: {beat}"
    );
}

/// **Disarming the loop target stops the wrapping and keeps the bounds.**
/// Looped over beats 0 to 1, half a second in (beat 0.5), the loop is disarmed: one more second
/// rolls on to beat 1.5 instead of wrapping to 0.5; the bounds stay as set.
#[test]
fn disarming_the_loop_target_stops_wrapping_and_keeps_the_bounds() {
    let mut s = offline();
    crate::tempo::set_tempo(&mut s, Bpm::of(60.0)).expect("not following");
    let range = LoopRange::try_from(Beat::new(0.0)..Beat::new(1.0)).unwrap();
    let looping = s.transport_handle().looping();
    s.set(looping.to(LoopRegion::new(range, true))).unwrap();
    let _published = s.update();
    s.play().unwrap();
    render(&mut s, 24_000);
    s.set(looping.to(LoopRegion::new(range, false))).unwrap();
    let _published = s.update();
    render(&mut s, 48_000);
    let beat = s.playhead().beat().get();
    assert!((beat - (1.5 - BLOCK_BEATS)).abs() < 1e-3, "{beat}");
    let region = s.transport_handle().loop_region();
    assert_eq!(region.bounds(), range, "the bounds are kept");
    assert!(!region.is_armed());
}

/// **A play timed at a beat while the transport is stopped is refused where it
/// is made.** A beat has a frame only while the transport rolls, so such a play
/// waits for a playback only it can start, and would stay pending.
/// `Session::schedule` names that, for a play and for a locate that rolls,
/// sends nothing, and still takes a command that does not start playback (a
/// stop) and a play timed at a frame.
#[test]
fn a_play_at_a_beat_on_a_stopped_transport_is_refused() {
    let mut s = offline();
    crate::tempo::set_tempo(&mut s, Bpm::of(60.0)).expect("not following");

    assert_eq!(
        s.schedule(Beat::new(1.0), MotionCommand::Play),
        Err(TimedError::BeatWhileStopped(MotionCommand::Play))
    );
    let roll = MotionCommand::play_from(Beat::new(0.0));
    assert_eq!(
        s.schedule(Beat::new(2.0), roll),
        Err(TimedError::BeatWhileStopped(roll))
    );
    assert_eq!(
        s.transport_handle().scheduled_outstanding(),
        0,
        "nothing sent"
    );

    assert!(
        s.schedule(Beat::new(4.0), MotionCommand::stop_unfaded())
            .is_ok()
    );
    assert!(s.schedule(Frame::new(48_000), MotionCommand::Play).is_ok());
}

/// **A play at a beat straight after `play()` is taken**, before any block has
/// rendered: the session knows it started the transport. It fires at its beat
/// (at 60 BPM, beat 1 is frame 48 000): pending after half a second, applied
/// after 1.25 s. A `stop()` after it makes a later beat play refused again.
#[test]
fn a_play_at_a_beat_right_after_play_is_taken_and_fires() {
    let mut s = offline();
    crate::tempo::set_tempo(&mut s, Bpm::of(60.0)).expect("not following");
    s.play().unwrap();
    s.schedule(Beat::new(1.0), MotionCommand::Play).unwrap();
    // The play and the timed play, neither applied yet.
    assert_eq!(s.transport_handle().scheduled_outstanding(), 2);
    render(&mut s, 24_000);
    assert_eq!(s.transport_handle().scheduled_outstanding(), 1, "not yet");
    render(&mut s, 36_000);
    assert_eq!(s.transport_handle().scheduled_outstanding(), 0, "fired");

    s.stop(FadeOut::Immediate).unwrap();
    render(&mut s, 2_000);
    assert!(s.schedule(Beat::new(9.0), MotionCommand::Play).is_err());
}
