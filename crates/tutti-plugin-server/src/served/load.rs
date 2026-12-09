//! Which formats this server runs, and how one is loaded.
//!
//! [`load()`] names the [`Server`] type argument for each served format: the
//! format's [`Loaded`](tutti_plugin_types::Loaded) type and the
//! [`PluginFormat`] a load names for it. The argument is bounded by
//! [`OutOfProcess`](tutti_plugin_types::OutOfProcess) (through
//! [`ServerSide`]), so a row for a format that cannot be served from another
//! process (VST2: its `AEffect` fuses editor and audio) does not compile.
//! Adding a format is one row of [`load()`]'s `match` and, if it differs from
//! the defaults in what this process does, a `ServerSide` impl.

use tutti_buffers::FloatWidth;
use tutti_graph::WorkerPool;
#[cfg(served)]
use tutti_plugin_types::Hand;
use tutti_plugin_types::{
    LoadStage, MainThreadMarker, MainWorkHandle, PluginError, PluginFormat, PluginRef,
    PluginResult, SampleRate, StateUse,
};

use super::ServerPlugin;
#[cfg(served)]
use super::{Server, ServerSide};
use crate::render::RenderEnd;
use crate::ties::Ties;

/// Loads the plugin `plugin` names and activates it, as `format`: the file's
/// extension does not choose it, so a link whose target has another extension
/// is opened as the format it was catalogued as.
///
/// The plugin's Processor is lent to the render thread: the third value is the
/// seat it arrives in ([`crate::render::End`]), which that thread installs, and
/// the fourth the helpers it lends the plugin's blocks.
///
/// # Errors
///
/// [`PluginError::Load`] at [`LoadStage::Scanning`] when the path does not
/// exist, at [`LoadStage::Opening`] for a format no row names, else the
/// format's own.
#[allow(clippy::too_many_arguments)] // one load's parameters, as the wire carries them
#[cfg_attr(not(served), allow(unused_variables))] // a build serving no format only refuses
pub(crate) fn load(
    main: MainThreadMarker,
    work: &MainWorkHandle,
    plugin: &PluginRef,
    format: PluginFormat,
    sample_rate: SampleRate,
    block_size: usize,
    requested: FloatWidth,
    state: Option<(&[u8], StateUse)>,
    before_restore: &mut dyn FnMut(),
    ties: Ties,
) -> PluginResult<LoadedServer> {
    if !plugin.path().exists() {
        return Err(PluginError::Load {
            stage: LoadStage::Scanning,
            reason: "the plugin file does not exist".to_string(),
        });
    }
    // A format is served when its feature is on (AU also behind macOS:
    // `served_au`, `build.rs`).
    let loader: Option<Loader> = match format {
        #[cfg(feature = "clap")]
        PluginFormat::Clap => Some(load_as::<tutti_clap_host::ClapLoaded>),
        #[cfg(feature = "vst3")]
        PluginFormat::Vst3 => Some(load_as::<tutti_vst3_host::Vst3Loaded>),
        #[cfg(served_au)]
        PluginFormat::AudioUnit => Some(load_as::<tutti_au_host::AuLoaded>),
        _ => None,
    };
    let Some(loader) = loader else {
        let served: &[&str] = &[
            #[cfg(feature = "clap")]
            PluginFormat::Clap.extension_id(),
            #[cfg(feature = "vst3")]
            PluginFormat::Vst3.extension_id(),
            #[cfg(served_au)]
            PluginFormat::AudioUnit.extension_id(),
        ];
        return Err(PluginError::Load {
            stage: LoadStage::Opening,
            reason: format!(
                "unsupported plugin format {}; served: {}",
                format.extension_id(),
                served.join(", ")
            ),
        });
    };
    loader(
        main,
        work,
        plugin,
        sample_rate,
        block_size,
        requested,
        state,
        before_restore,
        ties,
    )
}

/// [`load_as`] at one format: what a row of [`load()`]'s match selects.
type Loader = for<'a> fn(
    MainThreadMarker,
    &MainWorkHandle,
    &PluginRef,
    SampleRate,
    usize,
    FloatWidth,
    Option<(&'a [u8], StateUse)>,
    &mut dyn FnMut(),
    Ties,
) -> PluginResult<LoadedServer>;

/// What a load hands the session: the plugin with its format erased, what the
/// state restore refused, the render thread's seat for the Processor and the
/// helper threads the render lane lends it, if it uses any.
pub(crate) type LoadedServer = (
    Box<dyn ServerPlugin>,
    Option<PluginError>,
    Box<dyn RenderEnd>,
    Option<WorkerPool>,
);

/// One load of the format `L`.
#[cfg(served)]
#[allow(clippy::too_many_arguments)] // `load`'s, less the format
fn load_as<L: ServerSide>(
    main: MainThreadMarker,
    work: &MainWorkHandle,
    plugin: &PluginRef,
    sample_rate: SampleRate,
    block_size: usize,
    requested: FloatWidth,
    state: Option<(&[u8], StateUse)>,
    before_restore: &mut dyn FnMut(),
    ties: Ties,
) -> PluginResult<LoadedServer>
where
    <L as tutti_plugin_types::Loaded>::Processor: 'static,
{
    // `Server::load` returns the `Server<L>` by value and every debug frame
    // between there and the `Box` below holds a copy. The Processors box their
    // buffers; a format that inlines a large one fails the build.
    const { assert!(size_of::<Server<L>>() <= 8192) };
    let (hand, rt) = Hand::threaded();
    let (mut plugin, state_error) = Server::<L>::load(
        main,
        work,
        plugin,
        sample_rate,
        block_size,
        requested,
        state,
        before_restore,
        hand,
        ties,
    )?;
    let (seat, helpers) = plugin.seat(rt);
    Ok((Box::new(plugin), state_error, seat, helpers))
}
