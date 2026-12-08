//! A hosted plugin's mode is the graph's: a mode target set on a plugin node,
//! over the reference CLAP plugin in a real `plugin-server`.
//!
//! A plugin that lists no bypass of its own is bypassed by the graph: its
//! aligned-input path is delayed by the node's **declared** latency, which for
//! a served plugin is the plugin's own latency plus the pipeline's chunk. So a
//! bypassed plugin node passes a click exactly that many frames late, its
//! server is not called while it is parked, and the host writes it nothing.
//!
//! Every figure is analytic: a single `1.0` at frame [`FIRE`], so the bypassed
//! output is `1.0` at `FIRE + L` and `+0.0` at every other frame. The plugin
//! when active adds a constant tag (`TagPassthrough`), so it is never that.
//!
//! **Build `plugin-server` first** (`cargo build -p tutti-plugin-server`):
//! it is not a dev-dependency (a cycle through `tutti-plugin`), and without it
//! every test here fails, naming that command. They must fail rather than
//! skip.

use crate::loading::{OpenPlugin, Spec};
use crate::support;
use tutti_session::Target;

use tutti_buffers::MaxBlock;

use support::clap_probe;
use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_graph_node::{Cx, ForkByClone, Io, Node, NodeKey, Prepare, Shape, Status};
use tutti_plugin_types::PluginRef;
use tutti_session::{
    ConnectError, MainOutput, Mention, ModeKind, NodeDecl, NodeMode, Owner, PatchError, PluginDecl,
    Session, SlotTarget, WireEnds, Wires,
};
use tutti_units::{SampleRate, Samples};

const RATE: SampleRate = SampleRate::SR_48K;
const BLOCK: usize = 1_024;
/// The click's frame: inside the first block, not on its edge.
const FIRE: usize = 100;

/// The server's path, and the plugin in `TagPassthrough` (`1`): it adds its
/// tag to what it is given, so an active plugin is never silent.
fn set_server() {
    // The plugin's file is probed before its variables are set.
    crate::loading::prime(&PluginRef::file(clap_probe()));
    tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
    tutti_fixtures::set_env("TUTTI_CLAP_PROBE_RENDER_MODE", "1");
}

/// `1.0` at absolute frame [`FIRE`], `+0.0` everywhere else.
#[derive(Clone, Default, PartialEq)]
struct Click {
    at: usize,
}

impl Node for Click {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).cost(tutti_graph_node::Cost::Light)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let (_, mut outs) = io.split();
        let out = outs.get(0);
        for (i, o) in out.iter_mut().enumerate() {
            *o = if self.at + i == FIRE { 1.0 } else { 0.0 };
        }
        self.at += out.len();
        Status::Modified
    }
    fn reset(&mut self) {
        self.at = 0;
    }
}

struct Rig {
    s: Session,
    plugin: NodeKey,
}

/// `Click -> plugin (input 0) -> output 0`, in an offline stereo session whose
/// block is the plugin's pipeline chunk. The plugin is put in `mode` before
/// the first commit, so its unit starts steady in it (no fade).
fn rig(mode: NodeMode) -> Rig {
    set_server();
    let mut s = Session::builder()
        .sample_rate(RATE)
        .max_block(MaxBlock::of(Samples::new(BLOCK)))
        .build()
        .expect("an offline session builds");
    let loaded = s
        .open_plugin(
            tutti_fixtures::main_thread(),
            Spec::new(PluginRef::file(clap_probe())),
        )
        .expect("the reference CLAP plugin loads");
    s.patch((
        NodeDecl::new("click", ForkByClone(Click::default())),
        PluginDecl::new("plugin", loaded),
        Mention::new("click")
            .output(0)
            .connect(Mention::new("plugin").input(0))
            .unfaded(),
        Mention::new("plugin")
            .output(0)
            .connect(MainOutput::input(0))
            .unfaded(),
    ))
    .expect("patches");
    let plugin = s.plugin_key(&"plugin").expect("declared");
    s.set(SlotTarget::<ModeKind>::of(plugin).to(mode))
        .expect("the plugin node is there");
    let _ = s.update();
    Rig {
        s,
        plugin: plugin.erase(),
    }
}

impl Rig {
    /// Renders `blocks` blocks and returns output channel 0, concatenated.
    fn render(&mut self, blocks: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(blocks * BLOCK);
        let mut block = vec![f32::NAN; BLOCK * 2];
        for _ in 0..blocks {
            self.s
                .render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
            out.extend(block.iter().step_by(2));
        }
        out
    }

    /// Waits until the server has answered the chunk the node last submitted.
    fn answered(&self) {
        tutti_fixtures::wait_until(
            "the server to answer the chunk in flight",
            tutti_fixtures::HANG_GUARD,
            || {
                self.s
                    .plugin_view(self.plugin)
                    .expect("hosted")
                    .diagnostics()
                    .chunk_in_flight_answered()
            },
        );
    }

