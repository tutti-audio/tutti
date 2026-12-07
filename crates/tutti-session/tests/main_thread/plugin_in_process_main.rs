//! A plugin hosted in process, through the session: the swap of the plugin at a
//! node, a state restore, and a plugin that changes its ports. The reference CLAP
//! plugin (`Hosting::InProcess`) resolved through a catalog that probed it. The
//! load and the drop of what only the main thread may drop are
//! `plugin_load_main.rs`; the served half is `tests/plugin/plugin_served.rs`.
//!
//! Build the probe first: `cargo build -p tutti-plugin-probe`.

use crate::committed::committed;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;
use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_platform::Instant;
use tutti_session::Target;

use tutti_clap_test_plugin::{ClapProbe, ClapSwitch, Site, ThreadAnswer};

use crate::loading::Perform as _;
use crate::loading::{Hosted as _, LoadFrom as _, OpenFrom as _};
use tutti_buffers::MaxBlock;
use tutti_plugin_db::PluginDb;
use tutti_plugin_db::{Catalog, CatalogConfig, Hosting};
use tutti_plugin_types::{Locator, PluginId};
use tutti_session::{Committed, PluginChange, Session, SessionEvent, WireEnds, WireStart, Wires};
use tutti_units::{SampleRate, Samples};

use crate::support::clap_probe;

fn probe() -> &'static ClapProbe {
    static PROBE: OnceLock<ClapProbe> = OnceLock::new();
    PROBE.get_or_init(|| {
        ClapProbe::open(
            &tutti_fixtures::cdylib("tutti_clap_test_plugin", "tutti-clap-test-plugin"),
            &clap_probe(),
        )
    })
}

/// Where the plugin's last `deactivate` ran: the in-process instance closes
/// there when its last owner drops.
fn deactivation() -> ThreadAnswer {
    probe().thread_capture().sites[Site::Deactivate as usize]
}

fn second_id() -> PluginId {
    PluginId::Clap(
        tutti_clap_test_plugin::SECOND_PLUGIN_ID
            .to_str()
            .expect("utf-8")
            .into(),
    )
}

fn id() -> PluginId {
    PluginId::Clap(
        tutti_clap_test_plugin::PLUGIN_ID
            .to_str()
            .expect("utf-8")
            .into(),
    )
}

/// A catalog that probed the reference plugin.
fn catalog() -> (Catalog, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("a scratch directory");
    let config =
        CatalogConfig::new(dir.path()).probe_locator(Locator::at(tutti_fixtures::plugin_probe()));
    let mut catalog = Catalog::new(PluginDb::new(), config, |_| Ok(()));
    let task = catalog
        .register(clap_probe(), tutti_fixtures::executor().downgrade())
        .expect("a plugin file");
    let scanned = tutti_fixtures::block_on(task).expect("the executor lives");
    let result = catalog
        .apply(scanned)
        .expect("the output of this catalog's own scan");
    assert!(result.failures().is_empty(), "{:?}", result.failures());
    (catalog, dir)
}

/// The key a plugin is declared under.
const PLUGIN: &str = "plugin";

/// `id` loaded as `hosting` and declared under [`PLUGIN`]: the key of its
/// node. The plugin's events name that key.
fn declare(
    s: &mut Session,
    catalog: &Catalog,
    id: &PluginId,
    hosting: Hosting,
) -> tutti_session::Key<tutti_session::AnyPlugin> {
    let loaded = s
        .open_from(tutti_fixtures::main_thread(), catalog, id, hosting, None)
        .unwrap();
    s.patch(tutti_session::PluginDecl::new(PLUGIN, loaded))
        .expect("declares");
    s.plugin_key(&PLUGIN).expect("declared")
}

/// The plugin loaded, declared under `"fx"` and wired to the main output.
fn declare_on_main(
    s: &mut Session,
    catalog: &Catalog,
    hosting: Hosting,
) -> tutti_session::Key<tutti_session::AnyPlugin> {
    let loaded = s
        .open_from(tutti_fixtures::main_thread(), catalog, &id(), hosting, None)
        .unwrap();
    s.patch((
        tutti_session::PluginDecl::new("fx", loaded),
        tutti_session::Mention::new("fx").connect(tutti_session::MainOutput),
    ))
    .expect("declares");
    s.plugin_key(&"fx").expect("declared")
}

fn session() -> Session {
    Session::builder()
        .max_block(MaxBlock::of(Samples::new(512)))
        .build()
        .expect("an offline session builds")
}

/// **A swap replaces an in-process node's plugin too**: the swap runs on the
/// main thread, which its proof says, and the node is the second plugin after
/// it, the first closing on the main thread.
fn a_swap_replaces_an_in_process_nodes_plugin() {
    probe().thread_reset();
    let (catalog, _dir) = catalog();
    let mut s = session();
    let main = tutti_fixtures::main_thread();
    let (_, node) = s
        .load_from(main, &catalog, &id(), Hosting::InProcess, None)
        .unwrap();
    let second = tutti_clap_test_plugin::SECOND_PLUGIN_ID.to_str().unwrap();
    assert_ne!(
        crate::loading::clap_id(s.plugin_view(node).unwrap().plugin()),
        second
    );

    let next = s.load_in_process(&second_id(), &catalog).run(main).unwrap();
    s.swap_plugin(node, next, main).unwrap();
    assert_eq!(
        crate::loading::clap_id(s.plugin_view(node).unwrap().plugin()),
        second
    );
    // The outgoing plugin retires to the graveyard and closes in an update here.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !deactivation().observed {
        assert!(Instant::now() < deadline, "the first plugin never closed");
        let _ = s.update();
        thread::yield_now();
    }
    assert!(deactivation().is_main, "{:?}", deactivation());
    s.close(main);
}

