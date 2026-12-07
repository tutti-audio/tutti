//! The session's graph properties, with no host: the edit flag, the
//! replacement retry, and what a fork renders.

#[cfg(feature = "export")]
use crate::bounced::{bounced, first_frames};
use crate::committed::committed;
use std::sync::Arc;
use tutti_buffers::MaxBlock;
#[cfg(feature = "export")]
use tutti_fixtures::WavePlanes;
use tutti_session::Target;

use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_buffers::MAX_CHANNELS;
use tutti_graph::Fade;
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_nodes::testing::{Const, Osc};
use tutti_session::{
    MainOutput, Mention, NodeDecl, ReplaceRefused, Session, SessionEvent, WireStart as _, Wires,
    main_output_width,
};
use tutti_units::{Drive, Hz, Real, SampleRate, Samples};

const RATE: SampleRate = SampleRate::SR_48K;

/// An offline session `outputs` wide at 48 kHz.
fn session(outputs: usize) -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::clamped(outputs))
        .outputs(ChannelLayout::clamped(outputs))
        .sample_rate(RATE)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// The session is `Send`: a host may build it on one thread and hand it to
/// its main thread. The `Device`'s `!Send` is its own
/// `compile_fail` doctest.
#[test]
fn a_session_is_send() {
    fn send<T: Send>() {}
    send::<Session>();
}

/// An app's own key type names a session, and `Send` follows the clock alone.
#[test]
fn a_session_takes_an_app_key_type() {
    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
    struct MyKey(u32);
    fn assert_send<T: Send>() {}
    assert_send::<Session<MyKey, tutti_session::Offline>>();
}

/// The drive a node builds with, when its declaration gives none.
const BUILT_WITH: f64 = 1.0;

// ---- stimulus nodes ---------------------------------------------------------

/// A node that cannot run above 90 kHz: its `prepare` panics there, which is
/// how a re-prepare poisons an editor.
#[derive(Clone, PartialEq)]
struct Grenade;

impl Node for Grenade {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, prepare: &Prepare) {
        assert!(prepare.sample_rate().get() < 90_000.0, "no such rate");
    }
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// A source whose one output is its `Drive` param, declared by a config, so a patch
/// declares it under a key: its
/// `generation` is structure (a change swaps the node), `events` its event
/// outputs (a change is another shape) and `token` is held to see when the
/// node is dropped.
#[derive(Clone)]
pub struct Pot {
    events: u16,
    cells: PotCells,
    _token: Option<Arc<()>>,
}

#[derive(Clone, Debug, tutti_graph_node::Params)]
#[params(node = Pot, cells = PotCells)]
pub struct PotConfig {
    #[param(Drive, default = Drive::new(BUILT_WITH))]
    drive: Drive,
    #[option(default = 0)]
    generation: u32,
    #[option(default = 0)]
    events: u16,
    #[option(default = None)]
    token: Option<Arc<()>>,
}

impl From<PotConfig> for Pot {
    fn from(config: PotConfig) -> Self {
        Self {
            events: config.events,
            cells: PotCells::from_config(&config),
            _token: config.token.clone(),
        }
    }
}

impl Node for Pot {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
            .events(0, self.events)
            .param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(f32::from_unit(self.cells.drive.load()));
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

/// `config` declared under "pot" and wired to the main output.
fn pot(config: PotConfig) -> impl tutti_session::IntoPatch<&'static str, tutti_session::Graph> {
    (
        NodeDecl::new("pot", config),
        Mention::new("pot").connect(MainOutput).unfaded(),
    )
}

/// An offline session with a [`Pot`] declared and playing at the main output,
/// its first plan sent and played: the running node a swap fades from.
fn playing_pot() -> Session {
    let mut s = session(1);
    s.patch(pot(PotConfig::new())).expect("patches");
    assert!(matches!(s.update().as_slice(), [SessionEvent::Committed]));
    let mut out = [0.0f32];
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    assert_eq!(f64::from(out[0]), BUILT_WITH, "the pot plays");
    s
}

