//! Modulation in the session: the declarations applied by `Phase::Modulation`,
//! committed once and resynced by `Phase::Commit`.
//!
//! The nodes are `common::declared`'s: `Level` writes the value its cutoff port
//! reads to its output, so a render is the delivered value frame by frame.

use crate::committed::committed;
use crate::common;
use crate::common::declared::{LevelConfig, settle};
use crate::offline::offline_48k;

use tutti_session::Session;
use tutti_units::Bipolar;

/// **A steady update applies nothing.** A level riding an LFO, declared in a patch
/// and settled: every further update sends no plan and reports nothing. After an
/// update whose apply committed (a follower routed in), the next one is as steady
/// as any.
#[test]
fn a_steady_update_sends_nothing_and_reports_nothing() {
    use crate::common::declared::{BurstConfig, lfo_patch};
    use tutti_session::{ModulatorDecl, NodeDecl};

    let steady = |s: &mut Session| {
        for _ in 0..8 {
            let events = s.update();
            assert!(
                events.is_empty(),
                "no plan was sent, and nothing to report: {events:?}"
            );
        }
    };
    let mut s = offline_48k();
    s.patch(lfo_patch(0.3)).unwrap();
    settle(&mut s);
    steady(&mut s);

    let mut d = lfo_patch(0.3);
    let level = NodeDecl::new("level", LevelConfig::new());
    let kick = NodeDecl::new("kick", BurstConfig::new());
    let follower = ModulatorDecl::follower("follower", common::meter(), &kick);
    d.extend([follower.modulate(level.ends().cutoff(), Bipolar::of(0.25))]);
    d.extend([follower]);
    d.extend([kick]);
    s.patch(d).unwrap();
    let events = s.update();
    assert_eq!(
        committed(&events),
        1,
        "the follower's node and edge were committed"
    );
    settle(&mut s);
    steady(&mut s);
}
