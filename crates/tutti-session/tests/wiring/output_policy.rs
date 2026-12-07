//! The output policy: where the mix lands, set through
//! `session.policy::<OutputPolicy>()` and applied by `update`, live.
//!
//! Every figure is analytic: a `Const` writes a known value per channel and the
//! expected frame is written out from the ITU rules and the ramp's formula.

use crate::sources::feed;
use tutti_buffers::Float;
use tutti_buffers::InterleavedMut;
use tutti_buffers::{Bed, ChannelIndex, ChannelLayout, MAX_CHANNELS, MaxBlock};
use tutti_engine::{OutputMap, RoutingError};
use tutti_session::Target;
use tutti_session::{
    OutputPolicy, OutputPolicyError, Session, SessionBuilder, SetRefusal, ValueError,
    ValueErrorKind,
};
use tutti_units::{Amplitude, SampleRate, Samples};

/// The output policy error a write was refused with.
fn refused(result: Result<(), ValueError<&'static str>>) -> OutputPolicyError {
    match result.expect_err("the write is refused").kind {
        ValueErrorKind::Refused(SetRefusal::OutputPolicy(error)) => error,
        other => panic!("expected an output policy refusal, got {other:?}"),
    }
}

const RATE: SampleRate = SampleRate::SR_48K;

fn offline(builder: SessionBuilder, device: u16) -> Session {
    builder
        .sample_rate(RATE)
        .outputs(ChannelLayout::from(device))
        .max_block(MaxBlock::of(Samples::new(64)))
        .build()
        .unwrap()
}

/// Renders `frames` frames after an update, returning the last frame heard.
fn last_frame(session: &mut Session, device: u16, frames: usize) -> Vec<f32> {
    let _ = session.update();
    let width = usize::from(device);
    let mut out = vec![-9.0f32; width * frames];
    session.render(&mut InterleavedMut::new(&mut out, ChannelLayout::from(device)).unwrap());
    out[width * (frames - 1)..].to_vec()
}