/// `main_output_width` is `max(project, device)` clamped to
/// `1..=MAX_CHANNELS`; each row is one way the rule is load-bearing.
#[test]
fn main_output_width_takes_the_wider_side_within_the_scratch_bounds() {
    let cases: &[(ChannelLayout, ChannelLayout, usize, &str)] = &[
        (
            ChannelLayout::STEREO,
            ChannelLayout::from(6u16),
            6,
            "a wider device widens the main output: a stereo project on a 5.1 device \
             must render all six, or the top four are permanently silent",
        ),
        (
            ChannelLayout::from_count(6),
            ChannelLayout::STEREO,
            6,
            "a wider project is kept and folded, not clamped",
        ),
        (
            ChannelLayout::EMPTY,
            ChannelLayout::from(6u16),
            6,
            "an unset project width falls through to the device",
        ),
        (
            ChannelLayout::EMPTY,
            ChannelLayout::STEREO,
            2,
            "an unset project width falls through to the device",
        ),
        (
            ChannelLayout::from_count(64),
            ChannelLayout::from(32u16),
            MAX_CHANNELS,
            "nothing exceeds the render scratch",
        ),
        (
            ChannelLayout::EMPTY,
            ChannelLayout::EMPTY,
            1,
            "the main output is never zero wide: a zero-output main output would render \
             nothing at all",
        ),
    ];
    for &(project, device, expected, why) in cases {
        assert_eq!(
            main_output_width(project, device),
            expected,
            "main_output_width({} channels, {} channels): {why}",
            project.count(),
            device.count()
        );
    }
}

// ---- the edit flag ------------------------------------------------------------

/// **An edit between two updates is committed by the next update.** One
/// commit, and the edit is what renders; an update with no edit sends no plan.
#[test]
fn an_edit_between_updates_is_committed_by_the_next() {
    let mut s = session(1);
    let level = |key, value| {
        (
            NodeDecl::new(key, ForkByClone(Const::mono(value))).unfaded(),
            Mention::new(key).connect(MainOutput).unfaded(),
        )
    };
    s.patch(level("a", 1.0)).unwrap();
    let _ = s.update();

    s.patch(level("b", 2.0)).unwrap();
    let events = s.update();
    assert_eq!(committed(&events), 1, "one commit");
    let mut out = [0.0f32];
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    assert_eq!(out[0], 2.0, "the edit is what renders");

    let sent: usize = (0..3).map(|_| committed(&s.update())).sum();
    assert_eq!(sent, 0, "an update with no edit sends no plan");
}

// ---- replacements ---------------------------------------------------------------

/// **A replace during a re-prepare lands on a later update**, its params
/// addressed under the key: the graph an engine runs changing rate, and a replace before the executor has handed its
/// units back. The call returns the key; the update that lands it sends
/// `Replaced`.
///
/// `Editor::replace` refuses while re-preparing and consumes its unit, so
/// without the wait the new unit would be lost.
#[test]
fn a_replace_during_a_re_prepare_lands_on_a_later_update() {
    let mut s = playing_pot();
    let pot_key = s.key::<PotConfig>(&"pot").expect("declared");
    let mut out = [0.0f32];

    // The rate changes on the running graph: the first half is sent, and
    // the executor has not run it yet.
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    let patched = s
        .patch(pot(PotConfig::new().drive(Drive::new(3.0)).generation(1)))
        .expect("the node is declared");
    assert_eq!(patched.rebuilt, ["pot"]);
    assert_eq!(
        s.key::<PotConfig>(&"pot").unwrap().erase(),
        pot_key.erase(),
        "the key names the incoming node at once"
    );

    // Update by update through the re-prepare: the executor checks its units
    // out (a silent block), the editor sends them back, the executor
    // resumes. The replacement waits until an update finds the graph resumed.
    assert!(s.update().is_empty());
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    assert!(s.update().is_empty());
    s.set(pot_key.drive().to(Drive::new(7.0))).unwrap();
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    assert_eq!(
        f64::from(out[0]),
        BUILT_WITH,
        "the old unit plays on, as it was: the write is the incoming node's"
    );

    let events = s.update();
    match events.as_slice() {
        [SessionEvent::Replaced { key }, SessionEvent::Committed] => {
            assert_eq!(*key, "pot");
        }
        other => panic!("landed once the graph resumed: {other:?}"),
    }
    for _ in 0..512 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    assert_eq!(
        out[0], 7.0,
        "the incoming knob sounds with what was written to its key while it waited"
    );
    s.set(pot_key.drive().to(Drive::new(9.0))).unwrap();
    for _ in 0..512 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    assert_eq!(out[0], 9.0, "its params are addressed under the key");
}

