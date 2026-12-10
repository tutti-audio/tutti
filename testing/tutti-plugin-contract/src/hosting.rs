//! Where a case's plugin runs: the contract's hosting is a value of the run.
//!
//! [`InProcessRun`] loads the plugin into the test's process through the
//! format's own host. [`OutOfProcessRun`] launches the `plugin-server` on the
//! format's file and drives the plugin through [`Ipc`], a [`Loaded`] of its own.
//! A case is generic over `H: Hosting<F>` and reaches the plugin through
//! [`Loaded`], [`Processor`](tutti_plugin_types::Processor) and [`Shell`]; what
//! only one hosting can read is a bound only its arm implements.

use std::borrow::BorrowMut;
use std::sync::Arc;

use tutti_buffers::FloatWidth;
use tutti_fixtures::{
    HANG_GUARD, block_on, detached_work, executor, plugin_server, set_env, wait_until,
};
use tutti_plugin_ipc::{
    EditorLoader, Ipc, IpcConfig, IpcController, IpcEvent, Launched, LoadRequest,
};
use tutti_plugin_types::{
    AutomationMode, Control, Driven, EditPasses, Editor, Features, IpcError, IpcResult, LoadStage,
    Loaded, MainThreadMarker, MainWorkHandle, OutOfProcess, ParamEdit, PluginDescriptor,
    PluginError, PluginFormat, PluginRef, PluginResult, SampleRate, StateError, StateUse, Wraps,
    Writes,
};
use tutti_units::Normalized;

use crate::spec::Param;
use crate::{
    Active, BLOCK, Format, Gap, MAX_BLOCK, RATE, Render, Shell, ThroughController, plugin_file,
};

/// How the contract hosts a format's plugin: the loaded type a case drives, and
/// the shell it reaches that plugin through.
pub trait Hosting<F: Format>: 'static {
    /// The loaded type: the format's own in process, [`Ipc`] out of process.
    type L: Loaded;

    /// The cases this format fails in this hosting, by name.
    const GAPS: &'static [(&'static str, Gap)];

    /// What hears the edits the plugin reports of its own accord.
    type Ear;

    /// A fresh instance of the shared plugin, loaded and not active, for
    /// blocks of 32-bit audio.
    fn load() -> Self::L {
        Self::load_hearing(FloatWidth::F32).0
    }

    /// [`load`](Self::load) for blocks of `format`, with the ear that hears the
    /// plugin's reported edits. A served plugin renders at the width its load
    /// settled on.
    fn load_hearing(format: FloatWidth) -> (Self::L, Self::Ear);

    /// Renders silent blocks until `want` edits have been reported (a served
    /// plugin reports on its server's own thread), then returns the edits
    /// reported since the last call, in order.
    ///
    /// # Panics
    ///
    /// When `want` edits never arrive.
    fn reported(active: &mut Active<Self::L>, ear: &Self::Ear, want: usize) -> Vec<ParamEdit>;

    /// The calls a shell makes of a loaded plugin.
    fn loaded_shell(loaded: &mut Self::L) -> impl Shell + '_;

    /// The calls a shell makes of an active plugin, through its controller.
    fn shell(controller: &mut <Self::L as Loaded>::Controller) -> impl Shell + '_;

    /// The descriptor the plugin declared at load.
    fn descriptor(loaded: &Self::L) -> &PluginDescriptor;

    /// Tells the plugin how the host is automating it.
    fn set_automation_state(controller: &mut <Self::L as Loaded>::Controller, mode: AutomationMode);

    /// Writes `param` through an active plugin's controller: applied at the head
    /// of the next block. The generic `write` of the cases cannot serve: an
    /// [`IpcController`] does not implement [`Writes`].
    ///
    /// # Panics
    ///
    /// When the plugin refuses the write.
    fn write_parameter(
        controller: &mut <Self::L as Loaded>::Controller,
        param: Param,
        value: Normalized,
    );

    /// The plugin's own value of `param`, as the plugin holds it, not the host's
    /// write the plugin has not taken yet.
    fn own_value(controller: &mut <Self::L as Loaded>::Controller, param: Param) -> f64;
}

/// The plugin loaded into the test's process.
#[derive(Debug)]
pub struct InProcessRun;

/// A hosting whose plugin runs on the caller's thread: a scan around a block
/// sees every allocation the render makes, a block alone tells the plugin
/// nothing from another thread, and a line it writes in a block is logged at
/// that block.
pub trait RendersHere<F: Format>: Hosting<F> {}

impl<F: Format> RendersHere<F> for InProcessRun {}

/// A hosting whose plugin is handed the host's own input buffers, so a channel
/// the caller did not feed reaches it flagged constant. A served plugin is
/// handed samples off the wire, and the server flags no channel.
pub trait ForwardsInputFlags<F: Format>: Hosting<F> {}

