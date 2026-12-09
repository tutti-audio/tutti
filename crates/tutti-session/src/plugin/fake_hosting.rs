//! A hosted plugin's record over a fake plugin (no `plugin-server`): the plugin
//! is a [`FakePlugin`](tutti_plugin_types::fake::FakePlugin) loaded in process
//! through `load_client`, its handle put in the record of a node the test
//! added, as the session's own load does with a loaded plugin.

use tutti_graph_node::{Node, NodeKey};
use tutti_node_contract::Direct;
use tutti_plugin_db::Loadable;
use tutti_plugin_host::{NodeControls, PluginControls, PluginHandle};
use tutti_plugin_ipc::AudioConfig;
use tutti_plugin_types::PluginTail;
use tutti_plugin_types::fake::FakeLoaded;
use tutti_units::{SampleRate, Samples};

use std::sync::Arc;

use super::opened::Standing;
use crate::plugin::{Hosted, HostedPlugin, NodeLink, Origin, Outgoing, Reloadable};
use crate::{AnyPlugin, Clock, Key, Session};
use tutti_plugin_types::PluginRef;

mod editor;
mod losses;
mod plugin_health;
mod plugin_link;
mod plugin_midi_map;
mod plugin_params;
mod plugin_state;
mod plugin_track_info;

/// The link a node over `handle`'s plugin holds, and the standing it reads, which
/// a test keeps to read what the link did.
pub(super) fn linked_standing(handle: &PluginHandle) -> (NodeLink, Arc<Standing>) {
    let standing = Arc::new(Standing::new(false, handle.clone()));
    (NodeLink::of(Arc::clone(&standing)), standing)
}

/// The arm of a plugin served from a plugin server, over `controls`, with the way
/// back a plugin loaded by file has before any recovery is configured.
pub(super) fn served(controls: PluginControls, plugin: &PluginRef) -> Hosted {
    Hosted::served(
        controls,
        Reloadable {
            origin: Origin {
                config: AudioConfig::default(),
                loadable: Loadable::uncatalogued(plugin.clone()),
            },
            recovery: None,
        },
    )
}

/// The record of `plugin`, loaded as `handle` and hosted as `hosting`, as a hosted
/// node holds it, counting through `node`. The plugin was told the render mode when
/// it was loaded: the phase that tells it asks its main thread, which is not the
/// test's thread.
fn record(
    handle: PluginHandle,
    plugin: PluginRef,
    node: NodeControls,
    hosting: Hosted,
) -> HostedPlugin {
    let (link, _) = linked_standing(&handle);
    let mut record = HostedPlugin::new(handle, plugin, node, hosting, link);
    record.told = true;
    record
}

/// The controls a node counts through, new.
pub(super) fn new_controls() -> PluginControls {
    let (controls, _) =
        PluginControls::new(Samples::new(0), PluginTail::default(), SampleRate::SR_48K);
    controls
}

/// [`record`] hosted in process, and the controls the node counts through.
fn record_of(handle: PluginHandle, plugin: PluginRef) -> (HostedPlugin, PluginControls) {
    let controls = new_controls();
    let record = record(handle, plugin, (*controls).clone(), Hosted::InProcess);
    (record, controls)
}

/// `record` hosted at `node`, which a test added to the graph and which hosts
/// nothing yet.
fn insert<K: crate::AppKey, C: Clock<Float = f32>>(
    session: &mut Session<K, C>,
    node: NodeKey,
    record: HostedPlugin,
) -> Key<AnyPlugin> {
    let previous = session.graph.plugins.insert(node, record);
    assert!(previous.is_none(), "{node:?} hosts one plugin");
    session.graph.provide_plugin(node);
    session.graph.write_own_bypass(node);
    Key::new(node)
}

/// `handle` (the plugin `plugin`) hosted at `node`, which a test added to the
/// graph and which hosts nothing yet.
pub(super) fn host<K: crate::AppKey, C: Clock<Float = f32>>(
    session: &mut Session<K, C>,
    node: impl Into<NodeKey>,
    handle: PluginHandle,
    plugin: PluginRef,
) -> Key<AnyPlugin> {
    insert(session, node.into(), record_of(handle, plugin).0)
}

