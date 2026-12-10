//! Construct the `(InProcessClient<L, F>, PluginHandle)` pair for an in-process
//! plugin of format `L`.

use std::sync::Arc;
use tutti_buffers::{Float, FloatWidth};
use tutti_plugin_types::{MainThreadMarker, MainWorkHandle};

use tutti_rt::Mutex;

use crate::MidiTranslation;
use crate::PluginHandle;
use crate::node::{
    ControlBackend, Declared, InProcessClient, Instance, Reporting, WidthError, Wired, Wiring,
    load_wired,
};
use crate::{ParameterChangeSink, PluginControls};
use tutti_plugin_types::{
    Activation, InProcess, Loaded, PluginDescriptor, PluginRef, PluginTooWide, PluginWiring,
    Prepare,
};
use tutti_plugin_types::{IpcError, StateError};
use tutti_units::ParamId;

/// What a width refusal carries: the plugin activated at 32-bit, with its handle.
type Narrowed<L> = (InProcessClient<L, f32>, PluginHandle);

/// Why a plugin load returned no client. `P` is what was loaded, as a
/// [`WidthError`] carries it. `Debug` is written by hand so that `P` need not
/// be `Debug`.
#[derive(thiserror::Error)]
pub enum LoadError<P: 'static> {
    /// The plugin did not load.
    #[error(transparent)]
    Failed(#[from] IpcError),
    /// The plugin does not process the width asked for. It is loaded and
    /// activated at 32-bit: [`WidthError::into_inner`] returns it to host in
    /// a 32-bit graph (boxed, to keep the error small).
    #[error(transparent)]
    Width(Box<WidthError<P>>),
}

impl<P: 'static> std::fmt::Debug for LoadError<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(e) => f.debug_tuple("Failed").field(e).finish(),
            Self::Width(e) => f.debug_tuple("Width").field(e).finish(),
        }
    }
}

impl<P: 'static> LoadError<P> {
    /// The failure as a [`IpcError`], for a host of one width, where a
    /// width refusal cannot come: the load's own failure, or the width refusal.
    #[must_use]
    pub fn into_bridge(self) -> IpcError {
        match self {
            Self::Failed(e) => e,
            Self::Width(e) => IpcError::WidthRefused {
                requested: e.requested(),
                widths: e.widths(),
            },
        }
    }
}

/// Loads a plugin of format `L` in the host process, activated at the width
/// of the graph `F` it will be a node of, returning its client and control
/// handle.
///
/// `tutti-plugin`'s `Plugin::open` calls this for `.vst` files
/// when the `vst2` feature is on; call it directly for another [`InProcess`]
/// format, or to get the concrete [`InProcessClient`] type. `plugin` names the
/// file and, in one that holds several, the plugin in it. Insert the client's node
/// ([`bind`](InProcessClient::bind), then `Editor::insert`). The node and handle
/// share the plugin
/// instance; drop both to drop the plugin. Editors are opened through the
/// handle, and audio runs on whatever thread the graph's executor runs on.
/// `work` is the collector of the plugin's owner: what an off-main call through
/// the handle waits on, and where a drop off the main thread hands its close.
/// Blocks while the plugin loads, so call it off the audio thread.
///
/// The width is [`Widths::negotiate`](tutti_plugin_types::Widths::negotiate) of `F::WIDTH`, once, at the activation.
///
/// # Errors
///
/// [`LoadError::Failed`] when the library cannot be opened or the plugin
/// fails to initialize; [`LoadError::Width`] when the plugin does not
/// process `F`'s width, which never happens for `f32`.
pub fn load_client<L, F>(
    main: MainThreadMarker,
    work: &MainWorkHandle,
    plugin: &PluginRef,
    sample_rate: impl Into<tutti_units::SampleRate>,
) -> Result<(InProcessClient<L, F>, PluginHandle), LoadError<Narrowed<L>>>
where
    L: InProcess + 'static,
    L::Processor: 'static,
    F: Float,
{
    load_client_restoring(main, work, plugin, sample_rate, None)
        .map(|(client, handle, _)| (client, handle))
}

/// [`load_client`], with `restore` run on the plugin before it is activated
/// (see the instance's `load`). The outcome is returned as the third value;
/// a width refusal carries the plugin without it.
///
/// # Errors
///
/// As [`load_client`].
pub fn load_client_restoring<L, F>(
    main: MainThreadMarker,
    work: &MainWorkHandle,
    plugin: &PluginRef,
    sample_rate: impl Into<tutti_units::SampleRate>,
    restore: Option<&mut dyn FnMut(&mut L) -> std::result::Result<(), StateError>>,
) -> Result<
    (
        InProcessClient<L, F>,
        PluginHandle,
        Option<std::result::Result<(), StateError>>,
    ),
    LoadError<Narrowed<L>>,
>
where
    L: InProcess + 'static,
    L::Processor: 'static,
    F: Float,
{
    // A pump the node's rebinder runs reports through the handle's listeners too.
    let reporting = Reporting {
        invalidate: crate::InvalidateSink::new(),
        transport: tutti_plugin_types::BellSlot::default(),
        settings_only: false,
    };
    match load_wired::<L, F>(
        main,
        work,
        plugin,
        sample_rate.into(),
        restore,
        Some(reporting.clone()),
    )? {
        Wiring::Asked { wired, restored } => {
            let (client, handle) = assemble(*wired, work, reporting);
            Ok((client, handle, restored))
        }
        // `negotiate` only lowers a request to 32-bit: the plugin runs at `f32`.
        Wiring::Narrower {
            wired,
            requested,
            widths,
        } => Err(LoadError::Width(Box::new(WidthError::new(
            assemble(*wired, work, reporting),
            requested,
            widths,
        )))),
    }
}

