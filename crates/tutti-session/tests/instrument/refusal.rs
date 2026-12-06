//! An effect plugin is not an instrument: a patch that plays it is refused by
//! name before anything changes, naming the role the plugin declared. (The
//! reference probe declares itself an effect; the shared plugin's descriptor lists
//! both.)

use crate::committed::committed;
use crate::instrument_support::subjects::Plugin;
use tutti_plugin_types::PluginRole;
use tutti_session::{LeaseError, PatchError, PluginDecl, PluginPatchError};

#[test]
fn an_effect_plugin_played_as_an_instrument_is_refused_and_nothing_is_added() {
    let (mut session, loaded) = Plugin::effect();
    let _ = session.update();
    let refused = session
        .patch(PluginDecl::new("fx", loaded).instrument())
        .expect_err("an effect is not played as an instrument");
    assert!(
        matches!(
            refused,
            PatchError::Plugin(PluginPatchError::NotInstrument {
                key: "fx",
                role: PluginRole::Effect
            })
        ),
        "{refused:?}"
    );
    assert_eq!(
        committed(&session.update()),
        0,
        "no node, queue or strip was added"
    );
    assert_eq!(
        session.take_keys(&"fx").map(drop),
        Err(LeaseError::Undeclared("fx"))
    );
}
