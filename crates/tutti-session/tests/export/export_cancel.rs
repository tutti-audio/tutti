//! Stopping a bounce and reading its progress (`BounceHandle`), on an
//! offline session. No hardware and no sleeps: a node in the graph cancels
//! the job from inside the render, at a block the test picks.

use crate::bounced::bounced;
use crate::declared::to_main;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use tutti_codec::{Encoding, ToFile};
use tutti_fixtures::block_on;
use tutti_session::ToMemory;

use tutti_buffers::ChannelLayout;
use tutti_codec::IntDepth;
use tutti_codec::IntPcm;
use tutti_codec::{Format, Pcm};
use tutti_export::{GRAPH_MAX_BLOCK, Normalize, Stage};
use tutti_graph_node::{Cx, Io, Node, NodeKey, Prepare, Shape, Status};
use tutti_session::{Bounce, BounceError, BounceHandle, BounceTail, ExportClock, Range, Session};
use tutti_units::{Db, Frame, SampleRate, Samples};

const RATE: SampleRate = SampleRate::SR_48K;
const BLOCKS: usize = 20;

/// A node that cancels the export it renders in when it processes its
/// `at`th block (counting across exports), and writes DC. Forked by clone,
/// so the fork shares the counter and the handle.
#[derive(Clone)]
struct CancelAt {
    at: usize,
    blocks: Arc<AtomicUsize>,
    handle: Arc<OnceLock<BounceHandle>>,
}

impl PartialEq for CancelAt {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
            && Arc::ptr_eq(&self.blocks, &other.blocks)
            && Arc::ptr_eq(&self.handle, &other.handle)
    }
}

impl Node for CancelAt {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).tail(tutti_units::Tail::Unbounded)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.25);
        if self.blocks.fetch_add(1, Ordering::SeqCst) + 1 == self.at {
            self.handle.get().expect("the handle was set").cancel();
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

struct Rig {
    session: Session,
    node: tutti_graph_node::NodeKey,
    blocks: Arc<AtomicUsize>,
    handle: Arc<OnceLock<BounceHandle>>,
}

fn rig(at: usize) -> Rig {
    let mut session = Session::builder()
        .sample_rate(RATE)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .unwrap();
    let blocks = Arc::new(AtomicUsize::new(0));
    let handle = Arc::new(OnceLock::new());
    let node = CancelAt {
        at,
        blocks: Arc::clone(&blocks),
        handle: Arc::clone(&handle),
    };
    let node = to_main(&mut session, "node", node);
    Rig {
        session,
        node,
        blocks,
        handle,
    }
}

/// The format every file of these bounces is written as.
const FORMAT: Format = Format::Wav(Pcm::Int(IntPcm::new(IntDepth::Int16)));

/// A bounce of `BLOCKS` graph blocks: stereo, nothing trimmed and no tail
/// (the node reports an unbounded one), on a frozen clock.
fn bounce() -> Bounce {
    Bounce::new()
        .range(Range::Frames(
            Frame::new(0),
            Frame::new((BLOCKS * GRAPH_MAX_BLOCK.get()) as u64),
        ))
        .sample_rate(RATE)
        .clock(ExportClock::frozen())
        .tail(BounceTail::None)
}

fn file_request(path: &Path, normalize: Option<Normalize>) -> Bounce<NodeKey, ToFile> {
    let bounce = bounce().main_output(tutti_codec::ToFile::new(
        path,
        Encoding::new(FORMAT).width(ChannelLayout::STEREO),
    ));
    match normalize {
        Some(n) => bounce.normalize(n),
        None => bounce,
    }
}

const TOTAL: Samples = Samples::new(BLOCKS * 1024);

/// A cancel from inside the render stops it at the end of that block, the
/// outcome is `Cancelled`, the partial file is gone, the token is released
/// (a following export starts and completes), and the reading froze where
/// the render stopped (the render's entry: a reading comes every 4096 frames,
/// and three blocks are fewer).
#[test]
fn a_cancel_stops_the_render_and_frees_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.wav");
    let mut r = rig(3);

    let job = r.session.bounce(file_request(&path, None)).unwrap();
    let handle = job.handle();
    r.handle.set(handle.clone()).ok();
    assert!(
        handle.progress().is_none(),
        "nothing before the first block"
    );
    assert!(matches!(
        r.session.bounce(file_request(&path, None)),
        Err(BounceError::InFlight)
    ));

    let rendered = block_on(job);
    assert_eq!(
        r.blocks.load(Ordering::SeqCst),
        3,
        "stopped at the third block"
    );
    assert!(
        matches!(
            r.session.bounce(file_request(&path, None)),
            Err(BounceError::InFlight)
        ),
        "the token lives until the main thread applies the render"
    );
    let outcome = r.session.apply(rendered);
    assert!(matches!(outcome, Err(BounceError::Cancelled)));
    assert!(!path.exists(), "no partial file");
    let seen = handle.progress().unwrap();
    assert_eq!(seen.stage(), Stage::Rendering);
    assert_eq!(seen.frames(), Some((Samples::new(0), TOTAL)));

    // The next export is not refused, and runs to its end.
    bounced(&mut r.session, file_request(&path, None)).unwrap();
    assert!(path.exists());
    assert_eq!(r.blocks.load(Ordering::SeqCst), 3 + BLOCKS);
}