/// The client and handle over a plugin activated at `F`'s width.
fn assemble<L, F>(
    wired: Wired<L, F>,
    work: &MainWorkHandle,
    reporting: Reporting,
) -> (InProcessClient<L, F>, PluginHandle)
where
    L: InProcess + 'static,
    L::Processor: 'static,
    F: Float,
{
    let Wired {
        client,
        inner,
        post,
        descriptor,
        loaded,
    } = wired;
    let param_sink = ParameterChangeSink::new();
    let invalidate_sink = reporting.invalidate.clone();
    let (lost, refused, host_edits, transport_cells) = {
        let mut instance = inner.lock();
        let refused = instance
            .control()
            .map_or_else(tutti_rt::tally, |control| control.refused_edits());
        let host_edits = instance
            .control()
            .and_then(|control| control.host_edits().cloned());
        let transport_cells = instance
            .control()
            .and_then(|control| control.transport_cells().cloned());
        (instance.lost_latch(), refused, host_edits, transport_cells)
    };
    let backend = Arc::new(ControlBackend {
        inner: Arc::<Mutex<Instance<L>>>::clone(&inner),
        param_sink: param_sink.clone(),
        edits: post,
        reporting,
        lost,
        refused,
        host_edits,
        transport_cells,
        class: descriptor.class.clone(),
        work: work.clone(),
    });

    // The one backend serves every call, so a mode set through the handle
    // reaches the very instance the node renders.
    let handle = PluginHandle::in_process(backend, descriptor, loaded, param_sink)
        .invalidate_sink(invalidate_sink);

    (client, handle)
}

/// Why [`client_over`] built no client.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientOverError {
    /// The wiring has more channels in a direction than a block serves.
    #[error(transparent)]
    TooWide(#[from] PluginTooWide),
    /// The plugin was activated at one width and the client is for a graph of
    /// another.
    #[error("the plugin was activated at {activated:?}, not the {hosted:?} of the graph")]
    Width {
        /// The width the Processor was activated at.
        activated: FloatWidth,
        /// The width of the graph the client was asked for.
        hosted: FloatWidth,
    },
}

/// A client over a plugin the caller activated itself, with no main thread
/// ([`Lifecycle::adopt`](tutti_plugin_types::Lifecycle::adopt)): the generic
/// node for a hosting whose activation reads no token, as `tutti-plugin`
/// builds one for an out-of-process plugin (`Ipc::activate_anywhere`). What a graph
/// node's `prepare` then follows is the rate and block it was activated at.
///
/// `wiring` is what the plugin reports now; `parameters` are the addresses it
/// lists, which the node's delivery has a slot for, and `spares` is how many
/// it did not list the delivery may learn. The client has no origin (an out-of-process
/// plugin reopens with `Ipc::reopen_restoring`) and no handle: its control is
/// the hosting's. With `controls`, the node's meter, parameter counters and
/// latency figures are those of the out-of-process plugin's [`PluginControls`], and
/// `retune` keeps its pipeline chunk and rate current.
///
/// `F` is the width of the graph the client's node will join, and `prepare`
/// must have activated the plugin at it ([`Prepare::format`]): the halves are
/// the caller's activation, so a plugin of another width is no `F` client.
///
/// # Errors
///
/// [`ClientOverError::TooWide`] when `wiring` has more channels in a direction
/// than a block serves; [`ClientOverError::Width`] when `prepare` is not at
/// `F`'s width. No node is built over it, and the halves are dropped.
pub fn client_over<L, F>(
    activation: Activation<L>,
    prepare: Prepare,
    descriptor: PluginDescriptor,
    wiring: &PluginWiring,
    parameters: impl IntoIterator<Item = ParamId>,
    spares: usize,
    controls: Option<PluginControls>,
) -> Result<InProcessClient<L, F>, ClientOverError>
where
    L: Loaded + 'static,
    L::Processor: 'static,
    F: Float,
{
    if prepare.format() != F::WIDTH {
        return Err(ClientOverError::Width {
            activated: prepare.format(),
            hosted: F::WIDTH,
        });
    }
    let declared = Declared::of(wiring)?;
    let midi_map = controls.as_ref().map_or_else(
        || MidiTranslation::new(wiring),
        |controls| controls.midi_translation().clone(),
    );
    let (inner, rt) = Instance::<L>::adopt(activation, prepare, wiring, midi_map);
    let client = InProcessClient::new(
        Arc::new(Mutex::new(inner)),
        rt,
        descriptor,
        None,
        declared,
        wiring.features,
        wiring.gates,
        prepare.rate(),
        None,
        parameters,
        spares,
        controls,
        None,
        None,
    );
    client.count_refused();
    Ok(client)
}

impl ClientOverError {
    /// The failure as the [`IpcError`] a load reports.
    #[must_use]
    pub fn into_bridge(self) -> IpcError {
        match self {
            Self::TooWide(wide) => IpcError::TooWide(wide),
            Self::Width { activated, hosted } => IpcError::WidthMismatch { activated, hosted },
        }
    }
}
