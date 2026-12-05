//! The reference CLAP plugin declared in a session under one key, as the
//! plugin tests do.

use crate::loading::{OpenPlugin as _, Spec};
use crate::support::clap_probe;
use tutti_plugin_types::PluginRef;
use tutti_session::{AnyPlugin, Key, Session};

/// The key the reference probe plugin is declared under.
pub(crate) const PROBE: &str = "probe";

/// A load of the reference CLAP plugin, left for the caller to declare.
pub(crate) fn open_probe<C: tutti_session::Clock<Float = f32>>(
    s: &Session<&'static str, C>,
) -> tutti_session::LoadedPlugin {
    s.open_plugin(
        tutti_fixtures::main_thread(),
        Spec::new(PluginRef::file(clap_probe())),
    )
    .expect("the reference CLAP plugin loads")
}

/// Loads the probe through [`open_probe`] and declares it under [`PROBE`] in
/// one patch together with `beside` (a patch declares every key it keeps).
/// Returns the probe's key and its `LoadedPlugin`, which can be declared again.
/// The patch is not committed: the caller updates the session.
pub(crate) fn declare_probe<C: tutti_session::Clock<Float = f32>>(
    s: &mut Session<&'static str, C>,
    beside: impl tutti_session::IntoPatch<&'static str, tutti_session::Graph>,
) -> (Key<AnyPlugin>, tutti_session::LoadedPlugin) {
    let loaded = open_probe(s);
    s.patch((
        tutti_session::PluginDecl::new(PROBE, loaded.clone()),
        beside,
    ))
    .expect("declares");
    (s.plugin_key(&PROBE).expect("declared"), loaded)
}

/// The probe's wire to the main output.
pub(crate) fn probe_on_main() -> impl tutti_session::IntoPatch<&'static str, tutti_session::Graph> {
    use tutti_session::WireStart as _;
    tutti_session::Mention::new(PROBE).connect(tutti_session::MainOutput)
}
