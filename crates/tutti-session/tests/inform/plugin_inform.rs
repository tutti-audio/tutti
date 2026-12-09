//! A plugin's edit controller is told every value the plugin runs with, once:
//! a host write by the write's own path, a value the graph drives (a modulation
//! lane) by the block that carried it. The same cases in both hostings with the
//! same figures, except one a served controller cannot fail (its doc says why).
//! The shared test plugin's VST3, whose controller records each
//! `setParamNormalized` of its `helper` parameter in the transcript its state
//! carries, is the witness: it records no other parameter's.
//!
//! **Build `plugin-server` and `plugin-probe` first**
//! (`cargo build -p tutti-plugin-server -p tutti-plugin-probe`).

use crate::loading::{OpenFrom as _, Perform as _, catalog_of};
use tutti_buffers::{ChannelLayout, InterleavedMut, MaxBlock};
use tutti_graph_node::NodeKey;
use tutti_modulation::Macro;
use tutti_plugin_db::{Catalog, Hosting};
use tutti_plugin_types::{PluginId, PluginRef};
use tutti_session::{
    Declarations, Graph, MainOutput, Mention, ModulatorDecl, PluginDecl, RangeDecl, Session,
    Target as _, Wires,
};
use tutti_shared_plugin::transcript::{Kind, Transcript, find_blob};
use tutti_units::LineRange;
use tutti_units::{Bipolar, Normalized, ParamId, Samples};

/// The shared plugin's `helper` parameter, which a host may write and which the
/// plugin's controller records.
const HELPER: ParamId = ParamId::new(7);

const BLOCK: usize = 512;

/// Every case, by name: the runner of each binary names them once. A case under
/// `in_process` runs in that hosting alone.
macro_rules! cases {
    ($run:ident) => {
        $run! {
            both: [
                a_graph_driven_value_reaches_the_controller,
                a_host_write_is_told_once_with_the_device_rendering,
                a_host_write_reaches_the_controller_with_no_block_running,
            ],
            in_process: [
                a_preset_load_between_automated_blocks_leaves_the_automations_value,
            ],
        }
    };
}
pub(crate) use cases;

/// A session hosting the shared plugin's VST3 at one node.
struct Rig {
    session: Session,
    node: NodeKey,
    _dir: tempfile::TempDir,
}

/// A session, and the catalog the shared plugin's VST3 loads from.
fn session_and_catalog(hosting: Hosting) -> (Session, Catalog, PluginId, tempfile::TempDir) {
    if hosting == Hosting::OutOfProcess {
        tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
    }
    let module = tutti_fixtures::vst3_module();
    let bundle = tutti_plugin_types::bundle::bundle_dir_of(
        &module,
        tutti_plugin_types::bundle::ModuleKind::Vst3,
    )
    .expect("a .vst3 bundle around the module");
    let (catalog, id, dir) = catalog_of(&PluginRef::file(bundle.to_path_buf()));
    let session = Session::builder()
        .max_block(MaxBlock::of(Samples::new(BLOCK)))
        .build()
        .expect("an offline session builds");
    (session, catalog, id, dir)
}

impl Rig {
    /// The plugin declared as the node `fx`, wired to the outputs by hand.
    fn new(hosting: Hosting) -> Self {
        let (mut session, catalog, id, dir) = session_and_catalog(hosting);
        let loaded = session
            .open_from(tutti_fixtures::main_thread(), &catalog, &id, hosting, None)
            .expect("the shared plugin loads");
        session
            .patch((
                PluginDecl::new("fx", loaded),
                Mention::new("fx").connect(MainOutput),
            ))
            .unwrap();
        let key = session.plugin_key(&"fx").expect("the plugin is declared");
        Self {
            session,
            node: key.erase(),
            _dir: dir,
        }
    }

    /// The plugin declared as the node `fx` on the outputs, with a lane that
    /// holds the helper `depth` above where the plugin has it.
    fn declared_driven_by(hosting: Hosting, depth: f64) -> Self {
        let (mut session, catalog, id, dir) = session_and_catalog(hosting);
        let loaded = session
            .open_from(tutti_fixtures::main_thread(), &catalog, &id, hosting, None)
            .expect("the shared plugin loads");
        let fx = PluginDecl::new("fx", loaded);
        let helper = fx.param(HELPER);
        let source = ModulatorDecl::macro_("source", Macro(1.0));
        let mut d = Declarations::<&'static str, Graph>::default();
        d.extend([RangeDecl::new(
            helper.clone(),
            LineRange::new(Normalized::of(0.0), Normalized::of(1.0)).unwrap(),
        )]);
        d.extend([source.modulate(helper, Bipolar::of(depth))]);
        d.extend([source]);
        d.extend([Mention::new("fx").connect(MainOutput).unfaded()]);
        d.extend([fx]);
        session.patch(d).unwrap();
        let key = session.plugin_key(&"fx").expect("the plugin is declared");
        Self {
            session,
            node: key.erase(),
            _dir: dir,
        }
    }

