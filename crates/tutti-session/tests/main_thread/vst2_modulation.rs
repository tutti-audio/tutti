//! Modulation lanes on an in-process VST2 plugin's parameters (doc 014 §8.2,
//! §12.5): a plugin target is a lane on the plugin's event input, its knob
//! its own, started at the plugin's value and moved by the plugin's GUI.
//!
//! The plugin is the reference VST2 probe, in process.

use crate::loading::{OpenPlugin as _, Spec};
use crate::param_reads::ParamReads as _;
use tutti_modulation::Macro;
use tutti_platform::Instant;
use tutti_session::MainOutput;

use tutti_buffers::ChannelLayout;
use tutti_graph::NodeKey;
use tutti_graph::{Cx, Io, Node, Prepare, Shape, Status};
use tutti_plugin_types::PluginRef;
use tutti_session::{
    Declarations, EventInputPort, Feeder, Graph, Mention, ModProblem, ModulatorDecl, PHASES,
    PhaseCx, PluginDecl, RangeDecl, Session, SessionEvent, WireStart,
};
use tutti_units::LineRange;
use tutti_units::Normalized;
use tutti_units::ParamId;
use tutti_units::{Bipolar, SampleRate};

const RATE: SampleRate = SampleRate::SR_48K;

fn vst2_probe() -> std::path::PathBuf {
    tutti_fixtures::vst2_probe().to_path_buf()
}

/// An offline stereo session at 48 kHz with the probe loaded in process,
/// declared on the outputs with a route from one macro (`value`) into each of
/// the parameters `routes` names (`id`, `depth`), its parameter values read.
fn session_with_probe(value: f64, routes: &[(u32, f64)]) -> (Session, NodeKey) {
    let mut s = Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .sample_rate(RATE)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("an offline session builds");
    let loaded = s
        .open_plugin(
            tutti_fixtures::main_thread(),
            Spec::new(PluginRef::file(vst2_probe())),
        )
        .expect("the in-process VST2 loads");
    let fx = PluginDecl::new("fx", loaded);
    let source = ModulatorDecl::macro_("source", Macro(value));
    let mut d = Declarations::<&'static str, Graph>::default();
    for &(id, depth) in routes {
        let end = fx.param(ParamId::new(id));
        d.extend([RangeDecl::new(
            end.clone(),
            LineRange::new(Normalized::of(0.0), Normalized::of(1.0)).unwrap(),
        )]);
        d.extend([source.modulate(end, Bipolar::of(depth))]);
    }
    d.extend([source]);
    d.extend([Mention::new("fx").connect(MainOutput).unfaded()]);
    d.extend([fx]);
    s.patch(d).unwrap();
    let node = s.plugins().next().expect("a plugin is hosted").node();
    let _ = s.update();
    assert!(
        s.plugin_view(node).is_ok_and(|p| p.params().is_ready()),
        "an in-process plugin's values are read as it opens"
    );
    (s, node)
}

/// `frames` stereo frames rendered in `block`-frame blocks, as a device would.
fn render(s: &mut Session, frames: usize, block: usize) {
    let mut out = vec![0.0f32; block * 2];
    for _ in 0..frames / block {
        s.render(&mut tutti_buffers::InterleavedMut::new(&mut out, ChannelLayout::STEREO).unwrap());
    }
}

/// One update at `now`, every phase, as a frame of a host.
fn update(s: &mut Session, now: Instant) -> Vec<SessionEvent> {
    let mut out = Vec::new();
    for &phase in PHASES {
        s.run_phase(phase, PhaseCx::at(now), &mut out);
    }
    out
}

