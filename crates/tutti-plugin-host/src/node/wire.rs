//! An in-process plugin loaded and wired to a client: the instance, its client
//! and the cells the client and a handle share, which the loader composes into
//! a handle and a fork's source takes the client of.

use std::sync::Arc;
use tutti_buffers::{Float, FloatWidth};
use tutti_plugin_types::{
    Features, InProcess, IpcError, IpcResult, Loaded, MainThreadMarker, MainWorkHandle,
    PluginDescriptor, PluginRef, PluginWiring, StateError, Widths,
};
use tutti_rt::Mutex;
use tutti_units::ParamId;

use super::client::{Declared, InProcessClient, Reload};
use super::control_backend::Reporting;
use super::host_edits::{EditPost, host_edits};
use super::instance::Instance;

/// The maximum block size the plugin is told (`Prepare::max_block`). A graph
/// block longer than this (the engine renders up to 8192, more with
/// `Engine::with_capacity`) is split by the Processor into calls of at most
/// this length, so the plugin is never entered with more frames than it was
/// told. Splitting rather than re-announcing the graph's maximum: the
/// announcement is a reconfiguration that belongs on the main thread and
/// reaches a live node only through the editor pump, so it cannot be relied
/// on to have happened before the first block.
const MAX_BLOCK_SIZE: usize = 4096;

/// What [`wire`] builds around an activated plugin.
pub(crate) struct Wired<L: Loaded, F: Float> {
    pub(crate) client: InProcessClient<L, F>,
    /// The control side the client and a handle both reach.
    pub(crate) inner: Arc<Mutex<Instance<L>>>,
    /// Where the backend posts the host's parameter writes the client drains.
    pub(crate) post: EditPost,
    pub(crate) descriptor: PluginDescriptor,
    /// The wiring as the plugin reports it, with the presets it can list.
    pub(crate) loaded: PluginWiring,
}

/// The client over an activated plugin: its declared widths, latency, tail and
/// parameter addresses read now, and the cells the node and a handle share.
/// `spares` is how many parameter addresses beyond the plugin's list the
/// node's delivery may learn.
fn wire<L, F>(
    main: MainThreadMarker,
    mut inner: Instance<L>,
    rt: tutti_rt::Rt<L::Processor, tutti_plugin_types::Recall>,
    origin: Option<Reload>,
    sample_rate: tutti_units::SampleRate,
    spares: usize,
    reporting: Option<Reporting>,
) -> IpcResult<Box<Wired<L, F>>>
where
    L: InProcess + 'static,
    L::Processor: 'static,
    F: Float,
{
    let Some(control) = inner.control() else {
        return Err(IpcError::LostInActivation);
    };
    let descriptor = control.info().clone();
    // What the format's wiring declares, asked of the plugin now: its widths,
    // latency, tail and the capabilities the node gates its per-block sends
    // on. The snapshot of the transport is the host's to give, not the
    // plugin's to request, and the node honours the claim by reading it from
    // the block's `Cx` into each `ProcessContext`.
    let mut loaded = control.wiring(main);
    let parameters = control.parameters(main);
    // A plugin with presets can be listed and sent one. A format whose
    // wiring already says so keeps it; one with none says nothing either
    // way, so a plugin with none is not marked as declining them.
    if !control.presets(main).is_empty() {
        loaded.features.insert(Features::PRESET_LIST);
        loaded.features.insert(Features::PRESET_LOAD);
    }
    // A plugin wider than a block serves is refused here, so no node is built
    // over it.
    let declared = Declared::of(&loaded)?;
    let inner = Arc::new(Mutex::new(inner));
    // Built here rather than inside the node so the node's producer end and the
    // backend's drain end are the same cell: the audio thread parks a rate in
    // it, `editor_idle` dispatches from it.
    //
    // A pending rate change, and the re-reads of latency, tail and pin counts
    // (`Instance::pump`, raised as `PluginInvalidation` through the handle's
    // `on_invalidate`), run on the main thread's tick: `PluginHandle::editor_idle`
    // or the node's `Rebinder::tick`, which the session calls at each update.
    // `loaded.gates`, not a local copy, so the node gates its per-block
    // sends on the exact value the handle reports. One value, read
    // twice, cannot drift into a declared-but-undelivered capability.
    let ids: Vec<ParamId> = parameters.iter().map(|p| p.id()).collect();
    let (post, port) = host_edits(ids.iter().copied());
    let mut client = InProcessClient::new(
        Arc::clone(&inner),
        rt,
        descriptor.clone(),
        origin,
        declared,
        loaded.features,
        loaded.gates,
        sample_rate,
        None,
        ids.iter().copied(),
        spares,
        None,
        None,
        None,
    );
    client.edits = Some(port);
    client.reporting = reporting;
    client.count_refused();
    Ok(Box::new(Wired {
        client,
        inner,
        post,
        descriptor,
        loaded,
    }))
}

/// A plugin loaded and wired.
pub(crate) enum Wiring<L: Loaded, F: Float> {
    /// The plugin runs at `F`'s width; `restored` is what the restore run before
    /// its activation answered.
    Asked {
        wired: Box<Wired<L, F>>,
        restored: Option<Result<(), StateError>>,
    },
    /// The plugin does not process `requested`: it is wired at 32-bit, and
    /// processes `widths`.
    Narrower {
        wired: Box<Wired<L, f32>>,
        requested: FloatWidth,
        widths: Widths,
    },
}

/// Loads the plugin `plugin` of format `L` at `sample_rate`, activated at `F`'s
/// width where it processes it and at 32-bit where it does not, with `restore`
/// run on it before the activation.
pub(crate) fn load_wired<L, F>(
    main: MainThreadMarker,
    work: &MainWorkHandle,
    plugin: &PluginRef,
    sample_rate: tutti_units::SampleRate,
    restore: Option<&mut dyn FnMut(&mut L) -> Result<(), StateError>>,
    reporting: Option<Reporting>,
) -> IpcResult<Wiring<L, F>>
where
    L: InProcess + 'static,
    L::Processor: 'static,
    F: Float,
{
    let (inner, rt, restored) = Instance::<L>::load(
        main,
        work,
        plugin,
        sample_rate,
        MAX_BLOCK_SIZE,
        F::WIDTH,
        restore,
    )?;
    let (settled, widths) = (inner.width(), inner.widths());
    let origin = inner.origin().cloned().map(|origin| Reload {
        origin,
        work: work.clone(),
    });
    if settled == F::WIDTH {
        let wired = wire::<L, F>(main, inner, rt, origin, sample_rate, 0, reporting)?;
        return Ok(Wiring::Asked { wired, restored });
    }
    // `negotiate` only lowers a request to 32-bit: the plugin runs at `f32`.
    let wired = wire::<L, f32>(main, inner, rt, origin, sample_rate, 0, reporting)?;
    Ok(Wiring::Narrower {
        wired,
        requested: F::WIDTH,
        widths,
    })
}
