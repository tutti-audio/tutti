//! The instrument contract (`instrument_support`) against a hosted plugin
//! declared as an instrument (`PluginDecl::instrument`), and what only a plugin
//! has: a played flag that toggles on a plugin that cannot be added twice, and a
//! main pair read from its buses.
//!
//! The shared plugin in `Notes` mode outputs `key + 1000 * channel` while a note
//! is held, so a note 60 sounds the constants 60 (left) and 1060 (right): every
//! figure below is that, scaled by the strip.
//!
//! No test plugin has a main output bus that is not the first two ports or is
//! narrower than two channels, so the pair read from the buses and its refusal
//! are pinned over constructed shapes in `session/declared/plugin.rs`.

use crate::instrument_support::midi::note_on;
use crate::instrument_support::rig::KEY;
use crate::instrument_support::subjects::Plugin;
use crate::instrument_support::{BLOCK, Rig, STAMP};
use tutti_graph::{ForkByClone, NodeKey};
use tutti_nodes::testing::Const;
use tutti_session::{
    ConnectError, Feeder, Graph, IntoPatch, LeaseError, LoadedPlugin, MainOutput, Mention,
    NodeDecl, OutputPort, PatchError, PluginDecl, PluginPatchError, WireStart,
};
use tutti_units::Amplitude;

contract!(crate::instrument_support::subjects::Plugin, gaps = 0);

/// The right channel of note 60 at unity.
const RIGHT: f64 = 1060.0;

/// The plugin under `KEY`, played when `played`, wired to the main output.
fn plugin_patch(loaded: &LoadedPlugin, played: bool) -> impl IntoPatch<&'static str, Graph<f32>> {
    let plugin = PluginDecl::new(KEY, loaded.clone());
    let plugin = if played { plugin.instrument() } else { plugin };
    let wire = (&plugin).connect(MainOutput);
    (plugin, wire)
}

/// Plays note 60 and returns the strongest sample of the block after it settled.
fn heard(rig: &mut Rig) -> f64 {
    rig.at(rig.t(STAMP), note_on(0, 60, 100));
    rig.render_to(rig.t(STAMP) + 2_000);
    f64::from(rig.peak(rig.t(STAMP) + 1_000..rig.t(STAMP) + 2_000))
}

/// **The strip's gain is exact**: the plugin's constant, scaled by the declared
/// initial gain, reaches the output.
#[test]
fn the_initial_gain_scales_the_plugins_output() {
    for gain in [1.0, 0.5] {
        let (session, loaded) = Plugin::notes();
        let mut rig = Rig::plugin(session, loaded, Amplitude::new(gain));
        let peak = heard(&mut rig);
        assert!(
            (peak - RIGHT * gain).abs() < 1e-3,
            "gain {gain}: peak {peak}"
        );
    }
}

/// **Declaring the same plugin with another gain writes the strip**: the plugin's
/// node, its queue and its keys stay, and the held note is heard at the new gain.
#[test]
fn a_new_initial_gain_is_written_to_the_strip_with_no_swap() {
    let (session, loaded) = Plugin::notes();
    let mut rig = Rig::plugin(session, loaded, Amplitude::UNITY);
    let node = rig.plugin.expect("a plugin rig");
    assert!((heard(&mut rig) - RIGHT).abs() < 1e-3);
    // The rig's regain asserts that nothing was rebuilt or readded.
    rig.set_gain(Amplitude::new(0.25));
    let at = rig.frame();
    rig.render_to(at + 4 * BLOCK);
    let peak = f64::from(rig.peak(at + 2 * BLOCK..at + 4 * BLOCK));
    assert!((peak - RIGHT * 0.25).abs() < 1e-3, "{peak}");
    assert_eq!(
        NodeKey::from(rig.session.plugin_key(&KEY).expect("declared")),
        NodeKey::from(node),
        "the node is the one it was"
    );
}

/// **A plugin declared plain and then played keeps its node**: the queue and the
/// strip appear beside it, the keys are lent, and the wire that leaves the key
/// leaves from the strip alone (a second path from the node would double the
/// sound).
#[test]
fn a_plugin_played_later_gets_a_queue_and_strip_and_keeps_its_node() {
    let (mut session, loaded) = Plugin::notes();
    session
        .patch(plugin_patch(&loaded, false))
        .expect("a plain plugin declares");
    let key = session.plugin_key(&KEY).expect("declared");
    assert_eq!(
        session.take_keys(&KEY).map(drop),
        Err(LeaseError::NotInstrument(KEY))
    );
    let nodes = session.graph_ref().node_count();
    let patched = session
        .patch(plugin_patch(&loaded, true))
        .expect("the same plugin is played in place");
    assert!(
        patched.rebuilt.is_empty() && patched.readded.is_empty(),
        "{patched:?}"
    );
    assert_eq!(
        NodeKey::from(session.plugin_key(&KEY).expect("declared")),
        NodeKey::from(key),
        "the plugin's node is the one it was"
    );
    assert_eq!(
        session.graph_ref().node_count(),
        nodes + 2,
        "a queue and a strip"
    );
    let mut rig = Rig::played(session, key.into(), |_, _| {});
    rig.plugin = Some(key);
    let peak = heard(&mut rig);
    assert!((peak - RIGHT).abs() < 1e-3, "{peak}");
}

