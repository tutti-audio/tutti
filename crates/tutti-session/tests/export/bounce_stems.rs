//! Stems: a node's own output written beside the main output
//! in the same pass, through a plan tap on the main output's fork.
//!
//! What is pinned here is what only a stem has: it is the node's output and
//! not what is downstream of it, at the node's own width and in the tapped
//! order; it leaves the plan at the main output's time (so the stems sum to the
//! main output sample for sample, with the latency trimmed or not); every target
//! has the same length; the stems take the main output's gain or their own; and a
//! stem that cannot be rendered, or two files at one path, are refused by name
//! before anything is written.

use crate::bounced::bounced;
use crate::declared::{node_key, to_main};
use std::collections::HashMap;
use std::path::Path;
use tutti_codec::Encoding;
use tutti_fixtures::WavePlanes;
use tutti_session::ToMemory;

use tutti_buffers::ChannelLayout;
use tutti_buffers::FloatWidth;
use tutti_codec::IntDepth;
use tutti_codec::IntPcm;
use tutti_codec::Resample;
use tutti_codec::{Format, Pcm};
use tutti_export::{Normalize, RenderError, TargetError};
use tutti_graph_node::{Cx, ForkByClone, Io, Node, NodeKey, Prepare, Shape, Status};
use tutti_nodes::testing::{Const, Through};
use tutti_session::{
    Bounce, BounceConfigError, BounceError, BounceLatency, BounceTail, ExportClock, Graph,
    IntoPatch, MainOutput, Mention, NodeDecl, PreparedGraph, Range, Session, Stem, StemGain,
    StemKey,
};
use tutti_session::{Bounced, Destination};
use tutti_units::{Db, SampleRate, Samples, Seconds};

const RATE: SampleRate = SampleRate::SR_48K;

/// An offline stereo session at the render's rate.
fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .sample_rate(RATE)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("an offline session builds")
}

/// A three-channel node `"wide"` whose first two channels reach the main output
/// through a stereo node: the third is heard nowhere.
fn wide_on_two_outputs() -> impl IntoPatch<&'static str, Graph> {
    (
        NodeDecl::new("wide", ForkByClone(Const::frame(&[0.25, -0.5, 0.75]))),
        NodeDecl::new("ears", ForkByClone(Through::new(ChannelLayout::STEREO))),
        Mention::new("wide")
            .output(0)
            .connect(Mention::new("ears").input(0)),
        Mention::new("wide")
            .output(1)
            .connect(Mention::new("ears").input(1)),
        Mention::new("ears").connect(MainOutput),
    )
}

/// The mix into memory for `seconds`: nothing trimmed, no tail, no musical
/// time.
fn base(seconds: f64) -> Bounce {
    Bounce::new()
        .range(Range::Seconds(Seconds::new(0.0), Seconds::new(seconds)))
        .clock(ExportClock::frozen())
        .latency(BounceLatency::Keep)
        .tail(BounceTail::None)
}

/// [`base`] into memory.
fn bounce(seconds: f64) -> Bounce<NodeKey, ToMemory> {
    base(seconds).main_output(ToMemory::new())
}

/// The planes of every target a finished bounce produced, main output first.
fn planes(out: Result<Bounced<ToMemory>, BounceError>) -> Vec<Vec<Vec<f32>>> {
    let (main_output, mut done, keys) = out.expect("the bounce renders").into_parts();
    std::iter::once(main_output.to_planes())
        .chain(keys.iter().map(|key| match key {
            StemKey::Buffers(key) => done.take_buffers(key).expect("its own key").to_planes(),
            other => panic!("expected planes, got {other:?}"),
        }))
        .collect()
}

/// What a bounce is refused with, started and run on this thread.
fn refused<M: Destination<f32>>(session: &mut Session, bounce: Bounce<NodeKey, M>) -> BounceError {
    match bounced(session, bounce) {
        Err(e) => e,
        Ok(out) => panic!("expected a refusal, got {:?}", out.stems().len()),
    }
}