/// A job cancelled before it runs renders nothing and builds nothing.
#[test]
fn a_job_cancelled_before_it_runs_renders_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("b.wav");
    let mut r = rig(usize::MAX);
    let job = r.session.bounce(file_request(&path, None)).unwrap();
    job.handle().cancel();
    let outcome = r.session.apply(block_on(job));
    assert!(matches!(outcome, Err(BounceError::Cancelled)));
    assert_eq!(r.blocks.load(Ordering::SeqCst), 0);
    assert!(!path.exists());
    assert!(
        r.session.bounce(file_request(&path, None)).is_ok(),
        "the token is released"
    );
}

/// A rendering to memory stops the same way.
#[test]
fn a_buffer_export_cancels() {
    let mut r = rig(2);
    let job = r
        .session
        .bounce(bounce().main_output(ToMemory::new().channels(
            tutti_buffers::ChannelSet::default_for(ChannelLayout::STEREO),
        )))
        .unwrap();
    r.handle.set(job.handle()).ok();
    let outcome = r.session.apply(block_on(job));
    assert!(matches!(outcome, Err(BounceError::Cancelled)));
    assert_eq!(r.blocks.load(Ordering::SeqCst), 2);
}

/// A render nobody cancels reports its stage and ends on 1.0 in the
/// finalizing stage, with and without normalize; the handle holds what the
/// pipeline last delivered, the one reading the session does not weight
/// itself.
#[test]
fn progress_ends_at_one_in_the_finalizing_stage() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = rig(usize::MAX);

    for (name, normalize) in [
        ("p.wav", None),
        ("n.wav", Some(Normalize::peak(Db::new(-6.0)))),
    ] {
        let job = r
            .session
            .bounce(file_request(&dir.path().join(name), normalize))
            .unwrap();
        let handle = job.handle();
        let outcome = r.session.apply(block_on(job)).unwrap();
        drop(outcome);
        let last = handle.progress().unwrap();
        assert_eq!(
            (last.stage(), last.fraction()),
            (Stage::Finalizing, 1.0),
            "{name}"
        );
    }
}

/// A bounce of the main output and a stem of the node into `dir`, normalized when
/// `normalize` is set (the stem then takes the main output's gain, so the pass
/// keeps both for its measurement).
fn with_stem(r: &Rig, dir: &Path, normalize: bool) -> Bounce<NodeKey, ToFile> {
    let gain = if normalize {
        tutti_session::StemGain::Shared
    } else {
        tutti_session::StemGain::None
    };
    let bounce = bounce()
        .main_output(tutti_codec::ToFile::new(
            dir.join("main_output.wav"),
            Encoding::new(FORMAT).width(ChannelLayout::STEREO),
        ))
        .stem_with(
            tutti_session::Stem::new(r.node)
                .to(tutti_codec::ToFile::new(
                    dir.join("stem.wav"),
                    Encoding::new(FORMAT),
                ))
                .gain(gain),
        );
    if normalize {
        bounce.normalize(Normalize::peak(Db::new(-6.0)))
    } else {
        bounce
    }
}

/// **A cancel stops a bounce with stems like one without, and leaves no file
/// of any target**: neither the main output nor the stem, and no temporary or
/// spill beside them, for a cancel inside the render (streamed and
/// normalized: the pass keeps the audio in the second) and for one before the
/// job runs. The token is released, and a bounce after it is not refused.
#[test]
fn a_cancel_leaves_no_file_of_any_target() {
    for normalize in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut r = rig(3);
        let job = r
            .session
            .bounce(with_stem(&r, dir.path(), normalize))
            .unwrap();
        r.handle.set(job.handle()).ok();
        let outcome = r.session.apply(block_on(job));
        assert!(
            matches!(outcome, Err(BounceError::Cancelled)),
            "normalize {normalize}"
        );
        assert_eq!(r.blocks.load(Ordering::SeqCst), 3, "stopped at block 3");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "normalize {normalize}: nothing is left beside the targets"
        );
        assert!(
            r.session
                .bounce(with_stem(&r, dir.path(), normalize))
                .is_ok(),
            "the token is released"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let mut r = rig(usize::MAX);
    let job = r.session.bounce(with_stem(&r, dir.path(), false)).unwrap();
    job.handle().cancel();
    let outcome = r.session.apply(block_on(job));
    assert!(matches!(outcome, Err(BounceError::Cancelled)));
    assert_eq!(r.blocks.load(Ordering::SeqCst), 0, "nothing rendered");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    // And one nobody cancels lands both files.
    let request = with_stem(&r, dir.path(), false);
    bounced(&mut r.session, request).unwrap();
    assert!(dir.path().join("main_output.wav").exists());
    assert!(dir.path().join("stem.wav").exists());
}
