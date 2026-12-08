//! The fake plugin the handle's tests load in process.

use crate::{InProcessClient, PluginHandle, load_client};
use tutti_plugin_types::InProcess;
use tutti_plugin_types::fake::{FakeLoaded, FakePlugin};
use tutti_units::SampleRate;

/// A handle over a fake plugin loaded in process at 48 kHz after `configure`
/// set what its host built, with the fake's knobs and the client that keeps the
/// plugin loaded. Calls from a thread other than the main one are answered by
/// a collector a thread of this process runs.
pub(crate) fn load_fake(
    configure: impl FnOnce(&FakePlugin),
) -> (PluginHandle, FakePlugin, InProcessClient<FakeLoaded, f32>) {
    let (plugin, loaded) = FakePlugin::new();
    configure(&plugin);
    let (client, handle) = load_client::<FakeLoaded, f32>(
        tutti_fixtures::main_thread(),
        &tutti_fixtures::pumped_work(),
        InProcess::origin(&loaded),
        SampleRate::SR_48K,
    )
    .unwrap_or_else(|e| panic!("in-process load of the fake: {e:?}"));
    (handle, plugin, client)
}
