//! A hosted plugin, forked by state transfer and exported: the reference CLAP
//! plugin through a real `plugin-server`, exported through a fork: a fresh
//! instance in a server of its own, loaded with the live one's state
//! (tutti-plugin's `PluginClient::fork_instance`), so the render thread never
//! drives the **live** plugin.
//!
//! **Build the server first**: `cargo build -p tutti-plugin-server`. It is
//! not a dev-dependency (a cycle through `tutti-plugin`), and without it every
//! test here fails, naming that command. They must fail rather than skip.

use crate::bounced::bounced;
use crate::loading::{OpenPlugin, Spec};
use crate::support;
use tutti_fixtures::WavePlanes;
use tutti_session::ToMemory;
use tutti_session::{
    Declarations, Graph, IntoPatch, MainOutput, Mention, NodeDecl, PluginDecl, WireStart as _,
    Wires,
};

use std::sync::Arc;

use support::clap_probe;

use tutti_buffers::ChannelLayout;
use tutti_fixtures::{ScopedEnv, midi};
use tutti_graph::NodeKey;
use tutti_graph::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_midi_runtime::TimedMidiEvent;
use tutti_nodes::testing::Const;
use tutti_plugin_db::Hosting;
use tutti_plugin_types::PluginForkError;
use tutti_plugin_types::PluginRef;
use tutti_session::{
    Bounce, BounceError, BounceLatency, BounceTail, ExportClock, Range, Session, Stem, StemKey,
};
use tutti_timeline::{OfflineTimeline, OfflineTimelineConfig};
use tutti_ump::MidiChannel;
use tutti_units::{Beat, Bpm, SampleRate, Seconds};

const RATE: f64 = 48_000.0;

/// The probe's render modes this file drives (`tutti-clap-test-plugin`'s
/// `RenderMode`): `out = in + tag(port, ch)`; `out = in` delayed by the
/// 137 frames it reports; and a note gate.
const TAG_PASSTHROUGH: u32 = 1;
const LATENCY: u32 = 3;
const NOTES: u32 = 4;

/// A bounce of the mix into memory for `seconds` at `rate`: stereo, trimming
/// nothing and keeping no tail, on `clock`.
fn bounce_of(seconds: f64, rate: f64, clock: ExportClock) -> Bounce<NodeKey, ToMemory> {
    Bounce::new()
        .main_output(
            ToMemory::new().channels(tutti_buffers::ChannelSet::default_for(
                ChannelLayout::STEREO,
            )),
        )
        .range(Range::Seconds(Seconds::new(0.0), Seconds::new(seconds)))
        .sample_rate(SampleRate::of(rate))
        .clock(clock)
        .latency(BounceLatency::Keep)
        .tail(BounceTail::None)
}

fn buffers(seconds: f64) -> Bounce<NodeKey, ToMemory> {
    bounce_of(seconds, RATE, ExportClock::frozen())
}

/// The planes `bounce` renders; panics with the refusal otherwise.
fn planes(session: &mut Session, bounce: Bounce<NodeKey, ToMemory>) -> Vec<Vec<f32>> {
    match bounced(session, bounce) {
        Ok(out) => out.into_main_output().to_planes(),
        Err(e) => panic!("the bounce failed: {e:?}"),
    }
}

/// The planes of the one stem `bounce` names, in memory, rendered beside the
/// main output; panics with the refusal otherwise.
fn stem_planes(session: &mut Session, bounce: Bounce<NodeKey, ToMemory>) -> Vec<Vec<f32>> {
    match bounced(session, bounce) {
        Ok(out) => {
            let (_, mut done, keys) = out.into_parts();
            match keys.as_slice() {
                [StemKey::Buffers(key)] => done.take_buffers(key).expect("its own key").to_planes(),
                other => panic!("expected one stem held in memory, got {other:?}"),
            }
        }
        Err(e) => panic!("the bounce failed: {e:?}"),
    }
}

