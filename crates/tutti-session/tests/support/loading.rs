//! Loading a plugin file, as a test does where an app runs the load: a catalog
//! probes the file, the load runs on the main thread, and the node is added.
//!
//! The probe is the repo's `plugin-probe`, built beside the test binaries
//! (`cargo build -p tutti-plugin-probe`).

#![allow(dead_code)]

use std::path::PathBuf;
use tutti_plugin::catalog::ResolvedHosting;
use tutti_plugin_db::PluginDb;
use tutti_plugin_db::{Catalog, CatalogConfig, Hosting};
use tutti_plugin_types::MainThreadMarker;
use tutti_plugin_types::{Locator, PluginId, PluginRef};
use tutti_rt::Mutex;
use tutti_session::{AnyPlugin, Key, LoadError, LoadInProcess, LoadOutOfProcess};
use tutti_session::{LoadPlugin as Load, PeerState, PluginInstance, Saved, Session};

/// A plugin to load: its ref, where it runs, and the state it starts from.
#[derive(Clone, Debug)]
pub(crate) struct Spec {
    plugin: PluginRef,
    hosting: Hosting,
    state: Option<PeerState>,
}

impl Spec {
    pub(crate) fn new(plugin: PluginRef) -> Self {
        Self {
            plugin,
            hosting: Hosting::Auto,
            state: None,
        }
    }

    #[must_use]
    pub(crate) fn hosting(mut self, hosting: Hosting) -> Self {
        self.hosting = hosting;
        self
    }

    /// With `state` restored before the plugin is activated (the entry checks
    /// that it is the plugin's own).
    #[must_use]
    pub(crate) fn restoring(mut self, state: PeerState) -> Self {
        self.state = Some(state);
        self
    }
}

/// Probes the plugin file at `path` into `catalog`, waiting for the probe.
///
/// The probe is a process of its own and inherits the environment. A test sets
/// `TUTTI_CLAP_PROBE_*` variables to make the plugin's server fail, render or
/// report in a way the test pins, and the probe must not see them: it would use
/// up a fault meant for the server (the plugin's "once" marker) or report a
/// plugin the test did not mean. So the probe asserts none is set, and a test
/// that sets one [`prime`]s the plugin's file first. Once the probe is done the catalog's
/// writer is joined, so the helper leaves no thread of its own behind.
pub(crate) fn probe(catalog: &mut Catalog, path: &std::path::Path) {
    let set: Vec<_> = std::env::vars_os()
        .filter_map(|(key, _)| key.into_string().ok())
        .filter(|key| key.starts_with("TUTTI_CLAP_PROBE_"))
        .collect();
    assert!(
        set.is_empty(),
        "probe before the plugin's variables are set (`prime`): {set:?}"
    );
    let task = catalog
        .register(path, tutti_fixtures::executor().downgrade())
        .expect("a plugin file");
    let scanned = tutti_fixtures::block_on(task).expect("the executor lives");
    let result = catalog
        .apply(scanned)
        .expect("the output of this catalog's own scan");
    assert!(result.failures().is_empty(), "{:?}", result.failures());
    catalog.save().run().expect("the catalog's table saves");
}

/// A catalog that probed `plugin`'s file, and the id the ref names in it (the
/// file's first plugin when the ref names none).
pub(crate) fn catalog_of(plugin: &PluginRef) -> (Catalog, PluginId, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("a scratch directory");
    let config =
        CatalogConfig::new(dir.path()).probe_locator(Locator::at(tutti_fixtures::plugin_probe()));
    let mut catalog = Catalog::new(PluginDb::new(), config, |_| Ok(()));
    probe(&mut catalog, plugin.path());
    let file = tutti_plugin_db::canonical_path(plugin.path());
    let id = catalog
        .entries()
        .filter(|entry| entry.path == file)
        .filter_map(|entry| entry.id.cloned())
        .find(|id| plugin.id().is_none_or(|wanted| wanted == id))
        .expect("the probed file lists the plugin");
    (catalog, id, dir)
}

/// A catalog that probed the shared plugin's VST3 bundle, served from a
/// `plugin-server`, and the id the bundle names in it.
pub(crate) fn vst3_catalog() -> (Catalog, PluginId, tempfile::TempDir) {
    tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
    let module = tutti_fixtures::vst3_module();
    let bundle = tutti_plugin_types::bundle::bundle_dir_of(
        &module,
        tutti_plugin_types::bundle::ModuleKind::Vst3,
    )
    .expect("a .vst3 bundle around the module");
    catalog_of(&PluginRef::file(bundle.to_path_buf()))
}