/// Updates until `lanes` lanes feed the plugin's event input, and returns their
/// nodes. The lanes are the sources on event input 0, which holds while routes
/// are the node's only event feeders.
fn lanes_of(s: &mut Session, node: NodeKey, lanes: usize) -> Vec<NodeKey> {
    let now = Instant::now();
    let mut found = Vec::new();
    tutti_fixtures::wait_until("the plugin's lanes", tutti_fixtures::HANG_GUARD, || {
        assert!(
            s.modulation_problems()
                .iter()
                .all(|p| matches!(p, ModProblem::Unresolved { .. } | ModProblem::Unfed { .. })),
            "the declarations apply"
        );
        found = s
            .graph_ref()
            .sources(EventInputPort::new(node, 0))
            .expect("an event input")
            .into_iter()
            .map(|source| source.node())
            .collect();
        if found.len() < lanes {
            update(s, now);
        }
        found.len() >= lanes
    });
    found
}

/// What the plugin holds of parameter `id`.
fn held(s: &Session, node: NodeKey, id: u32) -> Option<Normalized> {
    s.plugin_view(node)
        .expect("the handle")
        .handle()
        .parameter_value(ParamId::new(id))
}

/// Calls the one-argument switch `name` the probe exports, in the image the
/// host loaded (never unloaded: the host still runs it).
fn probe_switch<T>(name: &[u8], arg: T) {
    let path = vst2_probe();
    // SAFETY: the path is the cdylib this crate's dev-dependency built.
    let lib = unsafe { libloading::Library::new(&path) }.expect("re-open the probe");
    {
        // SAFETY: the probe exports these as `extern "C" fn(T)`.
        let f: libloading::Symbol<extern "C" fn(T)> =
            unsafe { lib.get(name) }.expect("the probe's switch");
        f(arg);
    }
    std::mem::forget(lib);
}

/// **An edit in a plugin's GUI becomes its lane's knob** (doc 014 §8.2, one
/// writer per knob). The reference VST2 plugin, in process, reports
/// `audioMasterAutomate(0, 0.5)` from inside `process` (as a GUI drag does);
/// the host's drain (`editor_idle`) hands it to the parameter callback, and
/// the next update writes it into the lane's knob on parameter 0, leaving
/// parameter 1's knob where the plugin started it.
fn a_plugin_gui_edit_becomes_the_knob() {
    let (mut s, node) = session_with_probe(0.0, &[(0, 1.0), (1, 1.0)]);
    lanes_of(&mut s, node, 2);
    render(&mut s, 1_024, 128);
    update(&mut s, Instant::now());
    // The probe's parameter `i` starts at `i / 16`, and the macro adds nothing.
    assert_eq!(held(&s, node, 0), Some(Normalized::of(0.0)));
    assert_eq!(held(&s, node, 1), Some(Normalized::of(1.0 / 16.0)));

    probe_switch::<u32>(b"tutti_vst2_probe_set_automate_burst\0", 1);
    let mut out = [0.0f32; 2];
    s.render(&mut tutti_buffers::InterleavedMut::one_frame(&mut out).unwrap());
    probe_switch::<u32>(b"tutti_vst2_probe_set_automate_burst\0", 0);
    s.plugin_view(node)
        .expect("the plugin's handle")
        .handle()
        .editor_idle(tutti_fixtures::main_thread());
    update(&mut s, Instant::now());
    render(&mut s, 1_024, 128);
    update(&mut s, Instant::now());

    assert_eq!(
        held(&s, node, 0),
        Some(Normalized::of(0.5)),
        "the edit is the knob, and the lane plays it"
    );
    assert_eq!(
        held(&s, node, 1),
        Some(Normalized::of(1.0 / 16.0)),
        "the other parameter's knob stays where the plugin started it"
    );
    assert_eq!(
        s.plugin_view(node)
            .expect("hosted")
            .params()
            .get(ParamId::new(0))
            .expect("declared")
            .normalized(),
        Normalized::of(0.5),
        "and the mirror"
    );
}

/// A node with one event output and nothing else: a source of event edges
/// (the clip a MIDI feed names).
#[derive(Clone)]
struct EventSource1;