/// Every sample of a WAV file written by a bounce (32-bit float, so read back
/// exactly), plane after plane, and its frame count.
fn read_wav(path: &Path) -> (Vec<Vec<f32>>, usize) {
    let planes = tutti_fixtures::signal::read_wav_f32(path);
    let frames = planes.first().map_or(0, Vec::len);
    (planes, frames)
}

fn float_wav() -> Format {
    Format::Wav(Pcm::Float(FloatWidth::F32))
}

/// A source that is silent for `LATE` frames and then 1.0, and declares `LATE`
/// frames of latency: a look-ahead processor reduced to its bookkeeping. The
/// graph delays every path that does not have this latency by `LATE` frames to
/// meet it at the outputs.
#[derive(Clone, PartialEq)]
struct Late {
    pos: usize,
}

const LATE: usize = 100;

impl Node for Late {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
            .latency(tutti_units::Latency::new(Samples::new(LATE)))
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for y in io.output(0) {
            *y = if self.pos >= LATE { 1.0 } else { 0.0 };
            self.pos += 1;
        }
        Status::Modified
    }
    fn reset(&mut self) {
        self.pos = 0;
    }
}

/// Half of its mono input: what a bus or a fader downstream of a node does.
#[derive(Clone, PartialEq)]
struct Half;