/// An offline session builder with stereo outputs at the default rate and
/// block dates in frames: what a test of the shared VST3 plugin adds its own
/// options to.
pub(crate) fn offline_stereo() -> tutti_session::SessionBuilder {
    Session::builder()
        .outputs_floor(tutti_buffers::ChannelLayout::STEREO)
        .sample_rate(tutti_units::SampleRate::DEFAULT)
        .block_dates(tutti_session::BlockDates::Frames)
}

/// The CLAP id of the plugin `plugin` names: the text a test compares with the
/// reference plugin's constants.
///
/// # Panics
///
/// When the ref names no plugin, or one of another format.
pub(crate) fn clap_id(plugin: &PluginRef) -> &str {
    match plugin.id() {
        Some(PluginId::Clap(id)) => id,
        other => panic!("a CLAP plugin: {other:?}"),
    }
}

/// A plugin loaded and in a node, in one call.
pub(crate) trait LoadPlugin {
    /// Loads `spec` and adds its node.
    ///
    /// # Errors
    ///
    /// Why the load failed.
    fn load_plugin_blocking(
        &mut self,
        main: MainThreadMarker,
        spec: Spec,
    ) -> Result<Key<AnyPlugin>, LoadError> {
        self.load_plugin_handle(main, spec).map(|(_, node)| node)
    }

    /// As [`load_plugin_blocking`](Self::load_plugin_blocking), with the handle
    /// the node was made from.
    ///
    /// # Errors
    ///
    /// Why the load failed.
    fn load_plugin_handle(
        &mut self,
        main: MainThreadMarker,
        spec: Spec,
    ) -> Result<(PluginInstance, Key<AnyPlugin>), LoadError>;
}

/// A catalog `load_plugin_blocking` loads from: probed once per process, for the
/// file and the id a ref names.
struct Primed {
    file: PathBuf,
    id: Option<PluginId>,
    catalog: Catalog,
    plugin_id: PluginId,
    _dir: tempfile::TempDir,
}

static PRIMED: Mutex<Vec<Primed>> = Mutex::new(Vec::new());

/// Probes `plugin`'s file for the loads of this process. A test that sets a
/// `TUTTI_CLAP_PROBE_*` variable calls it first, before the variable.
pub(crate) fn prime(plugin: &PluginRef) {
    let mut primed = PRIMED.lock();
    let file = tutti_plugin_db::canonical_path(plugin.path());
    let id = plugin.id().cloned();
    if !primed.iter().any(|p| p.file == file && p.id == id) {
        let (catalog, plugin_id, dir) = catalog_of(plugin);
        primed.push(Primed {
            file,
            id,
            catalog,
            plugin_id,
            _dir: dir,
        });
    }
}

impl<C: tutti_session::Clock<Float = f32>> LoadPlugin for Session<&'static str, C> {
    fn load_plugin_handle(
        &mut self,
        main: MainThreadMarker,
        spec: Spec,
    ) -> Result<(PluginInstance, Key<AnyPlugin>), LoadError> {
        let opened = self.open_plugin(main, spec)?;
        let handle = opened.instance();
        let node = declare_fresh(self, opened);
        Ok((handle, node))
    }
}

/// Declares `loaded` under a key no other call of this process used, and
/// returns its node's key. The patch is the session's whole declared set, so
/// a node an earlier patch declared (an earlier call's plugin included) is
/// removed: a test that needs two declared nodes declares both in one patch.
fn declare_fresh<C: tutti_session::Clock<Float = f32>>(
    session: &mut Session<&'static str, C>,
    loaded: tutti_session::LoadedPlugin,
) -> Key<AnyPlugin> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let key: &'static str = Box::leak(format!("plugin-{n}").into_boxed_str());
    session
        .patch(tutti_session::PluginDecl::new(key, loaded))
        .expect("a plugin just loaded is declared");
    session.plugin_key(&key).expect("the plugin was declared")
}

/// A plugin loaded as a test does where an app declares it: in no node, for
/// a `PluginDecl` to take.
pub(crate) trait OpenPlugin {
    /// Loads `spec` and leaves it for the caller to declare.
    ///
    /// # Errors
    ///
    /// Why the load failed.
    fn open_plugin(
        &self,
        main: MainThreadMarker,
        spec: Spec,
    ) -> Result<tutti_session::LoadedPlugin, LoadError>;
}