impl Node for EventSource1 {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).events(0, 1)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// **A plugin's MIDI wiring changing keeps its parameter lanes.** The
/// reference VST2 plugin (in process) has a lane on parameter 0 (a macro's
/// `+0.25` on a knob of 0), on its one event input. A MIDI source is then
/// declared on that input (`Feeder::Declared`) and taken away again: each
/// rewrite of the port's declared sources leaves the lane's edge where it was
/// (`Graph::set_sources` keeps the edges it did not make), so
/// `sources` still lists the lane and the plugin still reads `0.25`.
fn a_plugins_midi_rewiring_keeps_its_lanes() {
    let (mut s, node) = session_with_probe(1.0, &[(0, 0.25)]);
    let lane = lanes_of(&mut s, node, 1)[0];
    let clip = s.graph().add(tutti_graph::ForkByClone(EventSource1));
    let _ = s.update();
    let value = |s: &Session| held(s, node, 0).expect("a value");
    let check = |s: &mut Session, want: &[NodeKey], what: &str| {
        let mut want = want.to_vec();
        want.sort();
        for _ in 0..2 {
            update(s, Instant::now());
        }
        render(s, 1_024, 128);
        let mut sources: Vec<_> = s
            .graph_ref()
            .sources(EventInputPort::new(node, 0))
            .unwrap()
            .into_iter()
            .map(|e| e.node())
            .collect();
        sources.sort();
        assert_eq!(sources, want, "{what}: the port's sources");
        assert_eq!(
            value(s),
            Normalized::of(0.25),
            "{what}: the lane reaches the plugin"
        );
    };
    check(&mut s, &[lane], "before");
    s.graph()
        .set_feed(node, Feeder::Declared, vec![clip.event_output(0)])
        .unwrap();
    check(&mut s, &[lane, clip.erase()], "a MIDI source added");
    s.graph()
        .set_feed(node, Feeder::Declared, Vec::new())
        .unwrap();
    check(&mut s, &[lane], "the MIDI source removed");
}

/// **A plugin echoing the lane's writes does not ratchet its knob.** The
/// reference VST2 plugin (in process) with its echo on reports every value
/// `setParameter` is given back through `audioMasterAutomate`, from inside the
/// call. Its parameter 0 has a lane: a knob of 0 and a macro's `+0.25`, so
/// the lane writes 0.25. Taken as a GUI edit, that echo would become the knob
/// (0.25), the lane would then write 0.5, and so on to the clamp; the VST2
/// host drops a report made inside its own `setParameter` call
/// (`tutti-vst2-host`'s `host_write`), so after four rounds of render, drain
/// and update the knob is still 0 and the plugin still reads 0.25.
fn a_plugin_echoing_the_lane_keeps_its_knob() {
    let (mut s, node) = session_with_probe(1.0, &[(0, 0.25)]);
    lanes_of(&mut s, node, 1);
    probe_switch::<bool>(b"tutti_vst2_probe_set_echo_set_parameter\0", true);

    for round in 0..4 {
        render(&mut s, 1_024, 128);
        let handle = s
            .plugin_view(node)
            .expect("the plugin's handle")
            .handle()
            .clone();
        handle.editor_idle(tutti_fixtures::main_thread());
        update(&mut s, Instant::now());
        assert_eq!(
            handle.parameter_value(ParamId::new(0)),
            Some(Normalized::of(0.25)),
            "round {round}: the plugin reads the knob (0) plus the offset"
        );
    }
    probe_switch::<bool>(b"tutti_vst2_probe_set_echo_set_parameter\0", false);
}

/// The cases of this module, run by `main`.
pub(crate) const CASES: &[(&str, fn())] = tutti_fixtures::cases!["vst2_modulation";
a_plugin_gui_edit_becomes_the_knob,
a_plugins_midi_rewiring_keeps_its_lanes,
a_plugin_echoing_the_lane_keeps_its_knob,
];