impl<F: Format> ForwardsInputFlags<F> for InProcessRun {}

/// Forwards the shell of the loaded plugin it borrows.
struct Held<'a, C: ?Sized>(&'a mut C);

impl<C: Shell + ?Sized> Shell for Held<'_, C> {
    fn driven(&mut self) -> &mut dyn Driven {
        self.0.driven()
    }

    fn edit_passes(&mut self) -> &mut dyn EditPasses {
        self.0.edit_passes()
    }

    fn save_project(&mut self) -> PluginResult<Vec<u8>> {
        self.0.save_project()
    }

    fn load_project(&mut self, bytes: &[u8]) -> PluginResult<()> {
        self.0.load_project(bytes)
    }

    fn has_editor(&mut self, main: MainThreadMarker) -> bool {
        self.0.has_editor(main)
    }
}

impl<F: Format> Hosting<F> for InProcessRun {
    type L = F::L;
    const GAPS: &'static [(&'static str, Gap)] = F::GAPS;

    fn descriptor(loaded: &F::L) -> &PluginDescriptor {
        tutti_plugin_types::Control::info(loaded)
    }

    type Ear = ();

    fn load_hearing(_format: FloatWidth) -> (F::L, ()) {
        (F::load(), ())
    }

    fn reported(active: &mut Active<F::L>, (): &(), _want: usize) -> Vec<ParamEdit> {
        active.silent(BLOCK);
        let mut edits = Vec::new();
        active
            .controller_mut()
            .take_reported_edits(crate::active::main_thread(), &mut edits);
        edits
    }

    fn loaded_shell(loaded: &mut F::L) -> impl Shell + '_ {
        Held(loaded)
    }

    fn shell(controller: &mut <F::L as Loaded>::Controller) -> impl Shell + '_ {
        ThroughController(controller)
    }

    fn set_automation_state(controller: &mut <F::L as Loaded>::Controller, mode: AutomationMode) {
        Control::set_automation_state(
            Wraps::plugin_mut(controller),
            crate::active::main_thread(),
            mode,
        );
    }

    fn write_parameter(
        controller: &mut <F::L as Loaded>::Controller,
        param: Param,
        value: Normalized,
    ) {
        Writes::set_parameter(controller, crate::active::main_thread(), param.id(), value)
            .unwrap_or_else(|why| panic!("writing {param:?}: {why}"));
    }

    fn own_value(controller: &mut <F::L as Loaded>::Controller, param: Param) -> f64 {
        Wraps::plugin(controller)
            .parameter(crate::active::main_thread(), param.id())
            .expect("the parameter is listed")
            .get()
    }
}

/// The plugin in a `plugin-server` process.
#[derive(Debug)]
pub struct OutOfProcessRun;

impl OutOfProcessRun {
    /// [`load_hearing`](Hosting::load_hearing), launched asking the server for
    /// `width` audio.
    ///
    /// # Panics
    ///
    /// When the server does not load the plugin.
    pub fn load_hearing_at<F: Format>(width: FloatWidth) -> (Ipc, <Self as Hosting<F>>::Ear)
    where
        F::L: OutOfProcess,
    {
        set_env("TUTTI_PLUGIN_SERVER", plugin_server());
        let mut config = IpcConfig::new();
        // The block the server tells the plugin it renders: the largest a case does.
        config.max_buffer_size = MAX_BLOCK;
        let Launched { mut ipc, .. } = Ipc::launch(
            config,
            &LoadRequest {
                origin: &PluginRef::file(plugin_file::<F>()),
                format: F::FORMAT,
                rate: SampleRate::of(RATE),
                width,
                restore: None,
            },
            Some(EditorLoader::new(no_editor, detached_work())),
            executor(),
        )
        .unwrap_or_else(|e| panic!("{}: the server loads the plugin: {e:?}", F::NAME));
        await_every_chunk(&mut ipc);
        let heard = Arc::new(tutti_rt::Mutex::new(Vec::new()));
        let sink = Arc::clone(&heard);
        ipc.forward_events(Some(Arc::new(move |event| {
            if let IpcEvent::ParameterChanged { edit } = event {
                sink.lock().push(edit);
            }
        })));
        (ipc, heard)
    }
}

/// A served plugin through the bridge: its state calls are answered at the
/// server's reply, which the shell waits for. `C` is a controller it owns (of
/// a loaded plugin) or borrows (of an active one).
struct Served<C>(C);

impl<C> std::fmt::Debug for Served<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Served").finish_non_exhaustive()
    }
}

impl<C: BorrowMut<IpcController>> Shell for Served<C> {
    fn driven(&mut self) -> &mut dyn Driven {
        self.0.borrow_mut()
    }

    fn edit_passes(&mut self) -> &mut dyn EditPasses {
        self.0.borrow_mut()
    }

