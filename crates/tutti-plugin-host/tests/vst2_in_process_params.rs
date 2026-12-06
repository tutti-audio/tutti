//! **Parameter events reach an in-process VST2 plugin**, against the
//! reference probe (`tutti-vst2-test-plugin`), read back through the plugin's
//! own `getParameter`.
//!
//! The node delivers through the out-of-process node's delivery
//! (`host::node`'s `param_delivery`): a slot per parameter, **changes only**
//! against the value last delivered to the instance, and, VST2 having no
//! sample-accurate parameter events, each parameter's last point in a block
//! set before the plugin processes it (as the out-of-process VST2 loader sets
//! a chunk's). What it pins: a moving parameter reaches the plugin; a value
//! held still is sent once, so an edit made on the plugin survives it while a
//! moving one replaces it; and an export (a fork) renders that edit as live
//! playback does.
//!
//! The probe takes its parameter count from `TUTTI_VST2_PROBE_PARAMS`, and,
//! with `TUTTI_VST2_PROBE_STATE_DC` and `TUTTI_VST2_PROBE_NO_CHUNKS`, adds
//! `1000 · param0` to every output sample (its saved state as a DC, see
//! `vst2_in_process_fork.rs`). It reads its environment in its constructor,
//! so the variables are set for the load (and a fork's second instance) and
//! cleared after.

use std::sync::Arc;
use tutti_buffers::MaxBlock;
use tutti_buffers::{Planes, PlanesMut};
use tutti_fixtures::main_thread;
use tutti_rt::Mutex;
use tutti_vst2_host::Vst2Loaded;

use tutti_graph::{ForkTarget, GraphBuilder};
use tutti_graph_node::{
    Node as _, Offset, ParamEvent, ParamRamp, Prepare, RenderMode, TransportPosition,
};
use tutti_modulation::ControlProgram;
use tutti_node_contract::Direct;
use tutti_nodes::automation::ForeignLaneConfig;
use tutti_plugin_host::PluginHandle;
use tutti_units::LineRange;
#[path = "support/param_reads.rs"]
mod param_reads;
use param_reads::ParamReads as _;
use tutti_buffers::ChannelLayout;
use tutti_graph::render_graph;
use tutti_plugin_host::{PluginNode, load_client};
use tutti_timeline::{OfflineTimeline, OfflineTimelineConfig};
use tutti_units::Normalized;
use tutti_units::ParamId;
use tutti_units::{Beat, Bpm, SampleRate, Samples};

const SAMPLE_RATE: f64 = 48_000.0;
const BLOCK: usize = 64;

/// Serializes against the probe's process-global environment.
static PROBE_LOCK: Mutex<()> = Mutex::new(());