/// An offline stereo session at the export's rate, with the reference plugin
/// loaded from `path` in `mode` and routed to the outputs. The switches the
/// probe's server reads are set until the returned guard drops, so a later case
/// in the process probes with none set; a switch set through the guard after
/// the live load reaches the fork's server only.
/// The key the probe is declared under.
const PROBE: &str = "probe";

fn session_with_probe_at(
    mode: u32,
    path: std::path::PathBuf,
    hosting: Hosting,
    also: impl IntoPatch<&'static str, Graph>,
) -> (Session, NodeKey, ScopedEnv) {
    // The plugin's file is probed before its variables are set.
    crate::loading::prime(&PluginRef::file(&path));
    let mut env = ScopedEnv::new();
    env.set("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
    env.set("TUTTI_CLAP_PROBE_RENDER_MODE", mode.to_string());
    if hosting == Hosting::InProcess {
        // The plugin reads its switches when its image is first loaded into this
        // process, which an earlier case may have done; the mode has a switch of
        // its own on the image the host holds.
        // SAFETY: the symbol is the reference plugin's `extern "C" fn(u32)`.
        unsafe {
            let lib = libloading::Library::new(&path).expect("the plugin image opens");
            let set: libloading::Symbol<extern "C" fn(u32)> = lib
                .get(b"tutti_test_plugin_set_render_mode\0")
                .expect("the plugin exports its render-mode switch");
            set(mode);
        }
    }
    let mut session = Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .sample_rate(SampleRate::DEFAULT)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("an offline session builds");
    session.set_sample_rate(SampleRate::of(RATE)).unwrap();
    let opened = session
        .open_plugin(
            tutti_fixtures::main_thread(),
            Spec::new(PluginRef::file(path)).hosting(hosting),
        )
        .expect("the reference CLAP plugin loads");
    session
        .patch((
            PluginDecl::new(PROBE, opened),
            Mention::new(PROBE).connect(MainOutput),
            also,
        ))
        .expect("the plugin declares");
    let _ = session.update();
    let probe = session.plugin_key(&PROBE).expect("declared").erase();
    (session, probe, env)
}

/// [`session_with_probe_hosted`] with a node declared from `config` feeding both
/// main inputs of the probe.
fn session_with_feed<C>(mode: u32, config: C) -> (Session, NodeKey, ScopedEnv)
where
    NodeDecl<&'static str, C>: IntoPatch<&'static str, Graph>,
{
    let feed = (
        NodeDecl::new("feed", config),
        Mention::new("feed")
            .output(0)
            .connect(Mention::new(PROBE).input(0))
            .unfaded(),
        Mention::new("feed")
            .output(0)
            .connect(Mention::new(PROBE).input(1))
            .unfaded(),
    );
    session_with_probe_at(mode, clap_probe(), Hosting::OutOfProcess, feed)
}

/// [`session_with_probe_at`] over the reference plugin, hosted as `hosting` says.
fn session_with_probe_hosted(mode: u32, hosting: Hosting) -> (Session, NodeKey, ScopedEnv) {
    session_with_probe_at(mode, clap_probe(), hosting, Declarations::default())
}

/// A ramp: frame `n` is `n / 1024`, exact in `f32` over a render, so
/// a render one frame off reads a different value at every frame.
#[derive(Clone, PartialEq)]
struct Ramp {
    n: u32,
}

impl Node for Ramp {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for y in io.output(0) {
            *y = self.n as f32 / 1024.0;
            self.n += 1;
        }
        Status::Modified
    }
    fn reset(&mut self) {
        self.n = 0;
    }
}