/// **A swap from an in-process plugin to a served one takes the served kind's
/// recovery.** The node was hosted in process, which is never reloaded; once a
/// served plugin is swapped in and its server dies, the session reloads it, as
/// it does a served plugin it loaded itself.
fn a_served_plugin_swapped_over_an_in_process_one_is_reloaded_when_it_dies() {
    let mut env = tutti_fixtures::ScopedEnv::new();
    env.set("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
    let (catalog, _dir) = catalog();
    let mut s = session();
    let main = tutti_fixtures::main_thread();
    let node = declare(&mut s, &catalog, &id(), Hosting::InProcess);
    let served = {
        use crate::loading::Block as _;
        s.load_out_of_process(&second_id(), &catalog)
            .block()
            .expect("the served plugin loads")
    };
    s.swap_plugin(node, served, main).unwrap();
    s.plugin_view(node).unwrap().diagnostics().terminate(
        tutti_plugin_types::TerminationReason::Hung {
            blocks: 16,
            held: Duration::from_secs(5),
        },
    );
    // Only a hang guards this loop: the session reports what it does about
    // the death, a reload or the end of the node's plugin.
    let guard = Instant::now() + Duration::from_secs(60);
    let change = 'seen: loop {
        for event in s.update() {
            if let SessionEvent::Plugin(event) = event
                && matches!(
                    event.change,
                    PluginChange::Reloading { .. } | PluginChange::Died { .. }
                )
            {
                break 'seen event.change;
            }
        }
        assert!(Instant::now() < guard, "the death was never seen");
        thread::yield_now();
    };
    assert!(
        matches!(change, PluginChange::Reloading { .. }),
        "a served plugin is reloaded: {change:?}"
    );
    s.close(main);
}

/// **An in-process plugin with other ports is refused by a swap and the node
/// keeps its plugin**, as a served one does; the refused plugin stays loaded,
/// and the graph still commits.
fn an_in_process_swap_to_other_ports_is_refused() {
    let (catalog, _dir) = catalog();
    let mut s = session();
    let main = tutti_fixtures::main_thread();
    let (_, node) = s
        .load_from(main, &catalog, &id(), Hosting::InProcess, None)
        .unwrap();
    let before = crate::loading::clap_id(s.plugin_view(node).unwrap().plugin()).to_owned();

    // The next plugin opened has the probe's aux-bus layout.
    probe().set(ClapSwitch::PortLayout, 1);
    probe().thread_reset();
    let other = s.load_in_process(&second_id(), &catalog).run(main).unwrap();
    let refused = s.swap_plugin(node, other, main);
    let Err(tutti_session::SwapPluginError::Ports { node: other, .. }) = refused else {
        panic!("other ports are refused: {refused:?}");
    };
    assert_eq!(
        crate::loading::clap_id(s.plugin_view(node).unwrap().plugin()),
        before
    );
    assert!(
        !deactivation().observed,
        "the refused plugin is still loaded, and open"
    );
    assert!(
        s.update()
            .iter()
            .all(|event| !matches!(event, SessionEvent::CommitRefused(_))),
        "the graph still commits"
    );
    drop(other);
    let closed = deactivation();
    assert!(closed.observed && closed.is_main, "{closed:?}");
    s.close(main);
}