/// [`host`] for a plugin served from a plugin server: its record drops where it
/// is retired.
pub(super) fn host_served<K: crate::AppKey, C: Clock<Float = f32>>(
    session: &mut Session<K, C>,
    node: impl Into<NodeKey>,
    handle: PluginHandle,
    plugin: PluginRef,
) -> Key<AnyPlugin> {
    host_served_over(session, node, handle, plugin, new_controls())
}

/// [`host_served`] over `controls`, which a test drives the counts of.
pub(super) fn host_served_over<K: crate::AppKey, C: Clock<Float = f32>>(
    session: &mut Session<K, C>,
    node: impl Into<NodeKey>,
    handle: PluginHandle,
    plugin: PluginRef,
    controls: PluginControls,
) -> Key<AnyPlugin> {
    let hosting = served(controls.clone(), &plugin);
    insert(
        session,
        node.into(),
        record(handle, plugin, (*controls).clone(), hosting),
    )
}

/// Replaces the plugin of `record` with `handle`, served over `controls`: a swap
/// to a plugin server's.
pub(super) fn replace_served(
    record: &mut HostedPlugin,
    handle: PluginHandle,
    controls: PluginControls,
    plugin: PluginRef,
) -> Outgoing {
    let hosting = served(controls.clone(), &plugin);
    record.replace(handle, (*controls).clone(), plugin, hosting)
}

/// One update's events, still subject to graph keys: a fake plugin is hosted at
/// a node no key names, and `Session::update` leaves such a node's events out.
/// The main thread's work runs after the phases, as the tick that follows an
/// update does.
pub(super) fn update_raw<K: crate::AppKey, C: Clock<Float = f32>>(
    session: &mut Session<K, C>,
    main: Option<tutti_platform::MainThreadMarker>,
) -> Vec<crate::SessionEvent<tutti_graph_node::NodeKey>> {
    let mut cx = crate::PhaseCx::at(tutti_platform::Instant::now());
    cx.main = main;
    let mut out = Vec::new();
    for &phase in crate::PHASES {
        session.run_phase_raw(phase, cx, &mut out);
    }
    session
        .plugins
        .run_main_work(Some(tutti_fixtures::main_thread()));
    out
}

/// Waits until the session has no plugin task in flight ([`Session::plugin_tasks`]),
/// running the session's main-thread work meanwhile: the ends the tasks sent are
/// in the inbox for the next update. The guard only bounds a hang.
pub(super) fn await_tasks<K: crate::AppKey, C: Clock<Float = f32>>(session: &Session<K, C>) {
    tutti_fixtures::wait_until(
        "the plugin tasks to end",
        tutti_fixtures::HANG_GUARD,
        || {
            session
                .plugins
                .run_main_work(Some(tutti_fixtures::main_thread()));
            session.plugin_tasks() == 0
        },
    );
}

/// The handle over `loaded`, a fake plugin loaded in process through
/// `load_client` at the session's rate, and the node over it, which renders
/// the blocks that apply the host's writes: a call off the main thread is
/// answered when the session's main-thread work runs (`update_raw` with a main
/// thread), and a write reaches the plugin in a block of the node.
pub(super) fn load_fake_node<K: crate::AppKey, C: Clock<Float = f32>>(
    s: &Session<K, C>,
    loaded: &FakeLoaded,
) -> (PluginHandle, Direct<dyn Node>) {
    let (client, handle) = tutti_plugin_host::load_client::<FakeLoaded, f32>(
        tutti_fixtures::main_thread(),
        &s.plugins.work,
        tutti_plugin_types::InProcess::origin(loaded),
        SampleRate::SR_48K,
    )
    .unwrap_or_else(|e| panic!("in-process load of the fake: {e:?}"));
    let node: Box<dyn Node> = Box::new(client.bind(tutti_fixtures::tempo()));
    (handle, Direct::boxed(node, SampleRate::SR_48K, 64))
}

/// [`load_fake_node`] without the node: no test with this handle renders.
pub(super) fn load_fake<K: crate::AppKey, C: Clock<Float = f32>>(
    s: &Session<K, C>,
    loaded: &FakeLoaded,
) -> PluginHandle {
    load_fake_node(s, loaded).0
}

