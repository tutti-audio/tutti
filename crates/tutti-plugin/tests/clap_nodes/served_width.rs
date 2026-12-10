//! A served plugin that does not process the width its graph renders at is
//! refused, as an in-process one is.

#![cfg(feature = "clap")]

use tutti_buffers::FloatWidth;
use tutti_fixtures::machine_lock;
use tutti_plugin::PluginClient;
use tutti_plugin_host::LoadError;
use tutti_plugin_ipc::IpcConfig;
use tutti_plugin_types::{PluginRef, Widths};
use tutti_units::SampleRate;

/// **A 32-bit-only served plugin asked for 64-bit audio is refused as
/// [`LoadError::Width`]**, carrying the client activated at 32-bit, the width
/// asked and the widths the plugin processes: the shape an in-process load of
/// a plugin that lacks 64-bit audio refuses with. The reference CLAP plugin
/// declares no 64-bit port by default.
#[test]
fn a_served_plugin_without_64_bit_audio_fails_a_64_bit_load_and_returns_at_32() {
    let _lock = machine_lock();
    let mut env = tutti_fixtures::ScopedEnv::new();
    env.set(
        "TUTTI_PLUGIN_SERVER",
        tutti_fixtures::plugin_server()
            .to_string_lossy()
            .into_owned(),
    );
    let loaded = PluginClient::open::<f64>(
        IpcConfig::new(),
        tutti_fixtures::executor(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_db::Loadable::uncatalogued(PluginRef::file(tutti_fixtures::clap_probe())),
        SampleRate::SR_48K,
        None,
    );
    let Err(LoadError::Width(refused)) = loaded else {
        panic!("the 32-bit-only plugin was not refused at 64-bit");
    };
    assert_eq!(refused.requested(), FloatWidth::F64);
    assert_eq!(refused.widths(), Widths::F32);
    // The client it carries is the plugin at 32-bit, loaded in its server.
    let (client, restored) = refused.into_inner();
    assert_eq!(restored, None, "no state was given");
    assert!(client.handle().server_pid().is_some());
}