    /// The blocks the plugin's server has answered.
    fn replies(&self) -> u64 {
        self.s
            .plugin_view(self.plugin)
            .expect("hosted")
            .diagnostics()
            .block_counts()
            .replies
            .get()
    }
}

/// **A bypassed plugin passes its input delayed by its declared latency, bit
/// for bit.** `L` is the graph's figure for the node (the plugin's latency and
/// the pipeline's chunk, so at least [`BLOCK`]); the click comes out at
/// `FIRE + L` as `1.0` and every other frame is `+0.0`, the first `L` being
/// what the bypass line held (silence at start).
#[test]
fn a_bypassed_plugin_passes_a_click_its_declared_latency_late() {
    let mut r = rig(NodeMode::Bypassed);
    let latency = r.s.node(&"plugin").unwrap().latency().get();
    assert!(
        latency >= BLOCK,
        "a served plugin's node declares at least its pipeline chunk, got {latency}"
    );

    let out = r.render((FIRE + latency) / BLOCK + 2);
    for (frame, &x) in out.iter().enumerate() {
        let want: f32 = if frame == FIRE + latency { 1.0 } else { 0.0 };
        assert_eq!(
            x.to_bits(),
            want.to_bits(),
            "frame {frame}: {x} (the click is due at {}, L = {latency})",
            FIRE + latency
        );
    }
}

/// **A plugin without a bypass of its own is bypassed by the executor, and the
/// host writes nothing to it.** The reference plugin lists no bypass: it claims
/// none, the session ticks over it (each `update` reconciles the plugins it
/// hosts) and its click still comes out late, as the executor's bypass delays
/// it, and no write is counted.
#[test]
fn a_plugin_without_its_own_bypass_is_left_to_the_executor() {
    let mut r = rig(NodeMode::Bypassed);
    let latency = r.s.node(&"plugin").unwrap().latency().get();
    let mut out = Vec::new();
    for _ in 0..(FIRE + latency) / BLOCK + 2 {
        out.extend(r.render(1));
        let _ = r.s.update();
    }
    assert_eq!(
        out[FIRE + latency].to_bits(),
        1.0f32.to_bits(),
        "the click is the executor's bypass line, ticks and all"
    );
    let plugin = r.s.plugin_view(r.plugin).expect("hosted");
    let declared: Vec<_> = plugin.params().iter().cloned().collect();
    assert!(!declared.is_empty(), "the plugin's parameter list is read");
    assert_eq!(
        tutti_plugin_types::bypass_parameter(&declared),
        None,
        "the plugin declares no bypass parameter of its own"
    );
    assert_eq!(plugin.bypass_writes_unapplied(), 0);
}

/// **A bypassed plugin is parked: its server is not called.** Bypassed from
/// the start (so no fade), its server answers no block; made active again, it
/// is reset, called and heard (its tag is not silence).
#[test]
fn a_bypassed_plugin_is_not_called_and_comes_back() {
    let mut r = rig(NodeMode::Bypassed);
    // Each block waits for the server to answer the chunk before it, and the last
    // for the one it submitted: the count not moving is the node not calling the
    // server, not a late reply.
    let before = r.replies();
    for _ in 0..8 {
        r.answered();
        let _ = r.render(1);
    }
    r.answered();
    assert_eq!(
        r.replies(),
        before,
        "the server answered blocks while its node was bypassed"
    );

    r.s.set(SlotTarget::<ModeKind>::of(r.plugin).to(NodeMode::Active))
        .expect("the plugin node is there");
    let _ = r.s.update();
    // The served pipeline is realtime here: a block whose reply is late plays
    // silence and is not counted. So each block waits for the chunk before it to
    // be answered, and the plugin is waited for (reset, the warm-up of `L`
    // frames, the 256-frame fade, then the plugin alone), up to a bound that
    // only a plugin that never comes back reaches.
    tutti_fixtures::wait_until(
        "the plugin to be heard after it was made active",
        tutti_fixtures::HANG_GUARD,
        || {
            r.answered();
            let out = r.render(1);
            r.replies() > before && out.iter().any(|&x| x != 0.0)
        },
    );
}

/// **A plugin declaration is a wire start that leaves from its own key**: a
/// wire from it back into itself is refused with ends that leave from
/// `"plugin"`.
#[test]
fn a_plugin_wire_leaves_from_its_own_key() {
    set_server();
    let mut s = Session::builder()
        .sample_rate(RATE)
        .max_block(MaxBlock::of(Samples::new(BLOCK)))
        .build()
        .expect("an offline session builds");
    let loaded = s
        .open_plugin(
            tutti_fixtures::main_thread(),
            Spec::new(PluginRef::file(clap_probe())),
        )
        .expect("the reference CLAP plugin loads");
    let plugin = PluginDecl::new("plugin", loaded);
    let wire = plugin.connect(Mention::new("plugin"));

    match s.patch((plugin, wire)) {
        Err(PatchError::Wire {
            ends: WireEnds::Main(Owner::App("plugin"), Owner::App("plugin")),
            cause: ConnectError::Itself(_),
        }) => {}
        other => panic!("{other:?}"),
    }
}