/// Loses the plugin: a latency query that panics, which the plugin's restart
/// reaches over blocks of its node and ticks of the main thread.
pub(super) fn lose(
    handle: &PluginHandle,
    plugin: &tutti_plugin_types::fake::FakePlugin,
    unit: &mut Direct<dyn Node>,
) {
    plugin.panic_in_latency(true);
    assert!(tutti_plugin_types::Request::LatencyChanged.raise(plugin.request_flags()));
    for _ in 0..8 {
        unit.block();
        handle.editor_idle(tutti_fixtures::main_thread());
        if handle.is_crashed() {
            return;
        }
    }
    panic!("the plugin was not lost: {:?}", handle.status());
}

/// A served plugin over the mock `plugin-server` of `tutti_plugin::testing`
/// (no subprocess): the handle a hosted record holds, and what the server was
/// sent. The server's threads live as long as this does.
pub(super) struct Served {
    pub(super) handle: PluginHandle,
    knobs: tutti_plugin::testing::Knobs,
    /// What the server was sent, on the audio path and as holds read it.
    records: [tutti_plugin::testing::Record; 2],
    _ipc: tutti_plugin_ipc::Ipc,
    _threads: tutti_plugin::testing::Threads,
}

impl Served {
    /// A served plugin that answers like the mock's default rig.
    pub(super) fn new() -> Self {
        Self::over(tutti_plugin::testing::rig())
    }

    /// The served plugin of `rig`, not activated.
    pub(super) fn over(rig: tutti_plugin::testing::Rig) -> Self {
        let knobs = rig.knobs.clone();
        let seen = rig.seen.clone();
        let (ipc, record, threads) = tutti_plugin::testing::served(rig);
        Self {
            handle: tutti_plugin::testing::served_handle(&ipc),
            knobs,
            records: [record, seen],
            _ipc: ipc,
            _threads: threads,
        }
    }

    /// How many writes of `id` the server was sent, in a block or a flush,
    /// after a save that flushes the writes no block has carried.
    pub(super) fn writes_received(&self, id: tutti_units::ParamId) -> usize {
        tutti_fixtures::block_on(
            self.handle
                .save_state(tutti_plugin_types::StateUse::Project),
        )
        .expect("the served plugin answers")
        .expect("the served plugin saves");
        let [record, seen] = &self.records;
        tutti_plugin::testing::writes_received(&[record, seen], id)
    }

    /// The parameter the link's state is probed with: a write of it is
    /// unanswered while the host's table of the plugin's parameters is read again.
    fn probe() -> tutti_units::ParamId {
        tutti_units::ParamId::new(tutti_plugin::testing::PARAMS[1])
    }

    /// The link stops delivering: the server says its parameters changed and does
    /// not answer for the list, so a write of the plugin's parameters is
    /// unanswered until it does.
    pub(super) fn drop_link(&self) {
        self.knobs
            .answering_list
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.knobs.announce_titles();
        tutti_fixtures::wait_until(
            "the host's table of the parameters is read again",
            tutti_fixtures::HANG_GUARD,
            || {
                matches!(
                    self.handle
                        .send_parameter(Self::probe(), tutti_units::Normalized::of(0.5)),
                    Err(tutti_plugin_types::ParamWriteError::Unanswered(_))
                )
            },
        );
    }

    /// The plugin drops parameter `id` in a rescan: the server lists the rest and
    /// announces the change, and a write of `id` is refused by name once the
    /// host's table of the plugin's parameters is read again.
    pub(super) fn drop_parameter(&self, id: tutti_units::ParamId) {
        self.knobs.listed.lock().retain(|info| info.id() != id);
        self.knobs.announce_titles();
        tutti_fixtures::wait_until(
            "the host's table no longer holds the parameter",
            tutti_fixtures::HANG_GUARD,
            || {
                matches!(
                    self.handle
                        .send_parameter(id, tutti_units::Normalized::of(0.5)),
                    Err(tutti_plugin_types::ParamWriteError::Undeclared(_))
                )
            },
        );
    }

    /// The link delivers again: the server answers for the list.
    pub(super) fn restore_link(&self) {
        self.knobs
            .answering_list
            .store(true, std::sync::atomic::Ordering::SeqCst);
        tutti_fixtures::wait_until(
            "the host has its table of the parameters again",
            tutti_fixtures::HANG_GUARD,
            || {
                self.handle
                    .send_parameter(Self::probe(), tutti_units::Normalized::of(0.5))
                    .is_ok()
            },
        );
    }
}