/// A value saved through `save_state`, then moved, is the value the plugin and
/// its mirror hold after `restore_state` is run on the main thread and applied.
fn restore_round_trip(hosting: Hosting) {
    const CUTOFF: tutti_units::ParamId = tutti_units::ParamId::new(101);
    let mut env = tutti_fixtures::ScopedEnv::new();
    env.set("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
    let (catalog, _dir) = catalog();
    let mut s = session();
    // Wired to the output, so blocks run the plugin: an in-process plugin takes
    // a host write at the head of its next block.
    let node = declare_on_main(&mut s, &catalog, hosting);
    let blocks = |s: &mut Session| {
        for _ in 0..4 {
            let _ = s.update();
            let mut out = vec![0.0f32; 512 * 2];
            s.render(
                &mut tutti_buffers::InterleavedMut::new(
                    &mut out,
                    tutti_buffers::ChannelLayout::STEREO,
                )
                .unwrap(),
            );
        }
    };
    blocks(&mut s);
    let knob = |s: &Session| {
        s.plugin_view(node)
            .unwrap()
            .params()
            .get(CUTOFF)
            .unwrap()
            .normalized()
            .get()
    };
    let set = |s: &Session, v: f64| {
        let target = s
            .plugin_view(node)
            .unwrap()
            .params()
            .get(CUTOFF)
            .expect("the plugin declares the parameter")
            .target();

        s.set(target.to(tutti_units::Normalized::of(v))).unwrap();
    };

    set(&s, 0.9);
    blocks(&mut s);
    let state = s
        .save_state(&"fx", tutti_plugin_types::StateUse::Project)
        .expect("a node holds the plugin")
        .perform()
        .expect("a state");

    set(&s, 0.1);
    blocks(&mut s);
    s.restore_state(&"fx", tutti_session::Saved::new(state))
        .expect("its own plugin's")
        .perform()
        .expect("the plugin takes it");
    // The mirror is read again by the next updates.
    let deadline = Instant::now() + Duration::from_secs(30);
    while (knob(&s) - 0.9).abs() > 1e-6 {
        assert!(
            Instant::now() < deadline,
            "the saved value never came back: {}",
            knob(&s)
        );
        blocks(&mut s);
        thread::yield_now();
    }
    s.close(tutti_fixtures::main_thread());
}

/// Renders four blocks of `s`, updating before each: an in-process plugin takes a
/// host write at the head of a block it runs in.
fn blocks(s: &mut Session) {
    for _ in 0..4 {
        let _ = s.update();
        let mut out = vec![0.0f32; 512 * 2];
        s.render(
            &mut tutti_buffers::InterleavedMut::new(&mut out, tutti_buffers::ChannelLayout::STEREO)
                .unwrap(),
        );
    }
}

/// **A save after a write with no block states the write in `pending`, and a
/// block makes it the plugin's; a restore replays what a save stated.** The
/// plugin's own bytes hold the value it had applied; the host's write is beside
/// them until a block has run, and a restore of that save ends on the wanted
/// value after one block.
fn a_save_after_a_write_states_it_pending_and_a_restore_replays_it() {
    const CUTOFF: tutti_units::ParamId = tutti_units::ParamId::new(101);
    let own = |saved: &tutti_session::Saved| {
        tutti_clap_test_plugin::saved_normalized(saved.state().bytes(), CUTOFF.get())
            .expect("the state holds the parameter")
    };
    let (catalog, _dir) = catalog();
    let mut s = session();
    let main = tutti_fixtures::main_thread();
    let node = declare_on_main(&mut s, &catalog, Hosting::InProcess);
    blocks(&mut s);
    let set = |s: &Session, v: f64| {
        let target = s
            .plugin_view(node)
            .unwrap()
            .params()
            .get(CUTOFF)
            .expect("the plugin declares the parameter")
            .target();
        s.set(target.to(tutti_units::Normalized::of(v))).unwrap();
    };
    // A save on the main thread answers at once, and never waits for a block.
    let save = |s: &Session| {
        crate::loading::now_or_never(
            s.save_state(&"fx", tutti_plugin_types::StateUse::Project)
                .expect("a node holds the plugin"),
        )
        .expect("a save on the main thread answers at once")
        .expect("a state")
    };

    let applied = save(&s);
    assert!(applied.pending().is_empty(), "nothing was written");
    set(&s, 0.9);
    let waiting = save(&s);
    assert_eq!(
        waiting.pending(),
        [(CUTOFF, tutti_units::Normalized::of(0.9))],
        "no block has applied the write"
    );
    assert!(
        (own(&waiting) - 0.9).abs() > 1e-3,
        "the plugin's bytes do not hold it: {}",
        own(&waiting)
    );
    blocks(&mut s);
    let after = save(&s);
    assert!(after.pending().is_empty(), "a block applied it");
    assert!((own(&after) - 0.9).abs() < 1e-4, "{}", own(&after));

    // A save made with a write pending, restored into a plugin that has moved on:
    // one block later the plugin holds the wanted value.
    set(&s, 0.1);
    let stated = save(&s);
    blocks(&mut s);
    set(&s, 0.6);
    blocks(&mut s);
    assert!((own(&save(&s)) - 0.6).abs() < 1e-4);
    // The follow-up (the state's pending writes) is the plugin inbox's: the update
    // in `blocks` finds the note the answer left before the future resolved.
    tutti_fixtures::block_on(s.restore_state(&"fx", stated).expect("its own plugin's"))
        .expect("the plugin takes it");
    blocks(&mut s);
    assert!(
        (own(&save(&s)) - 0.1).abs() < 1e-4,
        "the replayed write is the plugin's after a block: {}",
        own(&save(&s))
    );
    s.close(main);
}

/// **A restore applies the saved state to an in-process plugin**: its
/// writes reach the plugin at the head of a block, so the saved state holds the
/// value the blocks delivered, and the restore moves it back.
fn a_restore_applies_the_saved_state_to_an_in_process_plugin() {
    restore_round_trip(Hosting::InProcess);
}

/// **A restore applies the saved state to a served plugin**.
fn a_restore_applies_the_saved_state_to_a_served_plugin() {
    restore_round_trip(Hosting::OutOfProcess);
}

/// An in-process plugin in a node, in `layout`'s ports, rendering its
/// closed-form tags (`TagOnly`: output channel `c` of port `p` holds
/// `probe_tag(p, c)`), its stereo input fed by two constants and its first two
/// outputs on the main output.
struct Rebound {
    s: Session,
    node: tutti_session::Key<tutti_session::AnyPlugin>,
    /// The plugin's load, which a patch declares again beside what it adds.
    loaded: tutti_session::LoadedPlugin,
}

fn rebound(layout: u32) -> Rebound {
    rebound_with(layout, |_| {})
}

/// The declarations of a [`Rebound`]: the plugin, its stereo input fed by two
/// constants and its first two outputs on the main output.
fn rebound_parts(
    loaded: &tutti_session::LoadedPlugin,
) -> tutti_session::Declarations<&'static str, tutti_session::Graph> {
    use tutti_graph_node::ForkByClone;
    use tutti_nodes::testing::Const;
    use tutti_session::{Declarations, MainOutput, Mention, NodeDecl, PluginDecl};
    let mut d = Declarations::<&'static str, tutti_session::Graph>::default();
    d.extend([
        NodeDecl::new("a", ForkByClone(Const::mono(0.25))),
        NodeDecl::new("b", ForkByClone(Const::mono(0.5))),
        NodeDecl::new("pair", ForkByClone(Const::new(0.0, ChannelLayout::STEREO))),
    ]);
    d.extend([
        Mention::new("a")
            .output(0)
            .connect(Mention::new(PLUGIN).input(0))
            .unfaded(),
        Mention::new("b")
            .output(0)
            .connect(Mention::new(PLUGIN).input(1))
            .unfaded(),
    ]);
    d.extend([Mention::new("pair").connect(Mention::new(PLUGIN)).unfaded()]);
    d.extend([Mention::new(PLUGIN).connect(MainOutput).unfaded()]);
    d.extend([PluginDecl::new(PLUGIN, loaded.clone())]);
    d
}

/// [`rebound`] with the declarations `extra` adds to its patch.
fn rebound_with(
    layout: u32,
    extra: impl FnOnce(&mut tutti_session::Declarations<&'static str, tutti_session::Graph>),
) -> Rebound {
    probe().set(ClapSwitch::PortLayout, layout);
    probe().set(ClapSwitch::RenderMode, 2);
    let (catalog, _dir) = catalog();
    let mut s = session();
    let loaded = s
        .open_from(
            tutti_fixtures::main_thread(),
            &catalog,
            &id(),
            Hosting::InProcess,
            None,
        )
        .unwrap();
    let mut d = rebound_parts(&loaded);
    extra(&mut d);
    s.patch(d).expect("declares");
    let node = s.plugin_key(&PLUGIN).expect("declared");
    // Commits the wiring.
    let _ = s.update();
    Rebound { s, node, loaded }
}

impl Rebound {
    /// Updates and renders until `done`, returning every update's events.
    fn until(
        &mut self,
        what: &str,
        mut done: impl FnMut(&mut Session) -> bool,
    ) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            events.extend(self.s.update());
            let mut out = vec![0.0f32; 512 * 2];
            self.s.render(
                &mut tutti_buffers::InterleavedMut::new(
                    &mut out,
                    tutti_buffers::ChannelLayout::STEREO,
                )
                .unwrap(),
            );
            if done(&mut self.s) {
                return events;
            }
            assert!(Instant::now() < deadline, "{what} never happened");
            thread::yield_now();
        }
    }

    /// The main output's channel `ch` of one rendered block.
    fn channel(&mut self, ch: usize) -> Vec<f32> {
        let mut block = vec![f32::NAN; 512 * 2];
        self.s.render(
            &mut tutti_buffers::InterleavedMut::new(
                &mut block,
                tutti_buffers::ChannelLayout::STEREO,
            )
            .unwrap(),
        );
        block.iter().skip(ch).step_by(2).copied().collect()
    }

    /// The plugin announces new ports.
    fn change_ports(&self, layout: u32) {
        probe().set(ClapSwitch::PortLayout, layout);
        // `LIST | CHANNEL_COUNT`: what a host restarts the plugin for.
        probe().set(ClapSwitch::RequestPortsRescan, 0x24);
    }

    /// The plugin renders through its node: output 0 holds the tag of port 0,
    /// channel 0, and output 1 that of channel 1.
    fn renders(&mut self) -> bool {
        self.renders_lead() && self.channel(1).iter().all(|&v| v == 2.0)
    }

    /// Updates and renders until a commit has been sent from the update that
    /// first finds `staged`: the one that carries the successor node to the
    /// executor and cuts the node that held the Processor.
    fn until_commit_carries_successor(&mut self, staged: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let (mut seen, mut sent) = (false, 0);
        while sent == 0 {
            let events = self.s.update();
            seen |= staged(&self.s);
            if seen {
                sent += committed(&events);
            }
            let _ = self.channel(0);
            assert!(Instant::now() < deadline, "no commit carried the successor");
            thread::yield_now();
        }
    }

    /// Updates until the plugin renders through its node on output 0.
    fn until_renders_lead(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.renders_lead() {
            assert!(Instant::now() < deadline, "the plugin never rendered");
            let _ = self.s.update();
            thread::yield_now();
        }
    }

    /// The plugin renders through its node on output 0 alone, which the
    /// app's broken graph leaves wired.
    fn renders_lead(&mut self) -> bool {
        self.channel(0).iter().all(|&v| v == 1.0)
    }
}