    fn save_project(&mut self) -> PluginResult<Vec<u8>> {
        block_on(self.0.borrow().save_state(StateUse::Project))
            .unwrap_or(Err(StateError::PluginCrashed))
            .map(|state| state.bytes)
            .map_err(PluginError::StateFailed)
    }

    fn load_project(&mut self, bytes: &[u8]) -> PluginResult<()> {
        self.0
            .borrow()
            .load_state(bytes)
            .and_then(|answer| block_on(answer).unwrap_or(Err(StateError::PluginCrashed)))
            .map_err(PluginError::StateFailed)
    }

    fn has_editor(&mut self, main: MainThreadMarker) -> bool {
        Driven::wiring(self.0.borrow(), main)
            .features
            .contains(Features::EDITOR)
    }
}

/// A loaded served plugin: the server activated it at launch, so a state that
/// selects how it renders is restored by launching it again with that state
/// before its activation, as the production reload does.
struct ServedLoaded<'a>(&'a mut Ipc);

impl std::fmt::Debug for ServedLoaded<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServedLoaded").finish_non_exhaustive()
    }
}

impl Shell for ServedLoaded<'_> {
    fn driven(&mut self) -> &mut dyn Driven {
        self.0
    }

    fn edit_passes(&mut self) -> &mut dyn EditPasses {
        self.0
    }

    fn save_project(&mut self) -> PluginResult<Vec<u8>> {
        Served(self.0.controller()).save_project()
    }

    fn load_project(&mut self, bytes: &[u8]) -> PluginResult<()> {
        let Launched { mut ipc, .. } = self
            .0
            .reopen_restoring(Some(bytes))
            .map_err(|e| PluginError::Other(e.to_string()))?;
        await_every_chunk(&mut ipc);
        *self.0 = ipc;
        Ok(())
    }

    fn has_editor(&mut self, main: MainThreadMarker) -> bool {
        Served(self.0.controller()).has_editor(main)
    }
}

/// Makes the pipeline of `ipc`'s next activation wait for each chunk's answer, as
/// an offline render's does, so a block's audio is the plugin's and never a
/// dropout.
fn await_every_chunk(ipc: &mut Ipc) {
    let (_wait, switch) = ipc.watch();
    switch.arm(true);
}

/// No editor in the contract's served runs: the plugin is driven through `Ipc`
/// alone.
fn no_editor(
    _: MainThreadMarker,
    _: &MainWorkHandle,
    plugin: &PluginRef,
    _: PluginFormat,
) -> IpcResult<Box<dyn Editor>> {
    Err(IpcError::LoadFailed {
        path: Some(plugin.path().to_path_buf()),
        stage: LoadStage::Opening,
        reason: "the contract loads no editor".into(),
    })
}

impl<F: Format> Hosting<F> for OutOfProcessRun
where
    F::L: OutOfProcess,
{
    type L = Ipc;
    const GAPS: &'static [(&'static str, Gap)] = F::SERVED_GAPS;

    fn descriptor(loaded: &Ipc) -> &PluginDescriptor {
        loaded.descriptor()
    }

    type Ear = Arc<tutti_rt::Mutex<Vec<ParamEdit>>>;

    fn reported(active: &mut Active<Ipc>, ear: &Self::Ear, want: usize) -> Vec<ParamEdit> {
        let mut got = Vec::new();
        wait_until("the plugin's edits to arrive", HANG_GUARD, || {
            active.silent(BLOCK);
            got.append(&mut ear.lock());
            got.len() >= want
        });
        // The control connection is one ordered stream: whatever the server
        // sent before its answer to this save has arrived.
        Served(active.controller_mut())
            .save_project()
            .expect("saves");
        got.append(&mut ear.lock());
        got
    }

    fn load_hearing(format: FloatWidth) -> (Ipc, Self::Ear) {
        Self::load_hearing_at::<F>(format)
    }

    fn loaded_shell(loaded: &mut Ipc) -> impl Shell + '_ {
        ServedLoaded(loaded)
    }

    fn shell(controller: &mut IpcController) -> impl Shell + '_ {
        Served(controller)
    }

    fn set_automation_state(controller: &mut IpcController, mode: AutomationMode) {
        // A plugin with no automation state refuses the mode, as an in-process
        // host drops it: the case reads what the plugin was told.
        let _refused = controller.set_automation_mode(mode);
    }

    fn write_parameter(controller: &mut IpcController, param: Param, value: Normalized) {
        controller
            .set_parameter_value(param.id(), value)
            .unwrap_or_else(|why| panic!("writing {param:?}: {why}"));
    }

    fn own_value(controller: &mut IpcController, param: Param) -> f64 {
        block_on(controller.parameter_value(param.id()))
            .expect("answered")
            .expect("a declared parameter")
            .plugin
            .get()
    }
}