/// **A graph holding a hosted plugin as an effect exports**, rendered by
/// a fork of the plugin, and the trim is the delay it applies. In its
/// latency mode the probe delays its input by the 137 frames it reports;
/// the node adds its 64-frame pipeline block to that, and the export
/// trims the plan's 201. Fed a ramp, the render is the ramp from frame 0,
/// sample for sample: a trim one frame off in either direction reads the
/// neighbouring frame's value everywhere. (A constant input could not
/// tell a trim of 64 from one of 201.)
fn a_plugin_effect_exports_through_its_fork() {
    let (mut session, _, _env) = session_with_feed(LATENCY, ForkByClone(Ramp { n: 0 }));
    let planes = planes(&mut session, buffers(0.1).latency(BounceLatency::Graph));
    for (c, plane) in planes.iter().enumerate().take(2) {
        for (i, &got) in plane.iter().enumerate() {
            let want = i as f32 / 1024.0;
            assert_eq!(got, want, "channel {c}: frame {i}");
        }
    }
}

/// **A plugin fork that cannot be built fails the export by the plugin's
/// key**, before anything renders (`Error::Fork(ForkError::Source)`), with
/// the plugin's own reason: the plugin's file is gone since it loaded, so no
/// fresh instance loads (`PluginForkError::Load`).
fn a_plugin_fork_that_cannot_be_built_is_a_named_failure() {
    // A copy of our own of the plugin, so removing it touches no other test's
    // (the suites publish one shared `.clap` link); a copy, not a link, since
    // the catalog names a plugin by its canonical path.
    let shared = clap_probe();
    let own = shared.with_extension(format!("{}.clap", std::process::id()));
    let _ = std::fs::remove_file(&own);
    let real = std::fs::canonicalize(&shared).expect("the reference plugin");
    std::fs::copy(&real, &own).expect("copy the plugin");
    let (mut session, probe, _env) = session_with_probe_at(
        TAG_PASSTHROUGH,
        own.clone(),
        Hosting::OutOfProcess,
        Declarations::default(),
    );
    std::fs::remove_file(&own).expect("remove the plugin's file");
    match bounced(&mut session, buffers(0.05)) {
        Err(BounceError::Fork(tutti_graph::ForkError::Source { key, cause })) => {
            assert_eq!(key, probe, "a plugin file gone since it loaded");
            assert!(
                matches!(
                    cause.downcast_ref::<PluginForkError>(),
                    Some(PluginForkError::Load { path, .. }) if *path == own
                ),
                "{cause:?}"
            );
        }
        other => panic!("expected a keyed fork-source failure, got {other:?}"),
    }
}

/// **An exported plugin instrument plays its notes.** The plugin has a
/// MIDI event input, so a clip played at it (`Midi::play_clip`) is a clip
/// node wired to it, which the export forks with it and which reads the
/// render's `Env`. A note from beat 1 to beat 2 holds the probe's gate open
/// from beat 1 to beat 2 of the render's timeline, heard one pipeline
/// chunk (the export's 1024-frame block) later, and nowhere else.
///
/// At 90 BPM and 48 kHz a beat is 32 000 frames, a per-frame step binary
/// cannot hold, and the edges are asserted to the frame: 32 000 and
/// 64 000 (at the default 120 BPM, 24 000 and 48 000). The timeline
/// counts frames and derives the beat, and the clip places by frame, so
/// the edges land exactly; an accumulating timeline would land the note a
/// frame early.
///
/// Not trimmed: the probe reports 137 frames of latency in every mode
/// but delays only in its latency mode, so the graph's figure is not
/// this render's delay.
///
/// Rendered at the device's 48 kHz and at 96 kHz: the fork is launched at
/// the live rate and prepared at the render's, and the clip places its
/// notes at the rate the fork polls it at (a beat is 64 000 frames
/// there).
fn an_exported_plugin_instrument_plays_its_clip() {
    for rate in [RATE, 2.0 * RATE] {
        instrument_at(rate, Hosting::OutOfProcess);
    }
}

/// **An instrument hosted in this process bounces its clip the same way**, its
/// note on time and none of the clip's events lost: the bounce fails a render
/// that dropped one.
fn an_exported_in_process_plugin_instrument_plays_its_clip() {
    instrument_at(RATE, Hosting::InProcess);
}