impl Node for Half {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let (ins, mut outs) = io.split();
        for (o, i) in outs.get(0).iter_mut().zip(ins.get(0)) {
            *o = 0.5 * i;
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// **Stems leave the plan at the main output's time, so they sum to it.** A
/// constant 0.5 (no latency) and the `Late` step (latency [`LATE`]) both feed
/// the two outputs. The plan delays the constant by [`LATE`] frames to meet the
/// step, so with the latency kept: the constant's stem is 0 for [`LATE`] frames
/// and then 0.5 (not 0.5 from frame 0, which is the node as it leaves the node),
/// the step's is 0 then 1, and the main output is their sum, 0 then 1.5, sample for
/// sample; with the latency trimmed every one starts on its programme, and all
/// of them have the same length.
#[test]
fn stems_are_aligned_with_the_main_output_and_sum_to_it() {
    let mut session = session();
    session
        .patch((
            NodeDecl::new("steady", ForkByClone(Const::mono(0.5))),
            NodeDecl::new("late", ForkByClone(Late { pos: 0 })),
            Mention::new("steady").connect(MainOutput),
            Mention::new("late").connect(MainOutput),
        ))
        .expect("patches");
    let steady = node_key::<_, Const>(&session, "steady");
    let late = node_key::<_, Late>(&session, "late");
    let frames = 2_000;
    let seconds = Samples::new(frames).to_seconds(RATE).get();
    let stems = |bounce: Bounce<NodeKey, ToMemory>| {
        bounce
            .stem_with(Stem::new(steady))
            .stem_with(Stem::new(late))
    };

    // BounceLatency kept: the programme starts `LATE` frames in.
    let kept = planes(bounced(&mut session, stems(bounce(seconds))));
    let [main_output, constant, step] = kept.as_slice() else {
        panic!("the main output and two stems")
    };
    assert_eq!(constant.len(), 1, "a mono node's stem is mono");
    for (what, plane, before, after) in [
        ("constant", &constant[0], 0.0, 0.5),
        ("step", &step[0], 0.0, 1.0),
        ("main_output", &main_output[0], 0.0, 1.5),
    ] {
        assert_eq!(
            plane.len(),
            frames + LATE,
            "{what}: length, the kept latency on top"
        );
        assert!(
            plane[..LATE].iter().all(|&s| s == before),
            "{what}: before the programme"
        );
        assert!(
            plane[LATE..].iter().all(|&s| s == after),
            "{what}: the programme from frame {LATE}"
        );
    }
    for (i, ((m, a), b)) in main_output[0]
        .iter()
        .zip(&constant[0])
        .zip(&step[0])
        .enumerate()
    {
        assert_eq!(m.to_bits(), (a + b).to_bits(), "the stems sum at {i}");
    }
    assert_eq!(
        main_output[0], main_output[1],
        "both main output channels hear both"
    );

    // BounceLatency trimmed: the programme from frame 0, and the same length.
    let trimmed = planes(bounced(
        &mut session,
        stems(bounce(seconds).latency(BounceLatency::Graph)),
    ));
    for (what, plane, level) in [
        ("main_output", &trimmed[0][0], 1.5),
        ("constant", &trimmed[1][0], 0.5),
        ("step", &trimmed[2][0], 1.0),
    ] {
        assert_eq!(plane.len(), frames, "{what}: trimmed length");
        assert!(plane.iter().all(|&s| s == level), "{what}: from frame 0");
    }
}

/// **A stem is the node's own output, at the node's own width and in the order
/// tapped; what is downstream of it is not in it.** A constant 0.5 feeds a
/// node that halves it, which feeds the outputs: the main output and the halver's
/// stem read 0.25, and the constant's stem 0.5. A three-channel node heard on
/// two output channels is a three-channel stem, and `channels` taps some of
/// them in the order given.
#[test]
fn a_stem_is_the_nodes_own_output_and_not_what_is_downstream() {
    let mut session = session();
    session
        .patch((
            NodeDecl::new("source", ForkByClone(Const::mono(0.5))),
            NodeDecl::new("half", ForkByClone(Half)),
            Mention::new("source")
                .output(0)
                .connect(Mention::new("half").input(0)),
            Mention::new("half").connect(MainOutput),
            wide_on_two_outputs(),
        ))
        .expect("patches");
    let source = node_key::<_, Const>(&session, "source");
    let half = node_key::<_, Half>(&session, "half");
    let wide = node_key::<_, Const>(&session, "wide");

    let out = planes(bounced(
        &mut session,
        bounce(0.01)
            .stem_with(Stem::new(source))
            .stem_with(Stem::new(half))
            .stem_with(Stem::new(wide))
            .stem_with(Stem::new(wide).channels([2, 0])),
    ));
    let [main_output, source_stem, half_stem, wide_stem, picked] = out.as_slice() else {
        panic!("the main output and four stems")
    };
    assert_eq!(
        main_output.len(),
        2,
        "the main output is the main output's width"
    );
    assert!(
        main_output[0].iter().all(|&s| s == 0.25 + 0.25),
        "0.25 and 0.25"
    );
    assert!(
        source_stem[0].iter().all(|&s| s == 0.5),
        "before the halver"
    );
    assert!(half_stem[0].iter().all(|&s| s == 0.25), "the halver's own");
    assert_eq!(
        wide_stem.len(),
        3,
        "the node's width, not the main output's"
    );
    for (plane, level) in wide_stem.iter().zip([0.25, -0.5, 0.75]) {
        assert!(plane.iter().all(|&s| s == level), "channel at {level}");
    }
    assert_eq!(picked.len(), 2, "two channels tapped");
    assert!(picked[0].iter().all(|&s| s == 0.75), "channel 2 first");
    assert!(picked[1].iter().all(|&s| s == 0.25), "then channel 0");
}

/// **A stem whose channels cannot be placed on its layout is refused when it
/// renders, never truncated**: three discrete channels onto a mono file have
/// no placement, and a topology of another width than the tapped channels is
/// not them. Nothing is written for either.
#[test]
fn a_stem_that_cannot_be_placed_is_refused_not_truncated() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session();
    session.patch(wide_on_two_outputs()).expect("patches");
    let wide = node_key::<_, Const>(&session, "wide");
    let to_mono = Stem::new(wide).to(tutti_codec::ToFile::new(dir.path().join("mono.wav"))
        .encoding(Encoding::new(float_wav()).width(ChannelLayout::MONO)));
    let wrong_width = Stem::new(wide)
        .to(tutti_codec::ToFile::new(dir.path().join("two.wav"))
            .encoding(Encoding::new(float_wav())))
        .topology(tutti_buffers::ChannelTopology::default_for(ChannelLayout::STEREO).unwrap());
    for stem in [to_mono, wrong_width] {
        let b = bounce(0.01).stem_with(stem);
        match refused(&mut session, b) {
            BounceError::Export(RenderError::Target { output: 1, why }) => {
                assert!(
                    matches!(why, TargetError::Placement(_) | TargetError::Lanes { .. }),
                    "{why:?}"
                );
            }
            other => panic!("expected the stem's target refused, got {other:?}"),
        }
    }
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "untouched"
    );
}