/// **Removing a node purges the replacements parked on it**: the graph
/// re-prepares, a replacement waits, the node is removed, and the later updates
/// report no `ReplaceFailed` for it (before, the retry failed `NoSuchNode`
/// and dropped the incoming node then); the incoming node is dropped at the
/// removal.
#[test]
fn removing_a_node_purges_the_replacements_parked_on_it() {
    let mut s = session(1);
    s.patch(pot(PotConfig::new())).expect("patches");
    assert!(matches!(s.update().as_slice(), [SessionEvent::Committed]));
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    let token = Arc::new(());
    s.patch(pot(PotConfig::new()
        .drive(Drive::new(3.0))
        .generation(1)
        .token(Some(Arc::clone(&token)))))
        .expect("the node is declared");

    let removed = s
        .patch(tutti_session::Declarations::<
            &'static str,
            tutti_session::Graph,
        >::default())
        .unwrap();
    assert_eq!(removed.removed, ["pot"]);
    assert_eq!(Arc::strong_count(&token), 1, "the incoming node dropped");

    let mut out = [0.0f32];
    for _ in 0..8 {
        let events = s.update();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, SessionEvent::ReplaceFailed { .. })),
            "{events:?}"
        );
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
}

/// **A fade over a node of another shape is refused, and a zero fade cuts**:
/// the default declick is not zero, so a default swap across a shape change is
/// `ShapeChanged` naming both shapes, with the running node, its values and its
/// controls untouched; the same swap with a zero-length fade lands as a plain
/// swap, and the incoming node sounds from the first frame after the commit.
#[test]
fn a_fade_over_a_shape_change_is_refused_and_a_zero_fade_cuts() {
    let mut s = playing_pot();
    let pot_key = s.key::<PotConfig>(&"pot").expect("declared");
    let patched = s
        .patch(pot(PotConfig::new().events(1)))
        .expect("the node is declared");
    let [
        (
            key,
            ReplaceRefused::ShapeChanged {
                running, incoming, ..
            },
        ),
    ] = patched.unconverged.as_slice()
    else {
        panic!("the swap is refused: {:?}", patched.unconverged);
    };
    assert_eq!(*key, "pot");
    assert_eq!(running.event_out, 0);
    assert_eq!(incoming.event_out, 1);

    // Nothing changed: the pot is still the node, still steerable.
    s.set(pot_key.drive().to(Drive::new(4.0))).unwrap();
    assert!(s.update().is_empty());
    let mut out = [0.0f32];
    // A write ramps over the declick, then holds.
    for _ in 0..512 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    assert_eq!(out[0], 4.0, "the refused swap left the running pot");

    let cut = Fade::new(Samples::ZERO);
    let patched = s
        .patch((
            NodeDecl::new("pot", PotConfig::new().drive(Drive::new(0.0)).events(1)).fade(cut),
            Mention::new("pot").connect(MainOutput).unfaded(),
        ))
        .expect("a cut over a shape change is accepted");
    assert_eq!(patched.rebuilt, ["pot"]);
    assert!(matches!(s.update().as_slice(), [SessionEvent::Committed]));
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    assert_eq!(out[0], 0.0, "the incoming node, with no blend of the pot");
}