fn unwired_of(events: &[SessionEvent]) -> Vec<(&'static str, Vec<WireEnds<&'static str>>)> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Unwired { key, wires } => Some((*key, wires.clone())),
            _ => None,
        })
        .collect()
}

/// **A plugin that widens its ports gets a node with them, at the same key,
/// and renders through it.** The stereo plugin announces `[2, 1]` buses: the
/// node at its key declares three outputs, nothing is unwired, the plugin runs
/// on (it was told to restart once, by its own change, and not again for the
/// move), and its tags reach the main output through the new node.
fn a_plugin_that_widens_its_ports_is_re_inserted_wider() {
    let mut r = rebound(0);
    assert_eq!(r.s.node(&PLUGIN).unwrap().outputs(), 2);
    r.until("a block", |s| s.node(&PLUGIN).is_ok());
    assert!(r.renders(), "the plugin renders through its first node");

    probe().reset_activation();
    r.change_ports(1);
    let events = r.until("the wider node", |s| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3)
    });
    assert!(unwired_of(&events).is_empty(), "wider unwires nothing");
    assert_eq!(r.s.node(&PLUGIN).unwrap().inputs(), 3);
    // The plugin restarted once, for its own change of ports; the move of its
    // Processor to the new node restarts nothing.
    let restarts = probe().activation_count();
    assert_eq!(restarts, 1, "one activation, the plugin's own restart");
    // The Processor moves to the new node at a later tick.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !r.renders() {
        assert!(Instant::now() < deadline, "the new node never rendered");
        let _ = r.s.update();
        thread::yield_now();
    }
    assert_eq!(
        probe().activation_count(),
        restarts,
        "the Processor moved with no further activation"
    );
    r.s.close(tutti_fixtures::main_thread());
}

impl Rebound {
    /// The app stages an edit no commit accepts: a stereo bus wired to the main
    /// output, which then narrows to one channel. Until
    /// [`fix_graph`](Self::fix_graph), every commit is refused.
    fn break_graph(&mut self) {
        use tutti_buffers::{ChannelLayout, ChannelTopology};
        use tutti_graph_node::ForkByClone;
        use tutti_nodes::testing::Const;
        use tutti_session::{Mention, NodeDecl};
        let stereo = ChannelTopology::unassigned(ChannelLayout::STEREO).unwrap();
        self.s
            .declare_main_output_topology(stereo)
            .expect("a stereo main output");
        let mut d = rebound_parts(&self.loaded);
        d.extend([NodeDecl::new(
            "wide",
            ForkByClone(Const::new(0.0, ChannelLayout::STEREO)),
        )]);
        d.extend([Mention::new("wide")
            .bus_output(0)
            .connect(tutti_session::MainOutput)
            .unfaded()]);
        self.s.patch(d).expect("declares the wide bus");
        let _ = self.s.update();
        let mono = ChannelTopology::unassigned(ChannelLayout::from_count(1)).unwrap();
        self.s
            .declare_main_output_topology(mono)
            .expect("a mono main output");
    }

    /// The main output is stereo again, so the next commit is accepted.
    fn fix_graph(&mut self) {
        use tutti_buffers::{ChannelLayout, ChannelTopology};
        let stereo = ChannelTopology::unassigned(ChannelLayout::STEREO).unwrap();
        self.s
            .declare_main_output_topology(stereo)
            .expect("a stereo main output");
    }
}

/// **A plugin whose ports change while the app's graph cannot commit keeps
/// rendering through the node it has.** The successor is staged in the graph, and
/// the plugin's Processor is recalled from the running node only once a commit has
/// carried the successor to the executor: until then the plugin sounds, and the
/// rebuild waits.
fn the_predecessor_still_renders_the_plugin_while_the_commit_that_carries_its_successor_is_refused()
{
    let mut r = rebound(0);
    r.until("a block", |s| s.node(&PLUGIN).is_ok());
    assert!(r.renders(), "the plugin renders through its first node");
    r.break_graph();
    r.change_ports(1);
    let events = r.until("the wider node staged", |s| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3)
    });
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SessionEvent::CommitRefused(_))),
        "the graph cannot commit: {events:?}"
    );
    let mut sent = 0;
    for round in 0..16 {
        sent += committed(&r.s.update());
        assert!(
            r.renders_lead(),
            "round {round}: the plugin went silent before a commit carried its successor"
        );
    }
    assert_eq!(sent, 0, "no commit");
    r.s.close(tutti_fixtures::main_thread());
}

/// **The plugin's Processor moves to the successor when a commit that carries it
/// is sent, with no second action by the app.** The app fixes its graph; the
/// updates that follow commit it and hand the plugin over, and the successor
/// renders.
fn the_plugin_moves_to_its_successor_when_a_commit_succeeds() {
    let mut r = rebound(0);
    r.until("a block", |s| s.node(&PLUGIN).is_ok());
    r.break_graph();
    r.change_ports(1);
    let _ = r.until("the wider node staged", |s| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3)
    });
    r.fix_graph();
    r.until_commit_carries_successor(|_| true);
    r.until_renders_lead();
    r.s.close(tutti_fixtures::main_thread());
}