/// **Every target is the same length after the same resample**, and a stem
/// takes its own format: the main output as a 16-bit file, a stem as 32-bit float,
/// both converted to 44.1 kHz from 48 kHz, are the same number of frames, and
/// the float stem holds the node's level exactly.
#[test]
fn every_target_has_the_same_length_and_a_stem_its_own_format() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session();
    let node = to_main(&mut session, "node", Const::mono(0.5));
    let main_output = dir.path().join("main_output.wav");
    let stem = dir.path().join("stem.wav");
    let done = bounced(
        &mut session,
        base(0.25)
            .main_output(
                tutti_codec::ToFile::new(&main_output).encoding(
                    Encoding::new(Format::Wav(Pcm::Int(IntPcm::new(IntDepth::Int16))))
                        .resample(Resample::to(tutti_units::SampleRate::SR_44K1)),
                ),
            )
            .stem_with(Stem::new(node).to(tutti_codec::ToFile::new(&stem).encoding(
                Encoding::new(float_wav()).resample(Resample::to(tutti_units::SampleRate::SR_44K1)),
            ))),
    )
    .expect("renders");
    assert_eq!(done.stems().len(), 1);

    let main_output_spec = hound::WavReader::open(&main_output).unwrap().spec();
    assert_eq!(
        (
            main_output_spec.bits_per_sample,
            main_output_spec.sample_rate
        ),
        (16, 44_100)
    );
    let (planes, frames) = read_wav(&stem);
    let main_output_frames = hound::WavReader::open(&main_output).unwrap().duration() as usize;
    assert_eq!(frames, main_output_frames, "one length for every target");
    assert_eq!(planes.len(), 1, "the node's width");
    // The resampler's edges ring; its middle is the node's constant.
    let middle = &planes[0][frames / 4..3 * frames / 4];
    assert!(middle.iter().all(|&s| (s - 0.5).abs() < 1e-3));
}

/// **A quick stem follows the main output's resample and replaces by default**: with a
/// main output resampled to 44.1 kHz, `stem(node, path)` is written at 44.1 kHz and the same
/// bounce runs twice over the same paths.
#[test]
fn a_quick_stem_follows_the_main_outputs_resample_and_replaces_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session();
    let node = to_main(&mut session, "node", Const::mono(0.5));
    let main_output = dir.path().join("main_output.wav");
    let stem = dir.path().join("stem.wav");
    for _ in 0..2 {
        bounced(
            &mut session,
            base(0.25)
                .main_output(tutti_codec::ToFile::new(&main_output).encoding(
                    Encoding::new(float_wav()).resample(Resample::to(SampleRate::SR_44K1)),
                ))
                .stem(node, &stem),
        )
        .expect("a replacing bounce runs again over its own files");
    }
    let spec = hound::WavReader::open(&stem).unwrap().spec();
    assert_eq!(spec.sample_rate, 44_100, "the main output's resample");
}

/// **A quick stem keeps the node's own width when the main output states its channels**: a
/// main output written as stereo gives a mono node's stem one channel.
#[test]
fn a_quick_stem_is_at_the_nodes_width_whatever_channels_the_main_output_states() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session();
    let node = to_main(&mut session, "node", Const::mono(0.5));
    let stem = dir.path().join("stem.wav");
    bounced(
        &mut session,
        base(0.05)
            .main_output(
                tutti_codec::ToFile::new(dir.path().join("main_output.wav")).encoding(
                    Encoding::new(float_wav()).channels(tutti_buffers::ChannelSet::default_for(
                        tutti_buffers::ChannelLayout::STEREO,
                    )),
                ),
            )
            .stem(node, &stem),
    )
    .expect("bounces");
    assert_eq!(hound::WavReader::open(&stem).unwrap().spec().channels, 1);
}