/// **A parked swap with a zero fade lands over another shape**, as the same
/// swap does at once.
#[test]
fn a_parked_swap_with_a_zero_fade_lands_over_a_shape_change() {
    let mut s = playing_pot();
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    s.patch((
        NodeDecl::new("pot", PotConfig::new().drive(Drive::new(0.0)).events(1))
            .fade(Fade::new(Samples::ZERO)),
        Mention::new("pot").connect(MainOutput).unfaded(),
    ))
    .expect("accepted");
    let mut out = [0.0f32];
    let mut landed = false;
    for _ in 0..8 {
        landed |= s
            .update()
            .iter()
            .any(|e| matches!(e, SessionEvent::Replaced { key: "pot" }));
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    assert!(landed, "reported as replaced");
    assert_eq!(out[0], 0.0, "the incoming node renders");
}

/// **While a swap is parked, `gain_reduction` answers for the incoming node**:
/// a three-band compressor replaces a two-band one, and its third band is
/// readable through the key from the call on (the outgoing node has two).
#[test]
fn the_readers_of_a_parked_swaps_key_answer_for_the_incoming_node() {
    use tutti_nodes::{MultibandBands, MultibandCompressorConfig};

    let mut s = session(1);
    let band = |n| {
        NodeDecl::new(
            "comp",
            MultibandCompressorConfig::new(
                tutti_buffers::ChannelTopology::STEREO,
                MultibandBands::of(n),
            ),
        )
    };
    s.patch(band(2)).unwrap();
    assert!(
        s.gain_reduction::<MultibandCompressorConfig>(&"comp", 2)
            .unwrap()
            .is_none()
    );
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    let patched = s.patch(band(3)).expect("accepted");
    assert_eq!(patched.rebuilt, ["comp"]);
    assert!(
        s.gain_reduction::<MultibandCompressorConfig>(&"comp", 2)
            .unwrap()
            .is_some(),
        "the key names the incoming node's controls"
    );
    assert!(s.update().is_empty(), "parked: the swap has not landed");
}

/// **A removal fades the node out, and `.unfaded()` cuts it**: a removed node
/// that feeds the main output plays on through the declick after the commit that
/// carries the removal, and is gone at that commit when it was declared
/// `.unfaded()`.
#[test]
fn an_unfaded_removal_cuts_where_the_default_fades_out() {
    for unfaded in [false, true] {
        let mut s = session(1);
        // The wire leaves with the node, over the same fade.
        let (decl, wire) = (
            NodeDecl::new("pot", PotConfig::new()),
            Mention::new("pot").connect(MainOutput),
        );
        let (decl, wire) = if unfaded {
            (decl.unfaded(), wire.unfaded())
        } else {
            (decl, wire)
        };
        s.patch((decl, wire)).unwrap();
        assert!(matches!(s.update().as_slice(), [SessionEvent::Committed]));
        let mut out = [0.0f32];
        // Past the wire's fade-in.
        for _ in 0..512 {
            s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        }
        assert_eq!(f64::from(out[0]), BUILT_WITH, "the pot plays");

        let removed = s
            .patch(tutti_session::Declarations::<
                &'static str,
                tutti_session::Graph,
            >::default())
            .unwrap();
        assert_eq!(removed.removed, ["pot"]);
        assert!(matches!(s.update().as_slice(), [SessionEvent::Committed]));
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        if unfaded {
            assert_eq!(out[0], 0.0, "cut at the block boundary");
        } else {
            assert!(
                out[0] > 0.0 && f64::from(out[0]) <= BUILT_WITH,
                "fading out: {}",
                out[0]
            );
        }
    }
}

/// **On a poisoned graph a swap is refused**: nothing is parked (no update
/// will ever take it).
#[test]
fn a_replace_on_a_poisoned_graph_is_refused() {
    let mut s = session(1);
    let patch = |generation| {
        (
            NodeDecl::new("pot", PotConfig::new().generation(generation)),
            NodeDecl::new("grenade", ForkByClone(Grenade)),
        )
    };
    s.patch(patch(0)).unwrap();
    let _ = s.update();
    // The second half runs once a block has checked the units out; it panics
    // in the grenade's `prepare` and poisons the editor.
    s.set_sample_rate(SampleRate::SR_96K).unwrap();
    let mut out = [0.0f32];
    for _ in 0..4 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        let _ = s.update();
    }
    let patched = s.patch(patch(1)).expect("the node is declared");
    assert_eq!(patched.unconverged.len(), 1, "{:?}", patched.unconverged);
    assert!(s.update().is_empty());
}

// ---- params and forks -----------------------------------------------------------

/// **Every param write path the session has reaches a fork of a node**
/// (the constraint export by `Editor::fork` rests on): `Session::set`
/// through the node's addressed `ParamSet`, and a write through the
/// session's `Values` handle. A fork starts from the values its cells hold.
/// (The modulated paths are `mod_lanes.rs`'.)
#[cfg(feature = "export")]
#[test]
fn every_param_write_path_reaches_a_fork() {
    let mut s = session(1);
    s.patch(pot(PotConfig::new())).unwrap();
    let _ = s.update();
    let key = s.key::<PotConfig>(&"pot").expect("declared");

    for (write, value) in [(0, 5.0), (1, 4.0)] {
        if write == 0 {
            s.set(key.drive().to(Drive::new(value))).unwrap();
        } else {
            s.values().set(key.drive().to(Drive::new(value))).unwrap();
        }
        let mut live = [0.0f32];
        // The write ramps over the declick, then holds.
        for _ in 0..512 {
            s.render(&mut InterleavedMut::one_frame(&mut live).unwrap());
        }
        assert_eq!(f64::from(live[0]), value, "the write reaches the live node");
        let forked = bounced(&mut s, first_frames(1))
            .expect("every pot forks")
            .into_main_output()
            .to_planes();
        assert_eq!(forked, [[value as f32]], "and the fork");
    }
}

// ---- rendering --------------------------------------------------------------------

