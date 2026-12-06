//! The live analyzer: a tap with a meter's state, drained by the app.
//!
//! Every figure is analytic: a constant of an exactly representable value, or a
//! sine of 48 samples a cycle with a sample on every crest, and the frame
//! counts the render and the tap's capacity fix.

use std::num::NonZeroUsize;

use tutti_buffers::{ChannelLayout, InterleavedMut, Mono, Wave};
use tutti_graph::{TapAlign, TapOptions};
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_measure::{
    MeterError as MeasureError, PeakBlocks, PeakConfig, VectorscopeConfig, WindowedLoudnessConfig,
};
use tutti_nodes::testing::{Const, Osc, Through};
use tutti_session::{
    Analyzer, AnalyzerError, ChannelWire, Declarations, Graph, KeyError, Mention, MeterBindError,
    NodeDecl, OutputEnd, Session, TapEndError, WireStart, Wires,
};
use tutti_units::{Amplitude, Hz, SampleRate, Samples};

const RATE: SampleRate = SampleRate::SR_48K;
const BLOCK: usize = 64;

fn offline() -> Session {
    Session::builder()
        .sample_rate(RATE)
        .build()
        .expect("builds")
}

/// A constant 0.25 declared under `"src"`: no wire, only a source to tap.
fn declare_src(s: &mut Session) {
    s.patch(NodeDecl::new("src", ForkByClone(Const::mono(0.25))))
        .expect("patches");
}

/// The first output of the node `declare_src` declares.
fn src() -> OutputEnd<&'static str, ChannelWire> {
    Mention::new("src").output(0)
}