/// **Shared gain keeps the balance; each measures its own.** Two constants
/// 0.5 and 0.25 feed the outputs (a main output of 0.75). With `Shared` the stems
/// are written with the main output's gain: the files are 0.5 and 0.25 times it,
/// still summing to the main output's samples, and all three report one gain. With
/// `Each` each stem is measured alone: the quieter one is given twice the
/// loud one's gain (the same shape at half the level), and both land on the
/// same peak. `None` writes them as rendered.
#[test]
fn shared_gain_keeps_the_balance_and_each_measures_its_own() {
    let mut session = session();
    session
        .patch((
            NodeDecl::new("loud", ForkByClone(Const::mono(0.5))),
            NodeDecl::new("quiet", ForkByClone(Const::mono(0.25))),
            Mention::new("loud").connect(MainOutput),
            Mention::new("quiet").connect(MainOutput),
        ))
        .expect("patches");
    let loud = node_key::<_, Const>(&session, "loud");
    let quiet = node_key::<_, Const>(&session, "quiet");
    let target = Normalize::peak(Db::new(-6.0));
    let dir = tempfile::tempdir().unwrap();
    // The three files' samples, and the gain each reports.
    let run = |session: &mut Session, tag: &str, gain: StemGain| {
        let paths =
            ["main_output", "loud", "quiet"].map(|n| dir.path().join(format!("{tag}-{n}.wav")));
        let done = bounced(
            session,
            base(0.1)
                .main_output(
                    tutti_codec::ToFile::new(&paths[0]).encoding(Encoding::new(float_wav())),
                )
                .normalize(target)
                .stem_with(
                    Stem::new(loud)
                        .to(tutti_codec::ToFile::new(&paths[1])
                            .encoding(Encoding::new(float_wav())))
                        .gain(gain),
                )
                .stem_with(
                    Stem::new(quiet)
                        .to(tutti_codec::ToFile::new(&paths[2])
                            .encoding(Encoding::new(float_wav())))
                        .gain(gain),
                ),
        )
        .expect("renders");
        let (main_output, done, keys) = done.into_parts();
        let gains: Vec<Option<Db>> = std::iter::once(main_output.gain)
            .chain(keys.iter().map(|key| match key {
                StemKey::File(key) => done.file(key).expect("its own key").gain,
                other => panic!("expected a file, got {other:?}"),
            }))
            .collect();
        let levels = paths.clone().map(|p| {
            let plane = read_wav(&p).0.swap_remove(0);
            plane[plane.len() / 2]
        });
        (paths, gains, levels)
    };
    // The stems are `f32`: the gain narrows once.
    let amp = |db: Db| db.to_amplitude().get() as f32;

    let (paths, gains, [main_output, loud_level, quiet_level]) =
        run(&mut session, "shared", StemGain::Shared);
    let g = gains[0].expect("the main output was normalized");
    assert_eq!(
        gains,
        [Some(g); 3],
        "one gain for the main output and both stems"
    );
    assert!(
        (main_output - 0.75 * amp(g)).abs() < 1e-5,
        "the main output's gain"
    );
    assert!((loud_level - 0.5 * amp(g)).abs() < 1e-5, "the loud stem's");
    assert!(
        (quiet_level - 0.25 * amp(g)).abs() < 1e-5,
        "the quiet stem's"
    );
    let [m, a, b] = paths.map(|p| read_wav(&p).0.swap_remove(0));
    for ((m, a), b) in m.iter().zip(&a).zip(&b) {
        assert!(
            (m - (a + b)).abs() < 1e-6,
            "the stems sum to the main output"
        );
    }

    let (_, gains, [_, loud_level, quiet_level]) =
        run(&mut session, "each", StemGain::Each(target));
    let (loud_gain, quiet_gain) = (gains[1].unwrap(), gains[2].unwrap());
    assert!(
        (quiet_gain.get() - loud_gain.get() - 6.0206).abs() < 0.01,
        "half the level, twice the gain: {loud_gain:?} {quiet_gain:?}"
    );
    assert!(
        (loud_level - quiet_level).abs() < 1e-4,
        "both land on one peak: {loud_level} {quiet_level}"
    );

    let (_, gains, [_, loud_level, quiet_level]) = run(&mut session, "raw", StemGain::None);
    assert_eq!(gains[1..], [None, None]);
    assert_eq!((loud_level, quiet_level), (0.5, 0.25));
}