/// Mean period, in frames, of the rising zero crossings in `x`
/// (interpolated between the two frames that straddle each).
fn period(x: &[f32]) -> f64 {
    let crossings: Vec<f64> = (1..x.len())
        .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
        .map(|i| (i - 1) as f64 + f64::from(x[i - 1] / (x[i - 1] - x[i])))
        .collect();
    assert!(crossings.len() > 10, "a tone to measure");
    (crossings[crossings.len() - 1] - crossings[0]) / (crossings.len() - 1) as f64
}

/// `frames` frames of `s`, `layout` wide, in `block`-frame blocks.
fn pull(s: &mut Session, layout: ChannelLayout, frames: usize, block: usize) -> Vec<f32> {
    let width = usize::from(layout.count());
    let mut out = vec![0.0f32; frames.div_ceil(block) * block * width];
    for chunk in out.chunks_exact_mut(block * width) {
        s.render(&mut InterleavedMut::new(chunk, layout).unwrap());
    }
    out.truncate(frames * width);
    out
}

/// **An offline session with a 1 kHz sine renders its analytic RMS**:
/// `1/√2` over a whole number of cycles (one second at 48 kHz is 1 000 of
/// them), at 48 frames a cycle (the graph runs at the rate it was built
/// at).
#[test]
fn an_offline_session_renders_a_sines_analytic_rms() {
    let mut s = Session::builder()
        .sample_rate(RATE)
        .outputs(ChannelLayout::MONO)
        .max_block(MaxBlock::of(Samples::new(512)))
        .build()
        .expect("builds");
    s.patch((
        NodeDecl::new("osc", ForkByClone(Osc::sine(Hz::new(1_000.0)))),
        Mention::new("osc").connect(MainOutput).unfaded(),
    ))
    .unwrap();
    let _ = s.update();
    let out = pull(&mut s, ChannelLayout::MONO, 48_000, 512);
    let rms = tutti_fixtures::signal::rms(&out);
    assert!(
        (rms - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-4,
        "RMS {rms}, a unit sine's is 1/√2"
    );
    assert!(
        (period(&out) - 48.0).abs() < 1e-3,
        "{} frames a cycle",
        period(&out)
    );
}

/// **A removal, a commit and an update are any thread's**: no path of `Session` frees a plugin,
/// so none asserts the main thread.
/// What a plugin's removal retires waits in the graveyard for the main thread's update
/// (`src/plugin/fake_hosting/editor.rs`), and a format hands its in-process release to
/// the main thread; the session's own paths run wherever the session is.
///
/// The session is driven from another thread after the process's main thread has
/// been claimed here, and goes back to be dropped.
#[cfg(feature = "plugin")]
#[test]
fn a_removal_a_commit_and_an_update_run_on_any_thread() {
    // The test thread is the process's main thread; the work below is not on it.
    let _main = tutti_fixtures::main_thread();
    let mut s = session(1);
    let declare = |with: bool| with.then(|| NodeDecl::new("dc", ForkByClone(Const::mono(0.5))));
    s.patch(declare(true)).unwrap();
    let _ = s.update();

    let (s, driven) = std::thread::spawn(move || {
        let mut s = s;
        let removed = s.patch(declare(false)).map(|patched| patched.removed);
        s.commit();
        let _ = s.update();
        (s, removed)
    })
    .join()
    .expect("none of removing, committing and updating off the main thread panics");
    assert_eq!(driven, Ok(vec!["dc"]), "the node was in the graph");
    drop(s);
}

/// **Two parked replaces of one node, the first refused when it lands, leave
/// the second's controls under the key**: while a re-prepare is between its
/// commits a replace over another shape (refused at landing) and a replace
/// that cuts both wait. The refusal passes the outgoing controls to the
/// second, which lands: a write through its key reaches it, and the outgoing
/// node, with what it holds, is dropped once its unit has left.
#[test]
fn a_refused_parked_replace_leaves_the_next_ones_controls_under_the_key() {
    let mut s = session(1);
    let outgoing = Arc::new(());
    s.patch(pot(PotConfig::new().token(Some(Arc::clone(&outgoing)))))
        .expect("patches");
    assert!(matches!(s.update().as_slice(), [SessionEvent::Committed]));
    let node = s.key::<PotConfig>(&"pot").expect("declared");
    let mut out = [0.0f32];
    s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());

    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    s.patch(pot(PotConfig::new().events(1)))
        .expect("accepted: the shape is checked when it lands");
    s.patch((
        NodeDecl::new("pot", PotConfig::new().drive(Drive::new(3.0)).generation(2))
            .fade(Fade::new(Samples::ZERO)),
        Mention::new("pot").connect(MainOutput).unfaded(),
    ))
    .expect("accepted");

    let mut events = Vec::new();
    for _ in 0..8 {
        events.extend(s.update());
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    let count = |want: fn(&SessionEvent) -> bool| events.iter().filter(|e| want(e)).count();
    assert_eq!(
        count(|e| matches!(e, SessionEvent::ReplaceFailed { key: "pot", .. })),
        1,
        "the first was refused: {events:?}"
    );
    assert_eq!(
        count(|e| matches!(e, SessionEvent::Replaced { key: "pot" })),
        1,
        "the second landed: {events:?}"
    );

    s.set(node.drive().to(Drive::new(7.0)))
        .expect("the key addresses the node that landed");
    for _ in 0..512 {
        let _ = s.update();
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    assert_eq!(out[0], 7.0, "the write reached the second node");
    assert_eq!(
        Arc::strong_count(&outgoing),
        1,
        "the outgoing node was dropped, once its unit had left"
    );
}

/// A mono wave of `frames` frames whose frame `k` is `(k + 1) / 4096`: a ramp
/// every product of which with a power-of-two gain is exact in `f32`.
#[cfg(feature = "sampler")]
fn ramp_wave(frames: usize) -> Arc<tutti_buffers::Wave> {
    let mut wave = tutti_buffers::Wave::new(1, RATE);
    for k in 0..frames {
        let sample = [(k + 1) as f32 / 4096.0];
        wave.append(tutti_buffers::Interleaved::new(&sample, wave.layout()).unwrap())
            .unwrap();
    }
    Arc::new(wave)
}

/// A stereo pool config with one placed row, key 1, over `wave` at beat 0 and `gain`.
#[cfg(feature = "sampler")]
fn ramp_pool(
    wave: &Arc<tutti_buffers::Wave>,
    gain: tutti_units::Amplitude,
) -> tutti_sampler::VoicePoolConfig<f32> {
    use tutti_sampler::testing::placed_config;
    use tutti_sampler::{SlotId, VoiceNodeConfig, VoicePoolConfig, VoiceWindow};
    let source = placed_config(
        Arc::clone(wave),
        VoiceWindow::from(tutti_units::Beat::new(0.0)),
    )
    .gain(gain);
    let row = VoiceNodeConfig::placed(source).expect("a finite gain and a nonempty width");
    VoicePoolConfig::new(ChannelLayout::STEREO)
        .expect("a stereo pool")
        .row(SlotId(1), row)
        .expect("a row in the table")
}

/// A stereo pool config with no rows.
#[cfg(feature = "sampler")]
fn empty_pool() -> tutti_sampler::VoicePoolConfig<f32> {
    tutti_sampler::VoicePoolConfig::new(ChannelLayout::STEREO).expect("a stereo pool")
}

/// One block of `frames` stereo frames the session renders, left channel.
#[cfg(feature = "sampler")]
fn left_block(s: &mut Session, frames: usize) -> Vec<f32> {
    let mut block = vec![0.0f32; frames * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    block.chunks(2).map(|frame| frame[0]).collect()
}

/// **The update frees what a graph pool's audio thread retired**: a patch that
/// declares the pool with a row and then without it silences the voice from
/// the next block, and the voice and the retired table are freed by the update's
/// sweep. The row's wave is held by the table and by the voice, and returns to
/// the test's own count after a block and the updates that follow.
#[cfg(feature = "sampler")]
#[test]
fn the_update_frees_the_slots_a_graph_pool_retired() {
    use tutti_session::{Mention, NodeDecl, WireStart};
    let mut s = session(2);
    let wave = ramp_wave(4096);
    let declare = |config| {
        (
            NodeDecl::new("pool", config),
            Mention::new("pool").connect(MainOutput).unfaded(),
        )
    };
    let tick = |s: &mut Session| {
        let _ = s.update();
        let block = left_block(s, 64);
        let _ = s.update();
        block
    };
    s.patch(declare(empty_pool())).expect("the patch applies");
    s.play().expect("room");
    let _ = tick(&mut s);

    s.patch(declare(ramp_pool(&wave, tutti_units::Amplitude::new(0.5))))
        .expect("the patch applies");
    let sounding = tick(&mut s);
    assert!(sounding.iter().any(|&x| x != 0.0), "the row's voice sounds");
    assert!(
        Arc::strong_count(&wave) > 1,
        "the table and its voice hold the wave"
    );

    s.patch(declare(empty_pool())).expect("the patch applies");
    let silent = tick(&mut s);
    assert!(
        silent.iter().all(|&x| x.to_bits() == 0.0f32.to_bits()),
        "the removed row is silent from the next block"
    );
    let _ = tick(&mut s);
    assert_eq!(
        Arc::strong_count(&wave),
        1,
        "the update freed the retired voice and table"
    );
}

/// **A pool declared with a row frees its table once a patch declares it
/// empty**: the first declaration's table is the node's own and nothing else
/// keeps it, so after the update that publishes the empty table and the
/// sweeps that follow, the row's wave is back to the test's own count.
#[cfg(feature = "sampler")]
#[test]
fn a_pool_declared_with_a_row_frees_its_table_once_declared_empty() {
    use tutti_session::{Mention, NodeDecl, WireStart};
    let mut s = session(2);
    let wave = ramp_wave(4096);
    let declare = |config| {
        (
            NodeDecl::new("pool", config),
            Mention::new("pool").connect(MainOutput).unfaded(),
        )
    };
    s.patch(declare(ramp_pool(&wave, tutti_units::Amplitude::new(0.5))))
        .expect("the patch applies");
    let _ = s.update();
    s.play().expect("room");
    let _ = left_block(&mut s, 64);
    assert!(Arc::strong_count(&wave) > 1, "the table holds the wave");

    s.patch(declare(empty_pool())).expect("the patch applies");
    for _ in 0..6 {
        let _ = s.update();
        let _ = left_block(&mut s, 64);
    }
    assert_eq!(
        Arc::strong_count(&wave),
        1,
        "no slot keeps the first declaration's table"
    );
}

/// **A pool the graph holds hears the table a patch declares**: a pool of one
/// placed row of the ramp `(k + 1) / 4096` at gain 0.5 renders `0.5 * ramp`;
/// the patch that declares the same row at gain 0.25 is written as the pool's
/// table, and the next block after the update renders `0.25 * ramp`. Every
/// product is an exact power-of-two scaling.
#[cfg(feature = "sampler")]
#[test]
fn a_pool_hears_the_table_a_patch_declares() {
    use tutti_session::{Mention, NodeDecl, WireStart};
    use tutti_units::Amplitude;
    const BLOCK: usize = 256;
    let mut s = session(2);
    let wave = ramp_wave(4 * BLOCK);
    let declare = |gain| {
        (
            NodeDecl::new("pool", ramp_pool(&wave, Amplitude::new(gain))),
            Mention::new("pool").connect(MainOutput).unfaded(),
        )
    };
    s.patch(declare(0.5)).expect("the patch applies");
    let _ = s.update();
    s.play().expect("room");
    let first = left_block(&mut s, BLOCK);
    for (k, &x) in first.iter().enumerate() {
        assert_eq!(x, 0.5 * ((k + 1) as f32 / 4096.0), "frame {k} at gain 0.5");
    }

    s.patch(declare(0.25)).expect("the patch applies");
    let _ = s.update();
    let _ = left_block(&mut s, BLOCK);
    let _ = s.update();
    let heard = left_block(&mut s, BLOCK);
    for (k, &x) in heard.iter().enumerate() {
        let frame = 2 * BLOCK + k;
        assert_eq!(
            x,
            0.25 * ((frame + 1) as f32 / 4096.0),
            "frame {frame} at gain 0.25"
        );
    }
}

/// **A streamed row keeps sounding while the graph holds the pool**: the
/// config that held the stream is dropped once the pool is added, and the file
/// (a constant 0.25) still renders at unity gain on the main output's left
/// channel after the streamer has stepped past the drop.
#[cfg(feature = "sampler")]
#[test]
fn a_streamed_voice_keeps_sounding_after_the_host_drops_its_handle() {
    use tutti_sampler::{
        DiskStreamer, DiskVoice, SlotId, StreamStart, VoiceNodeConfig, VoicePoolConfig, VoiceWindow,
    };
    use tutti_units::{Amplitude, Cents, StretchFactor};
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("level.wav");
    tutti_fixtures::signal::write_wav_f32(&path, RATE, 1, &[0.25f32; 48_000]);
    let mut streamer = DiskStreamer::manual(RATE, Default::default()).expect("builds");
    let opening = streamer.open_stream(&path, StreamStart::HEAD);
    let (stream, reader) =
        tutti_sampler::testing::wait_for_open(&mut streamer, opening).expect("the file opens");

    let mut s = Session::builder()
        .sample_rate(RATE)
        .build()
        .expect("builds");
    let row = VoiceNodeConfig::streaming(
        DiskVoice::from_reader(reader, VoiceWindow::from(tutti_units::Beat::new(0.0))),
        stream,
        Amplitude::new(1.0),
        StretchFactor::UNITY,
        Cents::new(0.0),
    )
    .expect("a finite gain and a width the sampler runs");
    let config = VoicePoolConfig::new(ChannelLayout::STEREO)
        .expect("a stereo pool")
        .row(SlotId(1), row)
        .expect("a row in the table");
    s.patch((
        NodeDecl::new("pool", config),
        Mention::new("pool").connect(MainOutput).unfaded(),
    ))
    .unwrap();
    let _ = streamer.step_until_idle(1_000);
    let _ = s.update();
    s.play().expect("room");
    let mut block = [0.0f32; 1_024];
    for _ in 0..8 {
        let _ = streamer.step_until_idle(1_000);
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    }
    assert_eq!(block[1_022], 0.25, "the voice is still sounding");
}

/// **The session reads whether a streamed row holds its reader, with no controls**: a pool
/// of a streamed row and a resident row reads `Holding` for the streamed row once its
/// voice is installed, and nothing for the resident row, for a key with no row, and for
/// any key once the node is removed.
#[cfg(feature = "sampler")]
#[test]
fn the_graph_reads_whether_a_streamed_row_holds_its_reader() {
    use tutti_sampler::testing::placed_config;
    use tutti_sampler::{
        DiskStreamer, DiskVoice, SlotId, StreamHold, StreamStart, VoiceNodeConfig, VoicePoolConfig,
        VoiceWindow,
    };
    use tutti_units::{Amplitude, Beat, Cents, StretchFactor};
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("level.wav");
    tutti_fixtures::signal::write_wav_f32(&path, RATE, 1, &[0.25f32; 48_000]);
    let mut streamer = DiskStreamer::manual(RATE, Default::default()).expect("builds");
    let opening = streamer.open_stream(&path, StreamStart::HEAD);
    let (stream, reader) =
        tutti_sampler::testing::wait_for_open(&mut streamer, opening).expect("the file opens");
    let mut s = Session::builder()
        .sample_rate(RATE)
        .build()
        .expect("builds");
    let streamed = VoiceNodeConfig::streaming(
        DiskVoice::from_reader(reader, VoiceWindow::from(Beat::new(0.0))),
        stream,
        Amplitude::new(1.0),
        StretchFactor::UNITY,
        Cents::new(0.0),
    )
    .expect("a finite gain and a width the sampler runs");
    let resident = VoiceNodeConfig::placed(placed_config(
        ramp_wave(64),
        VoiceWindow::from(Beat::new(0.0)),
    ))
    .expect("a placed source");
    let config = VoicePoolConfig::new(ChannelLayout::STEREO)
        .expect("a stereo pool")
        .row(SlotId(1), streamed)
        .expect("a row in the table")
        .row(SlotId(2), resident)
        .expect("another row");
    s.patch(NodeDecl::new("pool", config)).unwrap();
    let _ = s.update();
    let hold = |s: &Session, row| s.stream_hold::<VoicePoolConfig<f32>>(&"pool", SlotId(row));
    assert_eq!(
        hold(&s, 1),
        Ok(Some(StreamHold::Holding)),
        "the streamed row holds its reader"
    );
    assert_eq!(hold(&s, 2), Ok(None), "a resident row");
    assert_eq!(hold(&s, 3), Ok(None), "no such row");
    assert_eq!(
        s.pool_drops::<VoicePoolConfig<f32>>(&"pool")
            .map(|drops| drops.leaked),
        Ok(0),
        "nothing leaked"
    );
    let removed = s
        .patch(tutti_session::Declarations::<
            &'static str,
            tutti_session::Graph,
        >::default())
        .unwrap();
    assert_eq!(removed.removed, ["pool"]);
    assert_eq!(
        hold(&s, 1),
        Err(tutti_session::KeyError::Undeclared("pool")),
        "removed"
    );
    assert_eq!(
        s.pool_drops::<VoicePoolConfig<f32>>(&"pool").err(),
        Some(tutti_session::KeyError::Undeclared("pool")),
        "removed"
    );
}