/// A patch that declares nothing: every declared node leaves, over the declick.
fn remove_all(s: &mut Session) {
    s.patch(Declarations::<&'static str, Graph>::default())
        .expect("patches");
}

/// A mono source of NaN. A `Const` of NaN is not equal to itself, so no
/// declaration can hold it.
#[derive(Clone, PartialEq)]
struct NanSource;

impl Node for NanSource {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(f32::NAN);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// A tap that keeps the source's own time and holds `capacity` frames.
fn tap(capacity: usize) -> TapOptions {
    TapOptions::new(Samples::new(capacity)).align(TapAlign::Raw)
}

/// Renders `blocks` 64-frame blocks.
fn render(s: &mut Session, blocks: usize) {
    let mut out = vec![0.0f32; BLOCK * 2];
    for _ in 0..blocks {
        s.render(&mut InterleavedMut::new(&mut out, ChannelLayout::STEREO).unwrap());
    }
}

/// A peak meter over blocks of `frames`.
fn peak_blocks(frames: usize) -> PeakConfig {
    PeakConfig::new(Samples::new(frames))
}

/// Every block's peak, in order.
fn peaks(blocks: &PeakBlocks) -> Vec<f64> {
    blocks.as_flat().iter().map(|b| b.peak().get()).collect()
}

/// A constant sine of amplitude 0.5 through a peak meter yields 0.5 for every
/// block, as each 48-sample block holds a whole cycle.
#[test]
fn a_sine_of_half_amplitude_yields_a_peak_of_half_per_item() {
    let mut s = offline();
    s.patch(NodeDecl::new(
        "osc",
        ForkByClone(Osc::sine(Hz::new(1000.0)).with_amplitude(Amplitude::new(0.5))),
    ))
    .expect("patches");
    let mut analyzer = s
        .open_analyzer(&[Mention::new("osc").output(0)], peak_blocks(48), tap(4096))
        .expect("the source exists");
    let _ = s.update();
    render(&mut s, 10);

    let items: Vec<_> = analyzer.pending().collect();
    // 640 frames: thirteen whole blocks of 48.
    assert_eq!(items.len(), 13);
    for item in &items {
        assert!(
            (item.block.peak().get() - 0.5).abs() < 1e-6,
            "{:?}",
            item.block
        );
    }
    assert_eq!(analyzer.lost(), Samples::ZERO);
}

/// A constant 0.25 has a peak of 0.25 in every block, live and offline.
#[test]
fn live_and_offline_finish_at_the_constants_peak() {
    let mut s = offline();
    declare_src(&mut s);
    let analyzer: Analyzer<_> = s
        .open_analyzer(&[src()], peak_blocks(BLOCK), tap(4096))
        .expect("the source exists");
    let _ = s.update();
    render(&mut s, 10);
    let live = analyzer.finish();

    let wave = Wave::from_mono(RATE, Mono::new(&[0.25f32; 10 * BLOCK]));
    let offline =
        tutti_fixtures::block_on(s.analyze(wave, peak_blocks(BLOCK))).expect("the wave analyzes");

    assert_eq!(peaks(&live), [0.25; 10]);
    assert_eq!(peaks(&offline), [0.25; 10]);
}

#[test]
fn a_source_missing_at_open_is_missing_source() {
    let mut s = offline();
    declare_src(&mut s);
    remove_all(&mut s);
    let refused = s
        .open_analyzer(&[src()], peak_blocks(BLOCK), tap(64))
        .unwrap_err();
    assert!(
        matches!(
            refused,
            AnalyzerError::End(TapEndError::Key(KeyError::Undeclared("src")))
        ),
        "{refused:?}"
    );
    declare_src(&mut s);
    let refused = s
        .open_analyzer(
            &[Mention::new("src").output(1)],
            peak_blocks(BLOCK),
            tap(64),
        )
        .unwrap_err();
    assert!(
        matches!(refused, AnalyzerError::End(TapEndError::Missing(_))),
        "{refused:?}"
    );
}

/// A config the graph's rate and the tap's width refuse is the meter's error,
/// and the tap is not opened: the next tap is the first the session names.
#[test]
fn a_config_the_context_refuses_opens_no_tap() {
    let mut s = offline();
    declare_src(&mut s);
    let refused = s
        .open_analyzer(&[src()], peak_blocks(0), tap(64))
        .unwrap_err();
    assert!(
        matches!(refused, AnalyzerError::Measure(MeasureError::ZeroBlock)),
        "{refused:?}"
    );
    let next = s.open_main_output_tap(Samples::new(64)).unwrap().id();

    let mut fresh = offline();
    let first = fresh.open_main_output_tap(Samples::new(64)).unwrap().id();
    assert_eq!(next, first, "the refused open minted no tap");
}

/// A stereo analysis of a mono tap has no view of it, and the tap is not
/// opened.
#[test]
fn a_view_the_tap_width_cannot_make_opens_no_tap() {
    let mut s = offline();
    declare_src(&mut s);
    let scope = VectorscopeConfig::new(NonZeroUsize::MIN);
    let refused = s.open_analyzer(&[src()], scope, tap(64)).unwrap_err();
    assert!(
        matches!(refused, AnalyzerError::Bind(MeterBindError::Width { .. })),
        "{refused:?}"
    );
    let next = s.open_main_output_tap(Samples::new(64)).unwrap().id();
    let mut fresh = offline();
    let first = fresh.open_main_output_tap(Samples::new(64)).unwrap().id();
    assert_eq!(next, first);
}

/// A NaN block is refused whole and counted in frames, the meter is untouched
/// by it, and the blocks after it still yield items: every rendered frame is
/// either refused or fed.
///
/// The NaN source's removal fades out, and the fade finishes at an update, so
/// the NaN reaches the tap for a few blocks after it is taken out.
#[test]
fn a_nan_block_is_counted_refused_and_the_next_blocks_items_arrive() {
    let mut s = offline();
    s.patch((
        NodeDecl::new("nan", ForkByClone(NanSource)),
        NodeDecl::new("through", ForkByClone(Through::mono())),
        Mention::new("nan")
            .connect(Mention::new("through"))
            .unfaded(),
    ))
    .expect("patches");
    let loudness = WindowedLoudnessConfig::new(tutti_buffers::Bed::Mono.topology());
    let mut analyzer = s
        .open_analyzer(&[Mention::new("through").output(0)], loudness, tap(4096))
        .expect("the source exists");
    let _ = s.update();
    render(&mut s, 1);
    assert_eq!(analyzer.pending().count(), 0, "a NaN block yields no item");
    assert_eq!(analyzer.refused(), Samples::new(BLOCK));

    s.patch((
        NodeDecl::new("finite", ForkByClone(Const::mono(0.25))),
        NodeDecl::new("through", ForkByClone(Through::mono())),
        Mention::new("finite")
            .connect(Mention::new("through"))
            .unfaded(),
    ))
    .expect("patches");
    let _ = s.update();
    let mut last = None;
    for _ in 0..200 {
        let _ = s.update();
        render(&mut s, 1);
        last = analyzer.pending().last().or(last);
    }
    let last = last.expect("the blocks after the NaN yield items");
    assert_eq!(
        last.frame + analyzer.refused(),
        Samples::new(201 * BLOCK),
        "every frame rendered was fed to the meter or counted refused"
    );
    assert!(analyzer.refused() >= Samples::new(BLOCK));
}

/// An app that does not drain loses what the ring cannot hold: the frames
/// rendered minus the capacity.
#[test]
fn lost_counts_the_frames_rendered_past_the_capacity() {
    let mut s = offline();
    declare_src(&mut s);
    let mut analyzer = s
        .open_analyzer(&[src()], peak_blocks(BLOCK), tap(BLOCK))
        .expect("the source exists");
    let _ = s.update();
    render(&mut s, 10);

    assert_eq!(analyzer.lost(), Samples::new(10 * BLOCK - BLOCK));
    // The capacity is what was kept: one block.
    assert_eq!(analyzer.pending().count(), 1);
    // Cumulative: a read does not clear it.
    assert_eq!(analyzer.lost(), Samples::new(10 * BLOCK - BLOCK));
}

/// Once every source is removed and the tap drained, the analyzer ends and
/// yields nothing more. The removal fades out, and the fade finishes at an update.
#[test]
fn the_analyzer_ends_after_its_source_is_removed() {
    let mut s = offline();
    declare_src(&mut s);
    let mut analyzer = s
        .open_analyzer(&[src()], peak_blocks(BLOCK), tap(4096))
        .expect("the source exists");
    let _ = s.update();
    render(&mut s, 2);
    assert_eq!(analyzer.pending().count(), 2);
    assert!(!analyzer.is_finished());

    remove_all(&mut s);
    let _ = s.update();
    for _ in 0..200 {
        let _ = s.update();
        render(&mut s, 1);
        let _ = analyzer.pending().count();
    }
    assert!(analyzer.is_finished());
    render(&mut s, 1);
    assert_eq!(analyzer.pending().count(), 0);
}