/// The probe's environment for one test, cleared when it drops. The caller
/// holds `PROBE_LOCK`.
struct ProbeEnv(Vec<&'static str>);

impl ProbeEnv {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn set(mut self, key: &'static str, value: &str) -> Self {
        // SAFETY: callers hold `PROBE_LOCK`; no other thread here touches the
        // environment.
        unsafe { std::env::set_var(key, value) };
        self.0.push(key);
        self
    }

    fn params(self, n: usize) -> Self {
        self.set("TUTTI_VST2_PROBE_PARAMS", &n.to_string())
    }

    /// `1000 · param0` on every output sample.
    fn state_dc(self) -> Self {
        self.set("TUTTI_VST2_PROBE_STATE_DC", "1")
            .set("TUTTI_VST2_PROBE_NO_CHUNKS", "1")
    }
}

impl Drop for ProbeEnv {
    fn drop(&mut self) {
        for key in &self.0 {
            // SAFETY: as in `set`.
            unsafe { std::env::remove_var(key) };
        }
    }
}

fn load() -> (PluginNode<Vst2Loaded>, PluginHandle) {
    let path = tutti_fixtures::vst2_probe();
    let (client, handle) = load_client::<Vst2Loaded, f32>(
        main_thread(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(path),
        SampleRate::of(SAMPLE_RATE),
    )
    .unwrap_or_else(|e| panic!("in-process load of the probe at {path:?}: {e:?}"));
    (client.bind(tutti_fixtures::tempo()), handle)
}

/// The plugin's own value for parameter `i`.
fn read(handle: &PluginHandle, i: u32) -> Option<f64> {
    handle
        .parameter_value(ParamId::new((i32::try_from(i).expect("small")) as u32))
        .map(|v| v.get())
}

/// A ramp to `value` on parameter `id` (a VST2 index) at block frame `at`.
fn ramp(at: usize, id: u32, value: f64) -> ParamEvent {
    ParamEvent::ramp(
        Offset::of(Samples::new(at), Samples::new(BLOCK)),
        ParamRamp::by_id(ParamId::new(id), value, Samples::new(0)),
    )
}

/// **A moving parameter reaches the plugin**: each block the host moves
/// parameters 1 and 3 (twice inside the block, at frames 0 and 40), and
/// after the block the plugin holds each one's last value in it. Every point
/// is counted as sent, none dropped or merged; a block with no event leaves
/// the plugin's values where they are.
fn a_moving_parameter_reaches_the_plugin() {
    let _lock = PROBE_LOCK.lock();
    let _env = ProbeEnv::new().params(8);
    let (client, handle) = load();
    let controls = client.controls();
    let mut unit = Direct::new(client, SampleRate::of(SAMPLE_RATE), BLOCK);
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    assert_eq!(read(&handle, 1), Some(1.0 / 16.0), "the probe's default");

    // Exact eighths, distinct within and across blocks.
    let at = |b: usize, k: usize| ((b * 2 + k) % 8) as f64 / 8.0 + 0.0625;
    for b in 0..6 {
        unit.param_events(
            unit_in,
            &[
                ramp(0, 1, at(b, 0)),
                ramp(0, 3, 1.0 - at(b, 0)),
                ramp(40, 1, at(b, 1)),
                ramp(40, 3, 1.0 - at(b, 1)),
            ],
        );
        unit.block();
        assert_eq!(read(&handle, 1), Some(at(b, 1)), "block {b}, parameter 1");
        assert_eq!(
            read(&handle, 3),
            Some(1.0 - at(b, 1)),
            "block {b}, parameter 3"
        );
        assert_eq!(read(&handle, 2), Some(2.0 / 16.0), "an unmoved parameter");
    }
    unit.block();
    assert_eq!(read(&handle, 1), Some(at(5, 1)), "held without events");

    let stats = controls.param_delivery();
    assert_eq!(stats.points_sent, 6 * 4, "{stats:?}");
    assert_eq!(stats.points_dropped, 0, "{stats:?}");
    assert_eq!(stats.points_merged, 0, "{stats:?}");
    drop(handle);
}

/// **A held value is sent once, so an edit made on the plugin survives it;
/// a moving value replaces it.** The host sends parameter 2 at 0.25 every
/// block; the plugin's value is then set to 0.75 behind the node's back
/// (through the plugin handle, as an edit in its editor would be); the host
/// keeps sending 0.25 and the plugin keeps 0.75, with nothing more sent;
/// then the host moves to 0.5 and the plugin takes it.
fn a_held_value_is_sent_once_and_an_edit_on_the_plugin_survives_it() {
    let _lock = PROBE_LOCK.lock();
    let _env = ProbeEnv::new().params(8);
    let (client, handle) = load();
    let controls = client.controls();
    let mut unit = Direct::new(client, SampleRate::of(SAMPLE_RATE), BLOCK);
    let unit_in = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    let p = 2;

    let held = |unit: &mut Direct<PluginNode<Vst2Loaded>>, v: f64, blocks: usize| {
        for _ in 0..blocks {
            unit.param_events(unit_in, &[ramp(0, p, v), ramp(32, p, v)]);
            unit.block();
        }
    };
    held(&mut unit, 0.25, 4);
    assert_eq!(read(&handle, p), Some(0.25));
    assert_eq!(controls.param_delivery().points_sent, 1, "sent once");

    handle
        .send_parameter(ParamId::new((p as i32) as u32), Normalized::of(0.75))
        .expect("a declared parameter");
    unit.block();
    assert_eq!(read(&handle, p), Some(0.75), "the edit reached the plugin");
    held(&mut unit, 0.25, 32);
    assert_eq!(
        read(&handle, p),
        Some(0.75),
        "a held host value overwrote the plugin-side edit"
    );
    assert_eq!(controls.param_delivery().points_sent, 1, "nothing resent");

    held(&mut unit, 0.5, 2);
    assert_eq!(
        read(&handle, p),
        Some(0.5),
        "a moving host value did not replace the edit"
    );
    assert_eq!(controls.param_delivery().points_sent, 2);
    drop(handle);
}

/// **An export renders an edit made in the plugin's own editor, as live
/// playback does.** A foreign control lane holds parameter 0 at 0.25 and
/// feeds the plugin node's event input; the probe plays `1000 · param0` as a
/// DC on top of its channel tag (1 on channel 0), so live renders 251. The
/// plugin's parameter 0 is then set to 0.5 behind the node's back, through
/// the plugin handle: live, the held 0.25 is never re-sent, so it renders
/// 501. The graph is then forked offline (an export): the fork is loaded
/// with the live state (param0 = 0.5) and its delivery is seeded with what
/// the live node delivered (0.25), so the fork's fresh lane, which sends its
/// 0.25 on its first block, is not passed
/// on, and the export renders 501 too.
fn an_export_renders_an_edit_made_in_the_plugin_as_live_does() {
    let _lock = PROBE_LOCK.lock();
    let _env = ProbeEnv::new().params(4).state_dc();
    let (client, handle) = load();
    // A host's knob for VST2 parameter 0, held still.
    let held = ForeignLaneConfig::new(
        ParamId::new(0),
        ControlProgram::default(),
        LineRange::new(
            tutti_units::Normalized::of(0.0),
            tutti_units::Normalized::of(1.0),
        )
        .expect("0 is below 1"),
    )
    .knob(Normalized::of(0.25))
    .build()
    .0;

    let stereo = ChannelLayout::from_count(2);
    let mut g = GraphBuilder::new(ChannelLayout::EMPTY, stereo);
    let (lane, _) = g.add_with_controls(held);
    let (plugin, controls) = g.add_with_controls(client);
    g.connect_events(lane, 0, plugin, 0);
    g.pipe_output(plugin);
    let prepare = Prepare::new(
        SampleRate::of(SAMPLE_RATE),
        MaxBlock::of(Samples::new(BLOCK)),
    );
    let mut live = g.renderer(prepare).expect("the graph compiles");
    live.set_transport(TransportPosition::new(
        true,
        Bpm::of(120.0),
        Beat::new(0.0),
        None,
    ));
    let channel_0 = |out: &[Vec<f32>]| out[0].last().copied();

    assert_eq!(
        channel_0(&live.render(BLOCK * 4)),
        Some(251.0),
        "live, held"
    );
    handle
        .send_parameter(ParamId::new(0), Normalized::of(0.5))
        .expect("a declared parameter");
    assert_eq!(
        channel_0(&live.render(BLOCK * 8)),
        Some(501.0),
        "live keeps the edit"
    );
    assert_eq!(controls.param_delivery().points_sent, 1);

    // The export.
    let timeline = Arc::new(OfflineTimeline::new(&OfflineTimelineConfig {
        sample_rate: SampleRate::of(SAMPLE_RATE),
        ..Default::default()
    }));
    let (_fork_ed, mut fork_exec) = live
        .editor()
        .fork(
            ForkTarget::MainOutput,
            prepare.with_render_mode(RenderMode::Offline),
        )
        .expect("the lane and the plugin fork");
    let mut out = vec![vec![0.0f32; BLOCK]; 2];
    for _ in 0..8 {
        let mut outs: Vec<&mut [f32]> = out.iter_mut().map(|c| &mut c[..]).collect();
        render_graph(
            &*timeline,
            &mut fork_exec,
            Planes::default(),
            PlanesMut::new(&mut outs).unwrap(),
        );
    }
    assert_eq!(
        channel_0(&out),
        Some(501.0),
        "the export plays the held lane over the edit live playback keeps"
    );
    drop(handle);
}

/// **A save made after a write states the write in `pending`**, with no block
/// between them, and the mirror reads it as wanted. The probe has no chunks, so
/// its saved state is the parameter snapshot the host takes: the bytes are the
/// plugin's as it holds it, and they change once a block has applied the write.
fn a_save_after_a_write_states_it_pending() {
    let _lock = PROBE_LOCK.lock();
    let _env = ProbeEnv::new().params(4).state_dc();
    let (client, handle) = load();
    let mut unit = Direct::new(client, SampleRate::of(SAMPLE_RATE), BLOCK);
    let save = || {
        tutti_fixtures::block_on(handle.save_state(tutti_plugin_types::StateUse::Project))
            .expect("answered")
            .expect("saved")
    };
    let before = save();
    assert!(before.pending.is_empty());
    handle
        .send_parameter(ParamId::new(0), Normalized::of(0.5))
        .expect("a declared parameter");
    let at_once = save();
    assert_eq!(at_once.bytes, before.bytes, "no block has applied it");
    assert_eq!(at_once.pending, [(ParamId::new(0), Normalized::of(0.5))]);
    assert_eq!(
        read(&handle, 0),
        Some(0.5),
        "the mirror reads what is wanted"
    );
    unit.block();
    let after = save();
    assert!(after.pending.is_empty(), "the block applied it");
    assert_ne!(after.bytes, before.bytes, "the write changes the state");
}

/// **A fork takes the app's map once, as its own**: the fork's translation holds the
/// entries the live node's held at the fork, a later write to the live one is not
/// the fork's, and the fork translates them (a Control Change drives parameter 0,
/// which the probe adds to its output as `1000 * param0`).
fn a_fork_replays_the_apps_map_on_its_own_translation() {
    use tutti_plugin_types::{MidiAssignment, MidiSource};
    use tutti_ump::{CCNumber, MidiChannel};

    let _lock = PROBE_LOCK.lock();
    let _env = ProbeEnv::new().params(4).state_dc();
    let (client, handle) = load();
    let entry = MidiAssignment {
        channel: None,
        source: MidiSource::ControlChange(tutti_ump::U7::of(1)),
        param: ParamId::new(0),
    };
    let live = client.controls();
    live.midi_translation().write_app(&[entry]);
    let fork = client
        .fork_instance(main_thread(), RenderMode::Realtime)
        .expect("the probe forks");
    let own = fork.controls();
    assert_eq!(own.midi_translation().app(), [entry]);
    live.midi_translation().write_app(&[]);
    assert_eq!(own.midi_translation().app(), [entry], "the fork's own copy");

    let mut unit = Direct::new(fork, SampleRate::of(SAMPLE_RATE), BLOCK);
    let port = unit
        .node
        .shape()
        .event_input(0)
        .expect("the node declares an event input");
    unit.events(
        port,
        &[tutti_graph_node::Event::midi(
            Offset::of(Samples::new(0), Samples::new(BLOCK)),
            tutti_fixtures::midi::cc(MidiChannel::of(0), CCNumber::MOD_WHEEL, 0x4000_0000),
        )],
    );
    unit.block();
    let last = unit.output().plane(0).samples().last().copied();
    assert!(
        last.is_some_and(|v| (v - 251.0).abs() < 1e-2),
        "the fork drove parameter 0 to a quarter: {last:?}"
    );
    drop(handle);
}

/// The cases run on the process's main thread (`harness = false`): the node's `prepare`
/// and a fork tell the plugin at once only there.
fn main() {
    tutti_fixtures::main_thread_cases(tutti_fixtures::cases![
        a_moving_parameter_reaches_the_plugin,
        a_held_value_is_sent_once_and_an_edit_on_the_plugin_survives_it,
        an_export_renders_an_edit_made_in_the_plugin_as_live_does,
        a_save_after_a_write_states_it_pending,
        a_fork_replays_the_apps_map_on_its_own_translation,
    ]);
}