/// **A plugin no longer played loses its queue and strip and keeps its node**: the
/// keys are no longer lent, and the wire that left the strip leaves the node's
/// own main pair.
#[test]
fn a_plugin_no_longer_played_loses_its_queue_and_strip() {
    let (session, loaded) = Plugin::notes();
    let mut rig = Rig::plugin(session, loaded.clone(), Amplitude::UNITY);
    let node = NodeKey::from(rig.plugin.expect("a plugin rig"));
    let nodes = rig.session.graph_ref().node_count();
    let patched = rig
        .session
        .patch(plugin_patch(&loaded, false))
        .expect("the same plugin is played no more");
    assert!(
        patched.rebuilt.is_empty() && patched.readded.is_empty() && patched.dormant.is_empty(),
        "{patched:?}"
    );
    rig.settle();
    assert_eq!(rig.session.graph_ref().node_count(), nodes - 2);
    assert_eq!(
        rig.session.take_keys(&KEY).map(drop),
        Err(LeaseError::NotInstrument(KEY))
    );
    for (channel, port) in [(0, 0), (1, 1)] {
        assert_eq!(
            rig.session
                .graph_ref()
                .sources(MainOutput::channel(channel))
                .expect("a main output channel"),
            [OutputPort::new(node, port)],
            "main output channel {channel} is the node's own port"
        );
    }
}

/// **Audio does not arrive at a played plugin**: its audio is its node's own, so a
/// wire into the key is refused while it is played, with nothing changed, and
/// taken when it is not.
#[test]
fn a_wire_into_a_played_plugin_is_refused_and_nothing_is_added() {
    let (mut session, loaded) = Plugin::notes();
    let source = || NodeDecl::new("src", ForkByClone(Const::mono(0.5)));
    let into = || {
        Mention::new("src")
            .output(0)
            .connect(Mention::new(KEY).input(0))
    };
    let nodes = session.graph_ref().node_count();
    let refused = session
        .patch((plugin_patch(&loaded, true), source(), into()))
        .expect_err("audio into a played plugin");
    assert!(
        matches!(
            refused,
            PatchError::Wire {
                cause: ConnectError::NotAnInput(_),
                ..
            }
        ),
        "{refused:?}"
    );
    assert_eq!(session.graph_ref().node_count(), nodes, "nothing was added");
    session
        .patch((plugin_patch(&loaded, false), source(), into()))
        .expect("the same wire into the plugin when it is not played");
}

/// **A swap of a played plugin keeps its strip and keys**: the incoming plugin
/// plays through the same queue and strip.
#[test]
fn a_swap_to_another_plugin_keeps_the_key_played() {
    let (session, loaded) = Plugin::notes();
    let second = Plugin::notes_in(&session);
    let mut rig = Rig::plugin(session, loaded, Amplitude::UNITY);
    let patched = rig
        .session
        .patch(plugin_patch(&second, true))
        .expect("another plugin under the key");
    assert_eq!(patched.rebuilt, [KEY], "{patched:?}");
    rig.settle();
    let peak = heard(&mut rig);
    assert!((peak - RIGHT).abs() < 1e-3, "{peak}");
}

/// **A plugin with a live input is not played in place**: the patch is refused
/// by name, no queue is opened, and the live keys still reach the plugin. The
/// app drops the live input first, which the refusal's text says.
#[test]
fn a_plugin_with_a_live_input_is_refused_as_an_instrument_and_keeps_its_keys() {
    let (mut session, loaded) = Plugin::notes();
    session
        .patch(plugin_patch(&loaded, false))
        .expect("a plain plugin declares");
    let key = session.plugin_key(&KEY).expect("declared");
    let mut keys = session.midi().input(&KEY).expect("the live input's keys");
    let nodes = session.graph_ref().node_count();
    let refused = session
        .patch(plugin_patch(&loaded, true))
        .expect_err("the live input has the plugin's keys");
    assert!(
        matches!(
            refused,
            PatchError::Plugin(PluginPatchError::LiveInput { key: KEY })
        ),
        "{refused:?}"
    );
    assert_eq!(session.graph_ref().node_count(), nodes, "nothing was added");
    assert_eq!(
        session.take_keys(&KEY).map(drop),
        Err(LeaseError::NotInstrument(KEY))
    );
    let node = NodeKey::from(key);
    assert!(
        session
            .graph_ref()
            .feed(node, Feeder::Instrument)
            .unwrap()
            .is_empty(),
        "no instrument queue was opened"
    );
    assert_eq!(
        session
            .graph_ref()
            .feed(node, Feeder::LiveInput)
            .unwrap()
            .len(),
        1,
        "the live input still feeds the plugin"
    );
    keys.note_on(
        tutti_units::Frame::new(0),
        tutti_ump::MidiChannel::of(0),
        tutti_ump::NoteNumber::of(60),
        tutti_ump::NoteVelocity::CENTER,
    )
    .expect("the live keys still play");
}

/// **A swap to a played plugin is refused while the key has a live input**: the
/// swapped node would hold a live inlet and an instrument queue.
#[test]
fn a_swap_to_a_played_plugin_is_refused_while_the_key_has_a_live_input() {
    let (mut session, loaded) = Plugin::notes();
    let second = Plugin::notes_in(&session);
    session
        .patch(plugin_patch(&loaded, false))
        .expect("a plain plugin declares");
    let _keys = session.midi().input(&KEY).expect("the live input's keys");
    let refused = session
        .patch(plugin_patch(&second, true))
        .expect_err("the live input survives a swap");
    assert!(
        matches!(
            refused,
            PatchError::Plugin(PluginPatchError::LiveInput { key: KEY })
        ),
        "{refused:?}"
    );
}