/// A MIDI map that sends controller `cc` to parameter 101.
fn cc_map(cc: u8) -> tutti_session::MidiMap {
    use tutti_plugin_types::{MidiAssignment, MidiSource};
    tutti_session::MidiMap::new([MidiAssignment {
        channel: None,
        source: MidiSource::ControlChange(tutti_ump::U7::of(cc)),
        param: tutti_units::ParamId::new(101),
    }])
}

impl Rebound {
    /// Writes a MIDI map to the plugin and renders a block that takes it.
    fn write_map(&mut self) -> (tutti_session::PluginMidiMapTarget, tutti_session::MidiMap) {
        self.until("a block", |s| s.node(&PLUGIN).is_ok());
        let target = self.s.plugin_view(self.node).unwrap().midi_map();
        let map = cc_map(1);
        self.s.set(target.to(map.clone())).unwrap();
        assert!(self.renders_lead(), "the node renders the plugin");
        (target, map)
    }

    /// Writes the map of controller `cc` and updates and renders until it reads
    /// applied: the node in service takes a write after a refused swap.
    fn writes_and_applies(&mut self, target: tutti_session::PluginMidiMapTarget, cc: u8) {
        use tutti_session::{Reading, Tracked as _};
        let map = cc_map(cc);
        self.s.set(target.to(map.clone())).unwrap();
        self.until(
            "the second map applied",
            |s| matches!(s.get(target.reading()), Ok(Reading::Applied(m)) if m == map),
        );
    }
}

/// **A write to the app's MIDI map reads applied by the node that renders the
/// plugin until its successor is installed, and pending from then until the
/// successor's first block.** The successor is built and staged, and the node
/// that holds the Processor keeps the reading (the map it applies) until the
/// update that hands the plugin over moves it.
///
/// Spec: tutti.midimap.set#4
fn a_midi_map_reading_follows_the_node_that_renders_until_its_successor_is_installed() {
    use tutti_session::{Reading, Tracked as _};
    let mut r = rebound(0);
    let (target, map) = r.write_map();
    assert_eq!(
        r.s.get(target.reading()).unwrap(),
        Reading::Applied(map.clone())
    );

    r.change_ports(1);
    let deadline = Instant::now() + Duration::from_secs(30);
    // Whether the reading was applied while the successor stood staged.
    let mut applied_while_staged = false;
    loop {
        let _ = r.s.update();
        let staged = r.s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3);
        match r.s.get(target.reading()).expect("the target stays") {
            Reading::Pending { wanted, applied } => {
                assert!(applied_while_staged, "a built successor took the reading");
                assert_eq!(wanted, map);
                assert_eq!(
                    applied,
                    tutti_session::MidiMap::default(),
                    "the successor took nothing"
                );
                break;
            }
            Reading::Applied(applied) => {
                assert_eq!(applied, map, "the node in service");
                applied_while_staged |= staged;
            }
        }
        assert!(
            Instant::now() < deadline,
            "the successor was never installed"
        );
        let _ = r.channel(0);
    }
    r.until("the successor's first block", |s| {
        matches!(s.get(target.reading()), Ok(Reading::Applied(_)))
    });
    r.s.close(tutti_fixtures::main_thread());
}

/// **A rebuild the graph answers Busy keeps the reading on the node that
/// renders.** The sample-rate change is between its two commits, so the swap is
/// refused and asked again: until the successor is installed the reading is the
/// map the old node applies.
///
/// Spec: tutti.midimap.set#4
fn a_midi_map_reading_stays_on_the_old_node_while_the_graph_refuses_the_swap_as_busy() {
    use tutti_session::{Reading, Tracked as _};
    let mut r = rebound(0);
    let (target, map) = r.write_map();
    r.s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    assert_eq!(r.s.commit(), Committed::Retry, "mid re-prepare");
    r.change_ports(1);
    // No block runs, so the re-prepare stays between its commits and every
    // update's swap is answered Busy.
    for _ in 0..16 {
        let _ = r.s.update();
        assert_eq!(r.s.node(&PLUGIN).unwrap().outputs(), 2, "nothing staged");
        assert_eq!(
            r.s.get(target.reading()).unwrap(),
            Reading::Applied(map.clone())
        );
    }
    r.until("the wider node", |s| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3)
    });
    r.until(
        "the successor's first block",
        |s| matches!(s.get(target.reading()), Ok(Reading::Applied(m)) if m == map),
    );
    r.writes_and_applies(target, 2);
    r.s.close(tutti_fixtures::main_thread());
}

/// **A rebuild the graph refuses for good keeps the reading on the node that
/// renders.** The editor is poisoned, the swap fails and the refusal is
/// reported: the reading is the map the node in service applies.
///
/// Spec: tutti.midimap.set#4
fn a_midi_map_reading_stays_on_the_old_node_when_the_graph_fails_the_swap() {
    use tutti_session::{PluginChange, PluginEvent, Reading, Tracked as _};
    let mut r = rebound(0);
    let (target, map) = r.write_map();
    let mut d = rebound_parts(&r.loaded);
    d.extend([tutti_session::NodeDecl::new(
        "grenade",
        tutti_graph_node::ForkByClone(crate::grenade::Grenade),
    )]);
    r.s.patch(d).expect("declares the grenade");
    // The grenade is staged and not yet sent, so the re-prepare's first half
    // prepares it: its panic poisons the editor.
    r.s.set_sample_rate(SampleRate::SR_96K)
        .expect_err("the grenade poisons the editor");
    r.change_ports(1);
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut refused = false;
    while !refused {
        assert!(Instant::now() < deadline, "no refusal was reported");
        refused = r.s.update().into_iter().any(|e| {
            matches!(
                e,
                SessionEvent::Plugin(PluginEvent {
                    change: PluginChange::PortsRefused { .. },
                    ..
                })
            )
        });
        let _ = r.channel(0);
        thread::yield_now();
    }
    assert_eq!(r.s.node(&PLUGIN).unwrap().outputs(), 2, "the node stays");
    r.until(
        "a block",
        |s| matches!(s.get(target.reading()), Ok(Reading::Applied(m)) if m == map),
    );
    r.writes_and_applies(target, 2);
    r.s.close(tutti_fixtures::main_thread());
}