/// **A request that cannot work is refused by name before any fork**: a
/// shared gain with no normalized main output, a normalize of a stem held in
/// memory, a stem file with no format anywhere, and two targets at one path
/// (the main output and a stem, or two stems).
#[test]
fn a_request_that_cannot_work_is_refused_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = |n: &str| dir.path().join(n);
    let mut session = session();
    let node = to_main(&mut session, "node", Const::mono(0.5));
    fn why<M: Destination<f32>>(session: &mut Session, b: Bounce<NodeKey, M>) -> BounceConfigError {
        match refused(session, b) {
            BounceError::Config(why) => why,
            other => panic!("expected a refusal by name, got {other:?}"),
        }
    }

    assert_eq!(
        why(
            &mut session,
            base(0.01)
                .main_output(
                    tutti_codec::ToFile::new(path("m.wav")).encoding(Encoding::new(float_wav()))
                )
                .stem_with(
                    Stem::new(node)
                        .to(tutti_codec::ToFile::new(path("s.wav"))
                            .encoding(Encoding::new(float_wav())))
                        .gain(StemGain::Shared),
                ),
        ),
        BounceConfigError::SharedGainWithoutMainOutput
    );
    assert_eq!(
        why(
            &mut session,
            base(0.01)
                .main_output(
                    tutti_codec::ToFile::new(path("one.wav")).encoding(Encoding::new(float_wav()))
                )
                .stem(node, path("one.wav")),
        ),
        BounceConfigError::DuplicatePath(path("one.wav"))
    );
    assert_eq!(
        why(
            &mut session,
            base(0.01)
                .main_output(
                    tutti_codec::ToFile::new(path("m.wav")).encoding(Encoding::new(float_wav()))
                )
                .stem(node, path("two.wav"))
                .stem(node, path("two.wav")),
        ),
        BounceConfigError::DuplicatePath(path("two.wav"))
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "untouched"
    );
}

/// **A host names nodes its own way and resolves them once**: `map`
/// turns a bounce over names into one over keys, and the first node it cannot
/// resolve is its error, with nothing started.
#[test]
fn a_host_resolves_its_own_names_once() {
    let mut session = session();
    let kick = to_main(&mut session, "kick", Const::mono(0.5));
    let keys: HashMap<&str, _> = HashMap::from([("kick", kick)]);

    let named = |name| Bounce::<&str>::new().stem_with(Stem::new(name));
    let resolved = named("kick")
        .main_output(ToMemory::new())
        .range(Range::Seconds(Seconds::new(0.0), Seconds::new(0.01)))
        .clock(ExportClock::frozen())
        .map(|name| keys.get(name).copied().ok_or(name))
        .expect("kick is a node");
    let out = planes(bounced(&mut session, resolved));
    assert!(out[1][0].iter().all(|&s| s == 0.5), "the kick's stem");

    let unresolved = named("snare").map(|name| keys.get(name).copied().ok_or(name));
    assert_eq!(unresolved.err(), Some("snare"));
}