    /// One tick of the session, and a block through the graph when `render`.
    fn step(&mut self, render: bool) {
        if render {
            let mut block = vec![0.0f32; BLOCK * 2];
            self.session
                .render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
        }
        let _ = self.session.update_on(tutti_fixtures::main_thread());
    }

    /// The host writes `value` to the helper, as an app does: through the key's param target.
    fn write(&mut self, value: f64) {
        let key = self.session.plugin_key(&"fx").expect("declared");
        self.session
            .set(key.param(HELPER).to(Normalized::of(value)))
            .expect("the helper is declared");
    }

    /// Every value the plugin's controller was given for the helper, in order,
    /// read from the state the plugin saves.
    fn heard(&self) -> Vec<f64> {
        let state = self
            .session
            .save_state(&"fx", tutti_plugin_types::StateUse::Project)
            .expect("hosted")
            .perform()
            .expect("the plugin saves");
        Transcript::parse(&find_blob(state.bytes()))
            .events
            .iter()
            .filter(|e| e.kind == Kind::HostValue && e.id == HELPER.get())
            .map(|e| e.value)
            .collect()
    }

    /// Ticks (with a block each when `render`) until what the controller has
    /// heard satisfies `done`, for at most the hang guard.
    fn until_heard(&mut self, render: bool, what: &str, done: impl Fn(&[f64]) -> bool) {
        tutti_fixtures::wait_until(what, tutti_fixtures::HANG_GUARD, || {
            self.step(render);
            done(&self.heard())
        });
    }
}

/// **A value the graph drives reaches the controller.** A lane holds the helper
/// 0.25 above where the plugin has it, and blocks run: the plugin's controller
/// is told 0.25, with no host write made.
pub(crate) fn a_graph_driven_value_reaches_the_controller(hosting: Hosting) {
    let mut rig = Rig::declared_driven_by(hosting, 0.25);
    assert!(rig.heard().is_empty(), "nothing is told before the lane");
    rig.until_heard(true, "the lane's value to reach the controller", |heard| {
        heard.last() == Some(&0.25)
    });
}

/// **A host write is told once, with the device rendering**: one write, blocks
/// running before and after the controller hears it, and the controller is
/// given the value once, not once by the write and again by the block that
/// carried it.
pub(crate) fn a_host_write_is_told_once_with_the_device_rendering(hosting: Hosting) {
    let mut rig = Rig::new(hosting);
    rig.step(true);
    rig.write(0.625);
    rig.until_heard(true, "the write to reach the controller", |heard| {
        heard.contains(&0.625)
    });
    for _ in 0..8 {
        rig.step(true);
    }
    let told = rig.heard().iter().filter(|&&v| v == 0.625).count();
    assert_eq!(told, 1, "told once");
}

/// **A host write reaches the controller with no block running**: the plugin is
/// loaded and active, no block is ever rendered (the device is stopped), and
/// the session's ticks alone bring the write to the controller.
pub(crate) fn a_host_write_reaches_the_controller_with_no_block_running(hosting: Hosting) {
    let mut rig = Rig::new(hosting);
    // The main thread has ticked once: a write made before the first tick
    // waits for a read, a save or a tick.
    rig.step(false);
    rig.write(0.375);
    rig.until_heard(false, "the write to reach the controller", |heard| {
        heard.last() == Some(&0.375)
    });
}

/// **A preset load between two automated blocks leaves the automation's value
/// the controller's**: a lane holds the helper at 0.25 and the controller shows
/// it; a host write made just before the load is stale once the preset replaced
/// the values it was written against, so it reaches the controller never, and
/// the controller ends where the lane holds the plugin.
///
/// In process only: a served controller is told on the server's tick, which
/// the case's blocks finish before, so a stale write could not fail it there.
/// The served guard is pinned in `tutti-plugin-ipc`'s
/// `a_write_made_before_a_load_is_not_carried_after_it`.
pub(crate) fn a_preset_load_between_automated_blocks_leaves_the_automations_value(
    hosting: Hosting,
) {
    let mut rig = Rig::declared_driven_by(hosting, 0.25);
    rig.until_heard(true, "the lane's value to reach the controller", |heard| {
        heard.last() == Some(&0.25)
    });
    // A write to the plugin itself, not to the key's knob: through the knob the lane would
    // add its offset to the written value, and the write would no longer be one the preset
    // makes stale.
    rig.session
        .plugin_view(rig.node)
        .expect("hosted")
        .handle()
        .send_parameter(HELPER, Normalized::of(0.875))
        .expect("the helper is declared");
    let main = tutti_fixtures::main_thread();
    let preset = rig
        .session
        .plugin_view(rig.node)
        .expect("hosted")
        .presets(main)
        .iter()
        .nth(1)
        .expect("the plugin lists programs");
    rig.session
        .load_preset(&"fx", &preset)
        .expect("a preset of the node's own plugin")
        .perform()
        .expect("the plugin takes it");
    for _ in 0..16 {
        rig.step(true);
    }
    let heard = rig.heard();
    assert!(
        !heard.contains(&0.875),
        "the stale write reached the controller: {heard:?}"
    );
    assert_eq!(heard.last(), Some(&0.25), "the automation's value stands");
}