fn instrument_at(rate: f64, hosting: Hosting) {
    let (mut session, probe, _env) = session_with_probe_hosted(NOTES, hosting);
    let note = |beat: f64, on: bool| {
        let event = if on {
            midi::note_on(MidiChannel::FIRST, 60, 0xFFFF)
        } else {
            midi::note_off(MidiChannel::FIRST, 60, 0)
        };
        TimedMidiEvent::new(Beat::new(beat), event).unwrap()
    };
    session
        .midi()
        .play_clip(
            &PROBE,
            Beat::new(0.0),
            vec![note(1.0, true), note(2.0, false)],
        )
        .expect("the plugin takes a clip");
    let _ = session.update();

    let timeline = Arc::new(OfflineTimeline::new(&OfflineTimelineConfig {
        start_beat: Beat::new(0.0),
        tempo_map: Arc::new(tutti_tempo::TempoMap::constant(Bpm::of(90.0)).expect("a tempo")),
        sample_rate: SampleRate::of(rate),
        loop_range: None,
    }));
    let planes = stem_planes(
        &mut session,
        bounce_of(1.5, rate, ExportClock::timeline(timeline)).stem_with(Stem::new(probe)),
    );
    let open: Vec<usize> = planes[0]
        .iter()
        .enumerate()
        .filter(|&(_, &s)| s != 0.0)
        .map(|(i, _)| i)
        .collect();
    assert!(
        !open.is_empty(),
        "{rate} Hz: the instrument rendered no notes"
    );
    // A served plugin's batcher holds one chunk: what it is sent in chunk
    // `k` it returns in chunk `k + 1`. A fork has no device, so its chunk is
    // the export's block. A plugin in this process renders in the block.
    let pipeline: usize = match hosting {
        Hosting::InProcess => 0,
        _ => tutti_export::GRAPH_MAX_BLOCK.get(),
    };
    let beat = 32_000 * (rate / RATE) as usize;
    let (on, off) = (open[0], *open.last().unwrap() + 1);
    assert_eq!(
        (on, off),
        (beat + pipeline, 2 * beat + pipeline),
        "{rate} Hz: the gate is open from beat 1 to beat 2, {pipeline} frames late"
    );
    assert_eq!(open.len(), off - on, "one unbroken note");
    assert!(planes[0][on] > 0.9, "the note's velocity");
}

/// **A plugin fork that dies mid-export fails the export by the plugin's
/// key**, instead of writing the silence it rendered after the
/// crash. The crash switch is set after the live instance loaded, so only
/// the fork's server reads it; it aborts on its 8th block.
fn a_plugin_fork_that_crashes_mid_export_is_a_named_failure() {
    let (mut session, probe, mut env) =
        session_with_feed(TAG_PASSTHROUGH, ForkByClone(Const::mono(0.25)));
    env.set("TUTTI_CLAP_PROBE_CRASH_ON_BLOCK", "8");
    match bounced(&mut session, buffers(2.0)) {
        Err(BounceError::Export(tutti_export::RenderError::ForkFailed { key, kind, .. })) => {
            assert_eq!(key, probe);
            assert_eq!(kind, tutti_graph::ForkFaultKind::Crashed);
        }
        other => panic!("expected a keyed fork failure, got {other:?}"),
    }
}

/// The cases of this module, run by `main`.
pub(crate) const CASES: &[(&str, fn())] = tutti_fixtures::cases!["export_fork_plugin";
a_plugin_effect_exports_through_its_fork,
a_plugin_fork_that_cannot_be_built_is_a_named_failure,
an_exported_plugin_instrument_plays_its_clip,
an_exported_in_process_plugin_instrument_plays_its_clip,
a_plugin_fork_that_crashes_mid_export_is_a_named_failure,
];