/// **From the block that applies the cut to the update that hands the plugin
/// over, the successor renders silence and nothing is reported.** The commit
/// that carries the successor cuts the node that held the Processor, which
/// returns it as it was; the successor has none until the pump lends it. In that
/// block the plugin's output is exactly zero (never its tags, never stale data),
/// no update reports a refusal or a loss, and the plugin renders again within
/// one update of the commit's.
fn the_successor_is_silent_and_unreported_between_the_cut_and_the_hand_over() {
    let mut r = rebound(0);
    r.until("a block", |s| s.node(&PLUGIN).is_ok());
    r.break_graph();
    r.change_ports(1);
    let _ = r.until("the wider node staged", |s| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3)
    });
    r.fix_graph();
    let mut cut = None;
    let mut rendered = None;
    for round in 0..16 {
        let events = r.s.update();
        let lead = r.channel(0);
        assert!(
            !events.iter().any(|e| matches!(
                e,
                SessionEvent::CommitRefused(_)
                    | SessionEvent::Plugin(tutti_session::PluginEvent {
                        change: PluginChange::PortsRefused { .. }
                            | PluginChange::Died { .. }
                            | PluginChange::GaveUp { .. },
                        ..
                    })
            )),
            "round {round} reported: {events:?}"
        );
        if cut.is_none() && committed(&events) > 0 {
            cut = Some(round);
        }
        if cut.is_some() {
            if lead.iter().all(|&v| v == 1.0) {
                rendered = Some(round);
                break;
            }
            assert!(
                lead.iter().all(|&v| v == 0.0),
                "round {round}: the successor rendered something other than silence"
            );
        }
    }
    let (cut, rendered) = (
        cut.expect("a commit was sent"),
        rendered.expect("it rendered"),
    );
    assert!(
        rendered <= cut + 1,
        "the plugin rendered at update {rendered}, more than one after the commit's {cut}"
    );
    r.s.close(tutti_fixtures::main_thread());
}

/// **A plugin that narrows its ports gets a node with them, and what it
/// dropped is reported exactly.** The stereo effect announces an instrument
/// layout (no inputs): the two edges into its inputs are `Unwired`, once, and
/// its outputs, still wired to the main output, carry the plugin's tags.
fn a_plugin_that_narrows_its_ports_reports_the_wiring_it_lost() {
    use tutti_session::{ChannelEnds, Owner};
    let mut r = rebound(0);
    assert!(r.renders());

    r.change_ports(2);
    let events = r.until("the narrower node", |s| {
        s.node(&PLUGIN).is_ok_and(|n| n.inputs() == 0)
    });
    let [(key, wires)] = <[_; 1]>::try_from(unwired_of(&events))
        .unwrap_or_else(|v| panic!("one Unwired for the re-inserted key, got {v:?}"));
    assert_eq!(key, PLUGIN);
    let into = |source, input| {
        WireEnds::Channel(ChannelEnds {
            source: Owner::App(source),
            output: 0,
            sink: Owner::App(PLUGIN),
            input,
        })
    };
    assert_eq!(
        wires,
        [
            WireEnds::Main(Owner::App("pair"), Owner::App(PLUGIN)),
            into("a", 0),
            into("b", 1)
        ],
        "exactly the declared wires into the inputs it lost, in key order"
    );
    assert_eq!(r.s.node(&PLUGIN).unwrap().outputs(), 2);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !r.renders() {
        assert!(Instant::now() < deadline, "the new node never rendered");
        let _ = r.s.update();
        thread::yield_now();
    }
    let events = r.s.update();
    assert!(unwired_of(&events).is_empty(), "reported once");
    r.s.close(tutti_fixtures::main_thread());
}

/// **A main bus wire that kept its pairings is not listed beside a channel wire
/// between the same two nodes that lost its edge.** The plugin has an aux output
/// (output 2); `thru` takes its main bus (a `Main` wire) and its aux output on
/// input 0 (a `Channel` wire). Narrowed to the stereo layout, only the aux
/// wire lost its edge, and it alone is listed.
fn a_main_wire_that_kept_its_pairings_is_not_listed_beside_a_channel_wire_that_lost_its_edge() {
    use tutti_graph_node::ForkByClone;
    use tutti_nodes::testing::Through;
    use tutti_session::{ChannelEnds, Mention, NodeDecl, Owner};
    let mut r = rebound_with(1, |d| {
        d.extend([NodeDecl::new(
            "thru",
            ForkByClone(Through::new(ChannelLayout::STEREO)),
        )]);
        d.extend([Mention::new(PLUGIN).connect(Mention::new("thru")).unfaded()]);
        d.extend([Mention::new(PLUGIN)
            .output(2)
            .connect(Mention::new("thru").input(0))
            .unfaded()]);
    });
    r.until("a block", |s| s.node(&PLUGIN).is_ok());

    r.change_ports(0);
    let events = r.until("the narrower node", |s| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 2)
    });
    let [(key, wires)] = <[_; 1]>::try_from(unwired_of(&events))
        .unwrap_or_else(|v| panic!("one Unwired for the re-inserted key, got {v:?}"));
    assert_eq!(key, PLUGIN);
    assert_eq!(
        wires,
        [WireEnds::Channel(ChannelEnds {
            source: Owner::App(PLUGIN),
            output: 2,
            sink: Owner::App("thru"),
            input: 0,
        })],
        "the aux wire alone: the main wire kept every pairing"
    );
    r.s.close(tutti_fixtures::main_thread());
}

/// **A plugin whose new ports are wider than a block serves is refused by
/// name, once, and its node stays.** The stereo plugin announces one bus of 17
/// channels: the session reports [`PluginChange::PortsRefused`] with
/// `TooWide`, the node at the key keeps its two outputs, and nothing is
/// reported again.
fn a_plugin_that_grows_wider_than_a_block_is_refused_by_name() {
    use tutti_session::{PluginChange, PluginEvent, PortsRefusal};
    let mut r = rebound(0);
    probe().reset_activation();
    r.change_ports(4);
    let mut refusals = Vec::new();
    let events = r.until("the refusal", |_| true);
    let mut seen = events;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        refusals.extend(seen.drain(..).filter_map(|event| match event {
            SessionEvent::Plugin(PluginEvent {
                change: PluginChange::PortsRefused { why },
                ..
            }) => Some(why),
            _ => None,
        }));
        if !refusals.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "no refusal was reported");
        seen = r.until("an update", |_| true);
    }
    assert!(
        matches!(
            refusals.as_slice(),
            [PortsRefusal::Ports(
                tutti_plugin_host::RebindError::TooWide(_)
            )]
        ),
        "{refusals:?}"
    );
    assert_eq!(r.s.node(&PLUGIN).unwrap().outputs(), 2, "the node stays");
    for _ in 0..8 {
        let again = r.until("an update", |_| true);
        assert!(
            !again.iter().any(|event| matches!(
                event,
                SessionEvent::Plugin(PluginEvent {
                    change: PluginChange::PortsRefused { .. },
                    ..
                })
            )),
            "reported once"
        );
    }
    r.s.close(tutti_fixtures::main_thread());
}