/// **An edit that removes a stem's node is refused by name**, not rendered as
/// silence: the start's check passed, and the taps open on the edited fork.
#[test]
fn a_node_the_edit_removed_is_refused_where_the_taps_open() {
    let mut session = session();
    let node = to_main(&mut session, "node", Const::mono(0.5));
    let b = bounce(0.01).stem_with(Stem::new(node)).edit(Box::new(
        move |prepared: PreparedGraph<'_>| {
            prepared.editor.remove(node);
        },
    ));
    match refused(&mut session, b) {
        BounceError::Config(BounceConfigError::StemNotInGraph { node: gone }) => {
            assert_eq!(gone, node)
        }
        other => panic!("expected StemNotInGraph, got {other:?}"),
    }
}

/// **A quick stem is the main output's file at another path.** A main output that states its
/// encoding gives the stem that format whatever the stem's name says; one that states none has
/// each file resolved by its own extension, and a stem whose extension names no format fails
/// the bounce's start before any file is made.
#[test]
fn a_quick_stem_follows_the_main_outputs_encoding_and_an_unknown_extension_fails_the_start() {
    let mut session = session();
    let node = to_main(&mut session, "node", Const::mono(0.5));
    let dir = tempfile::tempdir().unwrap();
    let error = bounced(
        &mut session,
        base(0.01)
            .main_output(tutti_codec::ToFile::new(dir.path().join("m.wav")))
            .stem(node, dir.path().join("s.xyz")),
    )
    .map(|_| ())
    .expect_err("no format names the extension");
    assert!(
        matches!(
            &error,
            BounceError::Export(tutti_export::RenderError::Encode(
                tutti_codec::EncodeError::UnknownExtension { extension }
            )) if extension == "xyz"
        ),
        "{error:?}"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let stem = dir.path().join("s.stem");
    bounced(
        &mut session,
        base(0.01)
            .main_output(
                tutti_codec::ToFile::new(dir.path().join("m.xyz"))
                    .encoding(Encoding::new(float_wav())),
            )
            .stem(node, &stem),
    )
    .expect("the main output's stated encoding names the format");
    let bytes = std::fs::read(&stem).unwrap();
    assert_eq!(
        &bytes[..4],
        b"RIFF",
        "the stem is the main output's format, not its own name's"
    );
}

/// **A `create_new` main output makes its stems `create_new`: an existing stem file fails the
/// start with `Exists` and is left whole.**
#[test]
fn a_create_new_main_output_refuses_an_existing_stem_file() {
    let mut session = session();
    let node = to_main(&mut session, "node", Const::mono(0.5));
    let dir = tempfile::tempdir().unwrap();
    let drums = dir.path().join("drums.wav");
    std::fs::write(&drums, b"old bytes").unwrap();
    let error = bounced(
        &mut session,
        base(0.01)
            .main_output(tutti_codec::ToFile::new(dir.path().join("mix.wav")).create_new())
            .stem(node, &drums),
    )
    .map(|_| ())
    .expect_err("the stem file exists");
    assert!(
        matches!(
            &error,
            BounceError::Export(tutti_export::RenderError::Encode(
                tutti_codec::EncodeError::Exists { path }
            )) if *path == drums
        ),
        "{error:?}"
    );
    assert_eq!(std::fs::read(&drums).unwrap(), b"old bytes");
}

/// **A default main output replaces an existing stem file and leaves nothing beside it.**
#[test]
fn a_default_main_output_replaces_an_existing_stem_file_and_leaves_nothing_beside_it() {
    let mut session = session();
    let node = to_main(&mut session, "node", Const::mono(0.5));
    let dir = tempfile::tempdir().unwrap();
    let drums = dir.path().join("drums.wav");
    std::fs::write(&drums, b"old bytes").unwrap();
    bounced(
        &mut session,
        base(0.01)
            .main_output(tutti_codec::ToFile::new(dir.path().join("mix.wav")))
            .stem(node, &drums),
    )
    .expect("the stem replaces the old file");
    assert_eq!(&std::fs::read(&drums).unwrap()[..4], b"RIFF");
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["drums.wav", "mix.wav"]);
}