/// A monitor format and a map are heard on the device and change nothing the
/// main output is: a tap on the main output reads the six channels as fed.
#[test]
fn monitoring_changes_what_is_heard_and_never_the_main_output() {
    let mut s = offline(Session::builder(), 6);
    feed(&mut s, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    let mut tap = s
        .open_main_output_tap(Samples::new(4_096))
        .expect("the sources exist")
        .into_reader();
    assert_eq!(last_frame(&mut s, 6, 128), [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);

    let policy = OutputPolicy {
        monitor: Some(Bed::Stereo.topology()),
        map: OutputMap::channels([2, 3]).unwrap(),
        ..OutputPolicy::default()
    };
    s.set(s.policy::<OutputPolicy>().to(policy)).unwrap();
    let m = f32::MINUS_3_DB;
    let (l, r) = (1.0 + m * 3.0 + m * 5.0, 2.0 + m * 3.0 + m * 6.0);
    // Heard once the routing's crossfade (the declick length) has run out: the
    // stereo fold on outputs 3 and 4, silence elsewhere.
    assert_eq!(last_frame(&mut s, 6, 512), [0.0, 0.0, l, r, 0.0, 0.0]);

    // The main output is as fed, every frame the tap holds.
    let mut frame = [0.0f32; 6];
    let mut seen = 0;
    let layout = tap.layout();
    while tap
        .pop_into(InterleavedMut::new(&mut frame, layout).unwrap())
        .unwrap()
        .get()
        == 1
    {
        assert_eq!(frame, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0], "frame {seen}");
        seen += 1;
    }
    assert!(seen > 0, "the tap read the main output");
}

/// The policy is checked against the device when it is set: a map that names an
/// output the device lacks, a width that is not what is heard. Nothing is kept.
#[test]
fn a_policy_that_does_not_fit_the_device_is_refused_when_set() {
    let s = offline(Session::builder(), 2);
    let map = OutputPolicy {
        monitor: Some(Bed::Stereo.topology()),
        map: OutputMap::channels([2, 3]).unwrap(),
        ..OutputPolicy::default()
    };
    assert_eq!(
        refused(s.set(s.policy::<OutputPolicy>().to(map))),
        OutputPolicyError::Routing(RoutingError::MapPast {
            output: 2,
            device: ChannelLayout::STEREO
        })
    );
    let wide = OutputPolicy {
        map: OutputMap::channels([0, 1, 2]).unwrap(),
        ..OutputPolicy::default()
    };
    assert_eq!(
        refused(s.set(s.policy::<OutputPolicy>().to(wide))),
        OutputPolicyError::Routing(RoutingError::MapWidth {
            map: 3,
            heard: ChannelLayout::STEREO
        })
    );
    assert_eq!(
        s.get(s.policy::<OutputPolicy>()).unwrap(),
        OutputPolicy::default()
    );
}

/// A mute ramps to silence over the declick length and the dim scales the
/// rest, live, written at the call: the frames in between are the shared ramp's
/// closed form (frame `k` reads step `k + 1`) and each ends on its target.
#[test]
fn a_mute_and_a_dim_ramp_and_settle() {
    let mut s = offline(Session::builder(), 2);
    feed(&mut s, &[1.0, 1.0]);
    assert_eq!(last_frame(&mut s, 2, 64), [1.0, 1.0]);

    s.set((
        s.output(ChannelIndex::of(0)).mute().to(true),
        s.dim().gain().to(Amplitude::new(0.5)),
        s.dim().engaged().to(true),
    ))
    .unwrap();
    assert!(s.get(s.output(ChannelIndex::of(0)).mute()).unwrap());
    assert_eq!(s.get(s.dim().gain()).unwrap(), Amplitude::new(0.5));
    let n = tutti_graph_node::declick_frames(RATE).get();
    let mut out = vec![0.0f32; 2 * (n + 8)];
    s.render(&mut InterleavedMut::new(&mut out, ChannelLayout::STEREO).unwrap());
    // Left ramps from unity to silence; right from unity to the dim.
    let ramp = |to: f64| {
        let mut ramp = tutti_dsp::Ramp::new(1.0f64);
        ramp.retarget_in(to, u32::try_from(n).unwrap());
        ramp
    };
    let (left, right) = (ramp(0.0), ramp(0.5));
    for k in 0..n + 8 {
        let step = u32::try_from(k + 1).unwrap();
        assert_eq!(out[2 * k], left.at(step) as f32, "left, frame {k}");
        assert_eq!(out[2 * k + 1], right.at(step) as f32, "right, frame {k}");
    }
    assert_eq!(&out[2 * n..2 * n + 2], [0.0, 0.5]);
}

/// A gain that is NaN, infinite or negative is refused at the call by name,
/// for a strip and for the dim, and nothing is stored; silence is a gain.
#[test]
fn a_gain_that_is_not_a_gain_is_refused_at_the_call() {
    let s = offline(Session::builder(), 2);
    let strip = s.output(ChannelIndex::of(1)).gain();
    let dim = s.dim().gain();
    let kind = |result: Result<(), ValueError<&'static str>>| result.unwrap_err().kind;
    for (bad, refusal) in [
        (f64::NAN, SetRefusal::NotFinite),
        (f64::INFINITY, SetRefusal::NotFinite),
        (f64::NEG_INFINITY, SetRefusal::NotFinite),
        (-1.0, SetRefusal::OutOfRange),
    ] {
        let bad = Amplitude::new(bad);
        assert_eq!(kind(s.set(strip.to(bad))), ValueErrorKind::Refused(refusal));
        assert_eq!(kind(s.set(dim.to(bad))), ValueErrorKind::Refused(refusal));
    }
    assert_eq!(s.get(strip).unwrap(), Amplitude::UNITY);
    assert_eq!(s.get(dim).unwrap(), Amplitude::UNITY);
    s.set((strip.to(Amplitude::SILENT), dim.to(Amplitude::SILENT)))
        .unwrap();
    assert_eq!(s.get(strip).unwrap(), Amplitude::SILENT);
}

/// A cell of an output the device does not have is refused at the call, by
/// name, for each of a strip's three targets, and the strip of an output it has
/// is written; a whole batch with one such write lands none of it.
#[test]
fn a_strip_past_the_device_is_refused_at_the_call() {
    let s = offline(Session::builder(), 2);
    let past = ChannelIndex::of(2);
    let want = ValueErrorKind::Refused(SetRefusal::OutputPast {
        output: past,
        device: ChannelLayout::STEREO,
    });
    let strip = s.output(past);
    assert_eq!(
        s.set(strip.gain().to(Amplitude::UNITY)).unwrap_err().kind,
        want
    );
    assert_eq!(s.set(strip.mute().to(true)).unwrap_err().kind, want);
    assert_eq!(s.set(strip.solo().to(true)).unwrap_err().kind, want);
    let held = s.output(ChannelIndex::of(1)).mute();
    let batch = s.set((held.to(true), strip.solo().to(true)));
    assert_eq!(batch.unwrap_err().kind, want);
    assert!(!s.get(held).unwrap(), "the batch landed none of it");
    s.set(held.to(true)).unwrap();
    assert!(s.get(held).unwrap());

    // An output the engine has no cell for is past the device the same way.
    let beyond = ChannelIndex::new(MAX_CHANNELS).unwrap();
    let want = ValueErrorKind::Refused(SetRefusal::OutputPast {
        output: beyond,
        device: ChannelLayout::STEREO,
    });
    assert_eq!(
        s.set(s.output(beyond).gain().to(Amplitude::UNITY))
            .unwrap_err()
            .kind,
        want
    );
}

/// Mute beats solo and a solo silences the others, heard through the session:
/// the figures settle on the targets once the declick has run.
#[test]
fn a_solo_silences_the_others_and_a_mute_beats_it() {
    let mut s = offline(Session::builder(), 2);
    feed(&mut s, &[1.0, 1.0]);
    assert_eq!(last_frame(&mut s, 2, 64), [1.0, 1.0]);
    let (left, right) = (ChannelIndex::of(0), ChannelIndex::of(1));
    s.set(s.output(right).solo().to(true)).unwrap();
    assert_eq!(last_frame(&mut s, 2, 512), [0.0, 1.0]);
    s.set(s.output(right).mute().to(true)).unwrap();
    assert_eq!(last_frame(&mut s, 2, 512), [0.0, 0.0], "mute beats solo");
    s.set((
        s.output(right).solo().to(false),
        s.output(right).mute().to(false),
    ))
    .unwrap();
    s.set(s.output(left).gain().to(Amplitude::new(0.25)))
        .unwrap();
    assert_eq!(last_frame(&mut s, 2, 512), [0.25, 1.0]);
}

/// A level that is not a gain is refused when the policy is set, even with no
/// monitor to use it, and the policy in force is kept.
#[test]
fn a_level_that_is_not_a_gain_is_refused_when_set() {
    use tutti_buffers::{FoldError, FoldLevel, FoldLevels};
    let s = offline(Session::builder(), 2);
    let policy = OutputPolicy {
        levels: FoldLevels {
            surround: Amplitude::new(f64::NAN),
            ..FoldLevels::default()
        },
        ..OutputPolicy::default()
    };
    assert_eq!(
        refused(s.set(s.policy::<OutputPolicy>().to(policy))),
        OutputPolicyError::Routing(RoutingError::Fold(FoldError::NotAGain {
            level: FoldLevel::Surround
        }))
    );
    assert_eq!(
        s.get(s.policy::<OutputPolicy>()).unwrap(),
        OutputPolicy::default()
    );
}