/// **A node muted before its plugin changes ports is still muted after:** the
/// swap keeps the mode of the key.
fn a_muted_node_stays_muted_through_a_port_change() {
    use tutti_session::{ModeKind, NodeMode, SlotTarget, Target};
    let mut r = rebound(0);
    let node = r.node;
    r.s.set(SlotTarget::<ModeKind>::of(node).to(NodeMode::Muted))
        .expect("a node can be muted");
    r.change_ports(1);
    let _ = r.until("the wider node", |s| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3)
    });
    assert_eq!(
        r.s.get(SlotTarget::<ModeKind>::of(node)).unwrap(),
        NodeMode::Muted
    );
    r.s.close(tutti_fixtures::main_thread());
}

/// **A bypassed node's plugin changes its ports while the bypass lasts:** the
/// parked node answers the restart's recall and the commit's relend, so the
/// wider node is at the key, still bypassed, and holds the Processor (it renders the
/// plugin once un-bypassed).
fn a_bypassed_plugin_node_is_re_inserted_and_takes_its_processor() {
    use tutti_session::{ModeKind, NodeMode, SlotTarget, Target};
    let mut r = rebound(0);
    let node = r.node;
    r.until("a block", |s| s.node(&PLUGIN).is_ok());
    r.s.set(SlotTarget::<ModeKind>::of(node).to(NodeMode::Bypassed))
        .expect("a node can be bypassed");
    let _ = r.s.update();
    for _ in 0..8 {
        let _ = r.channel(0);
    }
    r.change_ports(1);
    r.until_commit_carries_successor(|s| s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3));
    assert_eq!(
        r.s.get(SlotTarget::<ModeKind>::of(node)).unwrap(),
        NodeMode::Bypassed
    );
    // The commit cut the node that held the Processor: the plugin's tags
    // reach the output only through a successor that holds it.
    r.s.set(SlotTarget::<ModeKind>::of(node).to(NodeMode::Active))
        .expect("a node can be un-bypassed");
    r.until_renders_lead();
    r.s.close(tutti_fixtures::main_thread());
}

/// **A port change announced while the graph re-prepares for another rate
/// ends with the new ports, and is never refused.** The sample-rate change is
/// under way when the plugin announces its ports: no refusal is reported, and
/// the node ends with the new ports. (The retry of a swap the graph refuses as
/// busy is not forced here: the re-prepare may resume before the rebuild
/// runs.)
fn a_port_change_during_a_sample_rate_change_ends_with_the_new_ports() {
    use tutti_session::{PluginChange, PluginEvent};
    probe().set(ClapSwitch::PortLayout, 0);
    probe().set(ClapSwitch::RenderMode, 2);
    let (catalog, _dir) = catalog();
    let mut s = Session::builder()
        .max_block(MaxBlock::of(Samples::new(512)))
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("an offline session builds");
    declare(&mut s, &catalog, &id(), Hosting::InProcess);
    let mut out = vec![0.0f32; 512 * 2];
    // The plugin has its Processor in the graph before the re-prepare.
    let _ = s.update();
    s.render(&mut InterleavedMut::new(&mut out, ChannelLayout::STEREO).unwrap());
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    assert_eq!(s.commit(), Committed::Retry, "mid re-prepare");
    probe().set(ClapSwitch::PortLayout, 1);
    probe().set(ClapSwitch::RequestPortsRescan, 0x24);
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while s.node(&PLUGIN).is_ok_and(|n| n.outputs() != 3) {
        assert!(Instant::now() < deadline, "the wider node never came");
        s.render(&mut InterleavedMut::new(&mut out, ChannelLayout::STEREO).unwrap());
        events.extend(s.update());
        thread::yield_now();
    }
    assert!(
        !events.iter().any(|event| matches!(
            event,
            SessionEvent::Plugin(PluginEvent {
                change: PluginChange::PortsRefused { .. },
                ..
            })
        )),
        "a graph that re-prepares is waited for, not refused"
    );
    s.close(tutti_fixtures::main_thread());
}

/// **A node removed while its rebuild is settling leaves nothing behind.** The
/// record, its rebinder and the plugin it keeps alive go with the node: the
/// next updates report nothing about the key, and the plugin is closed.
fn a_node_removed_while_its_rebuild_settles_leaves_nothing_behind() {
    let mut r = rebound(0);
    let node = r.node;
    r.change_ports(1);
    // The first update that stages the wider node ends the wait. The Processor
    // moves to it only at a later update, so it is still the old node's here.
    let _ = r.until("the wider node", |s| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3)
    });
    // The plugin's own restart deactivated it already; what follows is the close.
    probe().thread_reset();
    assert!(!deactivation().observed);
    r.s.remove(node).expect("the node is there");
    let events = r.until("the node to be gone", |s| s.plugin_view(node).is_err());
    assert!(
        !events.iter().any(|event| matches!(
            event,
            SessionEvent::Plugin(tutti_session::PluginEvent { key: n, .. })
                if *n == PLUGIN
        )),
        "nothing is said of a removed node: {events:?}"
    );
    // The removed record waits in the graveyard for the main-thread update.
    // Then nothing keeps the plugin open.
    let _ = r.until("the plugin to close", |s| {
        let _ = s.update_on(tutti_fixtures::main_thread());
        deactivation().observed
    });
    let closed = deactivation();
    assert!(
        closed.observed && closed.is_main,
        "the plugin was closed, on the main thread: no rebinder kept it open: {closed:?}"
    );
    r.s.close(tutti_fixtures::main_thread());
}