impl<K: tutti_session::AppKey, C: tutti_session::Clock<Float = f32>> OpenPlugin for Session<K, C> {
    fn open_plugin(
        &self,
        main: MainThreadMarker,
        spec: Spec,
    ) -> Result<tutti_session::LoadedPlugin, LoadError> {
        prime(&spec.plugin);
        let primed = PRIMED.lock();
        let file = tutti_plugin_db::canonical_path(spec.plugin.path());
        let id = spec.plugin.id().cloned();
        let found = primed
            .iter()
            .find(|p| p.file == file && p.id == id)
            .expect("primed above");
        self.open_from(
            main,
            &found.catalog,
            &found.plugin_id,
            spec.hosting,
            spec.state,
        )
    }
}

/// A plugin of a test's own catalog, loaded, declared under an app key and in a
/// node.
pub(crate) trait LoadFromKeyed<K> {
    /// Loads `id` (hosted as `hosting`), declares it under `key` and returns the
    /// key of its node.
    ///
    /// # Errors
    ///
    /// Why the load failed.
    fn load_from_keyed(
        &mut self,
        main: MainThreadMarker,
        catalog: &Catalog,
        id: &PluginId,
        hosting: Hosting,
        key: K,
    ) -> Result<(PluginInstance, Key<AnyPlugin>), LoadError>;
}

impl<K: tutti_session::AppKey, C: tutti_session::Clock<Float = f32>> LoadFromKeyed<K>
    for Session<K, C>
{
    fn load_from_keyed(
        &mut self,
        main: MainThreadMarker,
        catalog: &Catalog,
        id: &PluginId,
        hosting: Hosting,
        key: K,
    ) -> Result<(PluginInstance, Key<AnyPlugin>), LoadError> {
        let opened = self.open_from(main, catalog, id, hosting, None)?;
        let instance = opened.instance();
        self.patch(tutti_session::PluginDecl::new(key.clone(), opened))
            .expect("a plugin just loaded is declared");
        let node = self.plugin_key(&key).expect("the plugin was declared");
        Ok((instance, node))
    }
}

/// What a test does with a plugin of its own catalog: `id` in `catalog`, loaded
/// and in a node.
pub(crate) trait LoadFrom {
    /// Loads `id` (hosted as `hosting`, from `state` when given) and adds its
    /// node.
    ///
    /// # Errors
    ///
    /// Why the load failed.
    fn load_from(
        &mut self,
        main: MainThreadMarker,
        catalog: &Catalog,
        id: &PluginId,
        hosting: Hosting,
        state: Option<PeerState>,
    ) -> Result<(PluginInstance, Key<AnyPlugin>), LoadError>;
}

impl<C: tutti_session::Clock<Float = f32>> LoadFrom for Session<&'static str, C> {
    fn load_from(
        &mut self,
        main: MainThreadMarker,
        catalog: &Catalog,
        id: &PluginId,
        hosting: Hosting,
        state: Option<PeerState>,
    ) -> Result<(PluginInstance, Key<AnyPlugin>), LoadError> {
        let opened = self.open_from(main, catalog, id, hosting, state)?;
        let handle = opened.instance();
        let node = declare_fresh(self, opened);
        Ok((handle, node))
    }
}

/// A plugin of a test's own catalog, loaded and in no node.
pub(crate) trait OpenFrom {
    /// Loads `id` (hosted as `hosting`, from `state` when given), and leaves it
    /// for the caller to put in a node.
    ///
    /// # Errors
    ///
    /// Why the load failed.
    fn open_from(
        &self,
        main: MainThreadMarker,
        catalog: &Catalog,
        id: &PluginId,
        hosting: Hosting,
        state: Option<PeerState>,
    ) -> Result<tutti_session::LoadedPlugin, LoadError>;
}

impl<K: tutti_session::AppKey, C: tutti_session::Clock<Float = f32>> OpenFrom for Session<K, C> {
    fn open_from(
        &self,
        main: MainThreadMarker,
        catalog: &Catalog,
        id: &PluginId,
        hosting: Hosting,
        state: Option<PeerState>,
    ) -> Result<tutti_session::LoadedPlugin, LoadError> {
        let load = match hosting {
            Hosting::Auto => self.load_plugin(id, catalog),
            Hosting::InProcess => self.load_plugin_as(id, catalog, ResolvedHosting::InProcess),
            Hosting::OutOfProcess => {
                self.load_plugin_as(id, catalog, ResolvedHosting::OutOfProcess)
            }
        };
        match load? {
            Load::InProcess(mut load) => {
                if let Some(state) = state {
                    load.initial_state(Saved::new(state))
                        .expect("a state of the plugin");
                }
                load.run(main)
            }
            Load::OutOfProcess(mut load) => {
                if let Some(state) = state {
                    load.initial_state(Saved::new(state))
                        .expect("a state of the plugin");
                }
                load.block()
            }
        }
    }
}