/// The file whose appearance, holding a layout number, makes a running served
/// plugin take that layout and ask its host to rescan its ports.
fn port_change_file() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "plugin-in-process-port-change.{}",
        std::process::id()
    ))
}

/// Updates and renders a block at a time until `done` (given the session and the
/// last frame of the block) holds, failing after 30 s. Returns whether an update
/// reported a refused port change.
fn render_until(
    s: &mut Session,
    what: &str,
    done: &mut dyn FnMut(&Session, [f32; 2]) -> bool,
) -> bool {
    use tutti_session::{PluginChange, PluginEvent};
    let mut refused = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        refused |= s.update().iter().any(|event| {
            matches!(
                event,
                SessionEvent::Plugin(PluginEvent {
                    change: PluginChange::PortsRefused { .. },
                    ..
                })
            )
        });
        let mut out = vec![0.0f32; 512 * 2];
        s.render(
            &mut tutti_buffers::InterleavedMut::new(&mut out, tutti_buffers::ChannelLayout::STEREO)
                .unwrap(),
        );
        if done(s, [out[out.len() - 2], out[out.len() - 1]]) {
            return refused;
        }
        assert!(Instant::now() < deadline, "{what} never happened");
        thread::yield_now();
    }
}

/// **A served plugin that grows its ports gets a wider node, at the same key,
/// and renders through it.** The stereo plugin announces a stereo and a mono
/// bus while it runs: the server tells the host, the lifecycle restarts the
/// plugin into a new slab, pipeline and node, the node declares three outputs,
/// nothing is refused, and the tags of its first two outputs still play.
fn a_served_plugin_that_grows_its_ports_gets_a_wider_node() {
    use tutti_session::{Reading, Tracked as _};
    // The server inherits these: it renders each output channel's tag, and
    // changes its ports when the file appears.
    // Removed when the case ends, so the next case probes with none set.
    let mut env = tutti_fixtures::ScopedEnv::new();
    env.set("TUTTI_CLAP_PROBE_RENDER_MODE", "2");
    env.set("TUTTI_CLAP_PROBE_PORT_CHANGE_FILE", port_change_file());
    env.set("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
    let (catalog, _dir) = catalog();
    let mut s = session();
    let loaded = s
        .open_from(
            tutti_fixtures::main_thread(),
            &catalog,
            &id(),
            Hosting::OutOfProcess,
            None,
        )
        .unwrap();
    let mut wires = tutti_session::Declarations::<&'static str, tutti_session::Graph>::default();
    wires.extend((0..2).map(|channel| {
        tutti_session::Mention::new(PLUGIN)
            .output(channel)
            .connect(tutti_session::MainOutput::input(channel))
            .unfaded()
    }));
    s.patch((tutti_session::PluginDecl::new(PLUGIN, loaded), wires))
        .expect("declares");
    let mut refused = false;
    refused |= render_until(&mut s, "the stereo tags", &mut |_, t| t == [1.0, 2.0]);
    assert_eq!(s.node(&PLUGIN).unwrap().outputs(), 2);
    // The map applied before the change is applied, and so is one written
    // after the new node renders: the successor's reading is installed.
    let target = s
        .plugin_view(s.plugin_key(&PLUGIN).expect("declared"))
        .unwrap()
        .midi_map();
    let first = cc_map(1);
    s.set(target.to(first.clone())).unwrap();
    refused |= render_until(
        &mut s,
        "the first map applied",
        &mut |s, _| matches!(s.get(target.reading()), Ok(Reading::Applied(m)) if m == first),
    );
    std::fs::write(port_change_file(), "1").expect("the change is asked");
    refused |= render_until(&mut s, "the wider node", &mut |s, _| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3)
    });
    refused |= render_until(&mut s, "the tags through the new node", &mut |s, t| {
        t == [1.0, 2.0] && s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 3)
    });
    let second = cc_map(2);
    s.set(target.to(second.clone())).unwrap();
    refused |= render_until(
        &mut s,
        "the second map applied",
        &mut |s, _| matches!(s.get(target.reading()), Ok(Reading::Applied(m)) if m == second),
    );
    // Another change, to two mono buses: every layer (slab, pipeline, node)
    // follows the later layout, so the second output plays the second bus's tag.
    std::fs::write(port_change_file(), "3").expect("the change is asked");
    refused |= render_until(&mut s, "the narrower node", &mut |s, _| {
        s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 2)
    });
    refused |= render_until(&mut s, "the tags of two mono buses", &mut |s, t| {
        t == [1.0, 1001.0] && s.node(&PLUGIN).is_ok_and(|n| n.outputs() == 2)
    });
    assert!(!refused, "a change the slab can follow is not refused");
    s.close(tutti_fixtures::main_thread());
}

pub(crate) const CASES: &[(&str, fn())] = tutti_fixtures::cases!["plugin_in_process_main";
a_swap_replaces_an_in_process_nodes_plugin,
a_served_plugin_swapped_over_an_in_process_one_is_reloaded_when_it_dies,
an_in_process_swap_to_other_ports_is_refused,
a_restore_applies_the_saved_state_to_an_in_process_plugin,
a_save_after_a_write_states_it_pending_and_a_restore_replays_it,
a_restore_applies_the_saved_state_to_a_served_plugin,
a_plugin_that_widens_its_ports_is_re_inserted_wider,
a_plugin_that_narrows_its_ports_reports_the_wiring_it_lost,
a_main_wire_that_kept_its_pairings_is_not_listed_beside_a_channel_wire_that_lost_its_edge,
the_predecessor_still_renders_the_plugin_while_the_commit_that_carries_its_successor_is_refused,
the_plugin_moves_to_its_successor_when_a_commit_succeeds,
a_midi_map_reading_follows_the_node_that_renders_until_its_successor_is_installed,
a_midi_map_reading_stays_on_the_old_node_while_the_graph_refuses_the_swap_as_busy,
a_midi_map_reading_stays_on_the_old_node_when_the_graph_fails_the_swap,
the_successor_is_silent_and_unreported_between_the_cut_and_the_hand_over,
a_plugin_that_grows_wider_than_a_block_is_refused_by_name,
a_muted_node_stays_muted_through_a_port_change,
a_bypassed_plugin_node_is_re_inserted_and_takes_its_processor,
a_port_change_during_a_sample_rate_change_ends_with_the_new_ports,
a_node_removed_while_its_rebuild_settles_leaves_nothing_behind,
a_served_plugin_that_grows_its_ports_gets_a_wider_node,
];