/// A load of a known hosting, for a test that pins it: the load is built and
/// its variant taken.
pub(crate) trait Hosted {
    /// `id` loaded out of process.
    ///
    /// # Panics
    ///
    /// When the load fails to build or resolves in process.
    fn load_out_of_process(&self, id: &PluginId, catalog: &Catalog) -> LoadOutOfProcess;

    /// `id` loaded in process.
    ///
    /// # Panics
    ///
    /// When the load fails to build or does not resolve in process.
    fn load_in_process(&self, id: &PluginId, catalog: &Catalog) -> LoadInProcess;
}

impl<K: tutti_session::AppKey, C: tutti_session::Clock<Float = f32>> Hosted for Session<K, C> {
    fn load_out_of_process(&self, id: &PluginId, catalog: &Catalog) -> LoadOutOfProcess {
        match self.load_plugin_as(id, catalog, ResolvedHosting::OutOfProcess) {
            Ok(Load::OutOfProcess(load)) => load,
            other => panic!("an out-of-process load: {other:?}"),
        }
    }

    fn load_in_process(&self, id: &PluginId, catalog: &Catalog) -> LoadInProcess {
        match self.load_plugin_as(id, catalog, ResolvedHosting::InProcess) {
            Ok(Load::InProcess(load)) => load,
            other => panic!("an in-process load: {other:?}"),
        }
    }
}

/// An out-of-process load run to its node on the calling thread: the test's
/// wait on the future.
pub(crate) trait Block {
    /// Awaits the load.
    ///
    /// # Errors
    ///
    /// Why the load failed.
    fn block(self) -> Result<tutti_session::LoadedPlugin, LoadError>;
}

impl Block for LoadOutOfProcess {
    fn block(self) -> Result<tutti_session::LoadedPlugin, LoadError> {
        tutti_fixtures::block_on(self)
    }
}

/// A plugin's state or preset call awaited as a test does, on the calling
/// thread. A plugin in this process answers at the main thread's tick: a test on
/// the process's main thread (`tests/main_thread`) is answered at once, and one
/// on a thread the harness spawned ticks the session first
/// ([`Session::update_on`]).
pub(crate) trait Perform {
    /// What the call yields.
    type Output;

    /// Awaits the call.
    fn perform(self) -> Self::Output;
}

impl Perform for tutti_session::SaveState {
    type Output = Result<PeerState, tutti_session::PeerError<tutti_plugin_types::StateError>>;

    fn perform(self) -> Self::Output {
        tutti_fixtures::block_on(self).map(Saved::into_state)
    }
}

impl Perform for tutti_session::RestoreState {
    type Output = Result<(), tutti_session::PeerError<tutti_plugin_types::StateError>>;

    fn perform(self) -> Self::Output {
        tutti_fixtures::block_on(self)
    }
}

impl Perform for tutti_session::LoadPreset {
    type Output = Result<(), tutti_session::PeerError<tutti_plugin_types::PresetError>>;

    fn perform(self) -> Self::Output {
        tutti_fixtures::block_on(self)
    }
}

/// Polls `call` once: its output when it answered, `None` when it is still
/// waiting. A plugin in this process asked on the process's main thread has
/// answered at once.
pub(crate) fn now_or_never<F: std::future::IntoFuture>(call: F) -> Option<F::Output> {
    let mut call = std::pin::pin!(call.into_future());
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match call.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(output) => Some(output),
        std::task::Poll::Pending => None,
    }
}

/// A plugin loaded, declared under an app key, and in a node: what a test does
/// to name a plugin to the calls that take a key.
pub(crate) trait LoadKeyed<K> {
    /// Loads `spec`, declares it under `key` and returns the key of its node.
    ///
    /// # Errors
    ///
    /// Why the load failed.
    fn load_plugin_keyed(
        &mut self,
        main: MainThreadMarker,
        spec: Spec,
        key: K,
    ) -> Result<(PluginInstance, Key<AnyPlugin>), LoadError>;
}

impl<K: tutti_session::AppKey, C: tutti_session::Clock<Float = f32>> LoadKeyed<K>
    for Session<K, C>
{
    fn load_plugin_keyed(
        &mut self,
        main: MainThreadMarker,
        spec: Spec,
        key: K,
    ) -> Result<(PluginInstance, Key<AnyPlugin>), LoadError> {
        let opened = self.open_plugin(main, spec)?;
        let instance = opened.instance();
        self.patch(tutti_session::PluginDecl::new(key.clone(), opened))
            .expect("a plugin just loaded is declared");
        let node = self.plugin_key(&key).expect("the plugin was declared");
        Ok((instance, node))
    }
}
