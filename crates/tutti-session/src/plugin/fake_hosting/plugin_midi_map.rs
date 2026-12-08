//! The app's controller map of a hosted plugin as a value: `Plugin::midi_map`
//! names the target, a set is checked at the call, held and written to the
//! node's translation at the call (no update between), and a get reads it back.
//! The plugin is `tutti_plugin_types::fake`'s; the translation is the node's
//! control side, which the fake's controls carry.

use super::losses::client_sharing;
use super::plugin_params::declaring;
use super::{await_tasks, insert, load_fake, record_of};
use crate::Target;

use crate::{
    MidiMap, PluginParamRefusal, Reading, Session, SetRefusal, ValueError, ValueErrorKind,
};
use tutti_graph_node::{ForkByClone, Node, NodeKey};
use tutti_node_contract::Direct;
use tutti_nodes::testing::Const;
use tutti_plugin_host::MidiTranslation;
use tutti_plugin_types::fake::FakePlugin;
use tutti_plugin_types::{MidiAssignment, MidiSource};
use tutti_ump::{MidiChannel, U7};
use tutti_units::{ParamId, SampleRate};

const CUTOFF: ParamId = ParamId::new(1);
const LEVEL: ParamId = ParamId::new(2);
const ABSENT: ParamId = ParamId::new(99);

fn cc(number: u8) -> MidiSource {
    MidiSource::ControlChange(U7::of(number))
}

fn entry(channel: Option<MidiChannel>, source: MidiSource, param: ParamId) -> MidiAssignment {
    MidiAssignment {
        channel,
        source,
        param,
    }
}

/// An offline session with a fake plugin that lists `CUTOFF` and `LEVEL` among
/// its parameters (`plugin_params`' backend), read.
fn hosting() -> (Session, NodeKey, FakePlugin) {
    let (s, node, fake, _) = hosting_reporting();
    (s, node, fake)
}

/// [`hosting`], and the sink the plugin's invalidations are raised on.
fn hosting_reporting() -> (
    Session,
    NodeKey,
    FakePlugin,
    tutti_plugin_host::InvalidateSink,
) {
    let (s, node, fake, invalidate, _unit) = hosting_rendering();
    (s, node, fake, invalidate)
}

/// [`hosting_reporting`], and the node that renders the plugin.
fn hosting_rendering() -> (
    Session,
    NodeKey,
    FakePlugin,
    tutti_plugin_host::InvalidateSink,
    Direct<dyn Node>,
) {
    let invalidate = tutti_plugin_host::InvalidateSink::new();
    let (fake, loaded) = declaring();
    let mut s = Session::builder()
        .sample_rate(SampleRate::DEFAULT)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("an offline session builds");
    let handle = load_fake(&s, &loaded).invalidate_sink(invalidate.clone());
    let node = s.graph.add(ForkByClone(Const::mono(0.0)));
    let (record, controls) = record_of(handle, tutti_plugin_types::PluginRef::file("fake.clap"));
    insert(&mut s, node.erase(), record);
    // A node over the controls the session's record holds: its blocks take the
    // tables the session writes.
    let client = client_sharing(&controls, tutti_plugin_types::HostGates::default());
    // It is the node in service: the map's reading follows it.
    controls.midi_translation().install();
    let boxed: Box<dyn Node> = Box::new(client.bind(tutti_fixtures::tempo()));
    let unit = Direct::boxed(boxed, SampleRate::SR_48K, 64);
    s.commit();
    let node = node.erase();
    update(&mut s);
    await_tasks(&s);
    update(&mut s);
    (s, node, fake, invalidate, unit)
}

/// The control side of the node's translation at `node`, whose app entries are
/// what the node translates.
fn translation(s: &Session, node: NodeKey) -> MidiTranslation {
    s.graph.plugins[&node].node.midi_translation().clone()
}

fn update(s: &mut Session) {
    let _ = s.update_on(tutti_fixtures::main_thread());
}

fn app_map() -> Vec<MidiAssignment> {
    vec![
        entry(Some(MidiChannel::of(2)), cc(21), LEVEL),
        entry(None, MidiSource::PitchBend, CUTOFF),
    ]
}

fn refused(error: ValueError<&'static str>) -> SetRefusal {
    match error.kind {
        ValueErrorKind::Refused(refusal) => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// **A set reaches the node's translation at the call, with exactly the app's
/// entries and no update between, and a get reads it back.**
#[test]
fn a_set_midi_map_is_written_to_the_translation_at_the_call_and_reads_back() {
    let (s, node, _fake) = hosting();
    let target = s.plugin_view(node).unwrap().midi_map();
    assert_eq!(s.get(target).unwrap(), MidiMap::default());
    assert!(translation(&s, node).app().is_empty());

    s.set(target.to(MidiMap::new(app_map()))).unwrap();
    assert_eq!(translation(&s, node).app(), app_map(), "no update was made");
    assert_eq!(s.get(target).unwrap().assignments(), app_map());
}

/// **The reading answers the wanted map and what the node applies, over one
/// write**: applied while nothing was written, pending with the map the node
/// still applies after the set, applied again once a block took the table, and
/// a second write before a block supersedes the first. `get` of the target
/// answers the wanted map throughout.
///
/// Spec: tutti.midimap.set#4
#[test]
fn the_reading_is_pending_until_a_block_takes_the_written_map() {
    use crate::Tracked;

    let (s, node, _fake, _invalidate, mut unit) = hosting_rendering();
    let target = s.plugin_view(node).unwrap().midi_map();
    assert_eq!(
        s.get(target.reading()).unwrap(),
        Reading::Applied(MidiMap::default())
    );

    let first = MidiMap::new(app_map());
    s.set(target.to(first.clone())).unwrap();
    let second = MidiMap::new([entry(None, cc(1), LEVEL)]);
    s.set(target.to(second.clone())).unwrap();
    assert_eq!(
        s.get(target.reading()).unwrap(),
        Reading::Pending {
            wanted: second.clone(),
            applied: MidiMap::default()
        }
    );
    assert_eq!(s.get(target).unwrap(), second);

    unit.block();
    assert_eq!(
        s.get(target.reading()).unwrap(),
        Reading::Applied(second.clone())
    );
    assert_eq!(s.get(target).unwrap(), second);
}

/// **A program change the app's map names is counted once per message in the
/// plugin's diagnostics**, read through the session.
///
/// Spec: tutti.midimap.counter#1
#[test]
fn diagnostics_count_the_messages_the_host_cannot_translate() {
    use tutti_graph_node::{Event, Offset};
    use tutti_units::{Messages, Samples};

    let (s, node, _fake, _invalidate, mut unit) = hosting_rendering();
    let target = s.plugin_view(node).unwrap().midi_map();
    s.set(target.to(MidiMap::new([entry(
        None,
        MidiSource::ProgramChange,
        LEVEL,
    )])))
    .unwrap();
    let port = unit.node.shape().event_input(0).expect("an event input");
    let program = tutti_fixtures::midi::program_change(MidiChannel::of(1), 9, None);
    let at = |frame| Offset::of(Samples::new(frame), Samples::new(64));
    unit.events(
        port,
        &[Event::midi(at(0), program), Event::midi(at(1), program)],
    );
    unit.block();
    let diagnostics = s.plugin_view(node).unwrap().diagnostics();
    assert_eq!(diagnostics.untranslatable_messages(), Messages::new(2));
}

/// **A map naming a parameter the plugin does not list is refused at the call
/// with that id, and nothing reaches the translation.**
#[test]
fn a_map_naming_an_unlisted_parameter_is_refused_with_its_id() {
    let (s, node, _fake) = hosting();
    let target = s.plugin_view(node).unwrap().midi_map();
    let map = MidiMap::new([entry(None, cc(1), LEVEL), entry(None, cc(2), ABSENT)]);
    let error = s.set(target.to(map)).unwrap_err();
    assert_eq!(
        refused(error),
        SetRefusal::Plugin(PluginParamRefusal::UnknownParam(ABSENT))
    );
    assert!(translation(&s, node).app().is_empty());
    assert_eq!(s.get(target).unwrap(), MidiMap::default());
}

/// **Two app entries for one channel and source are refused at the call, and
/// nothing reaches the translation**; the same source on another channel, or on
/// any channel, is a different key.
#[test]
fn a_duplicate_channel_and_source_is_refused() {
    let (s, node, _fake) = hosting();
    let target = s.plugin_view(node).unwrap().midi_map();
    let channel = Some(MidiChannel::of(3));
    let twice = MidiMap::new([entry(channel, cc(7), LEVEL), entry(channel, cc(7), CUTOFF)]);
    let error = s.set(target.to(twice)).unwrap_err();
    assert_eq!(
        refused(error),
        SetRefusal::Plugin(PluginParamRefusal::DuplicateMidiEntry {
            channel,
            message: cc(7)
        })
    );
    assert!(translation(&s, node).app().is_empty());

    let distinct = MidiMap::new([
        entry(channel, cc(7), LEVEL),
        entry(None, cc(7), CUTOFF),
        entry(Some(MidiChannel::of(4)), cc(7), CUTOFF),
    ]);
    s.set(target.to(distinct)).unwrap();
}

/// **The map is a saved value: `saved_values()` holds it and `set(&saved)`
/// after a change puts it back, and the translation takes it at the call.**
#[test]
fn the_midi_map_is_saved_and_restored_into_the_translation() {
    let (s, node, _fake) = hosting();
    let target = s.plugin_view(node).unwrap().midi_map();
    s.set(target.to(MidiMap::new(app_map()))).unwrap();
    let saved = s.saved_values().unwrap();
    assert!(
        saved.iter().any(|(held, _)| held.is(target)),
        "the saved values hold the map"
    );

    s.set(target.to(MidiMap::default())).unwrap();
    assert!(translation(&s, node).app().is_empty());

    s.set(&saved).unwrap();
    assert_eq!(s.get(target).unwrap().assignments(), app_map());
    assert_eq!(translation(&s, node).app(), app_map());
}

/// **A swap writes the incoming plugin's translation the held app map, once, and
/// the app's later writes follow the incoming node**; the outgoing node's
/// translation is no longer written.
#[test]
fn a_swap_gives_the_incoming_translation_the_held_map_once() {
    let (mut s, node, _fake) = hosting();
    let target = s.plugin_view(node).unwrap().midi_map();
    s.set(target.to(MidiMap::new(app_map()))).unwrap();
    let outgoing = translation(&s, node);

    let (_incoming_fake, loaded) = declaring();
    let incoming_handle = load_fake(&s, &loaded);
    let (controls, _) = tutti_plugin_host::PluginControls::new(
        tutti_units::Samples::new(0),
        tutti_plugin_types::PluginTail::default(),
        SampleRate::DEFAULT,
    );
    let incoming = (*controls).clone();
    assert!(incoming.midi_translation().app().is_empty());
    let _ = s.graph.plugins.get_mut(&node).unwrap().replace(
        incoming_handle,
        incoming.clone(),
        tutti_plugin_types::PluginRef::file("other.clap"),
        crate::plugin::Hosted::InProcess,
    );
    assert_eq!(incoming.midi_translation().app(), app_map());

    let later = vec![entry(None, cc(7), LEVEL)];
    s.set(target.to(MidiMap::new(later.clone()))).unwrap();
    assert_eq!(incoming.midi_translation().app(), later);
    assert_eq!(
        outgoing.app(),
        app_map(),
        "the outgoing node is not written"
    );
}

/// **A watcher sees the set**, with the map as its new base.
#[test]
fn a_watcher_sees_a_set_midi_map() {
    let (s, node, _fake) = hosting();
    let target = s.plugin_view(node).unwrap().midi_map();
    let mut watcher = s.watch(target).unwrap();
    assert!(watcher.changes().unwrap().is_none());
    s.set(target.to(MidiMap::new(app_map()))).unwrap();
    let change = watcher.changes().unwrap().expect("the set is a change");
    assert_eq!(change.value.assignments(), app_map());
}

/// **`effective` lets an app entry replace the declared entry on the same
/// channel and source, and passes the other declared entries**: declared
/// survivors first in their order, then the app's.
#[test]
fn effective_replaces_a_declared_entry_per_channel_and_source() {
    let ch = Some(MidiChannel::of(0));
    let declared = [
        entry(ch, cc(74), CUTOFF),
        entry(ch, cc(7), LEVEL),
        entry(None, cc(74), CUTOFF),
    ];
    let app = MidiMap::new([entry(ch, cc(74), LEVEL), entry(ch, cc(21), CUTOFF)]);
    let effective: Vec<_> = app.effective(&declared).collect();
    assert_eq!(
        effective,
        [
            entry(ch, cc(7), LEVEL),
            entry(None, cc(74), CUTOFF),
            entry(ch, cc(74), LEVEL),
            entry(ch, cc(21), CUTOFF),
        ]
    );
}

/// **A removed plugin has no MIDI map target**: the value went with the
/// plugin's slot.
#[test]
fn a_removed_plugin_has_no_midi_map_target() {
    let (mut s, node, _fake) = hosting();
    let target = s.plugin_view(node).unwrap().midi_map();
    s.graph.remove(node).expect("the node is removed");
    assert!(s.get(target).is_err());
    assert!(s.set(target.to(MidiMap::default())).is_err());
}

/// **A map's wire form is its entries, in order, and a list that names a channel
/// and source twice is not a map.**
#[cfg(feature = "serde")]
#[test]
fn a_midi_map_round_trips_its_entries_and_refuses_a_duplicate_on_the_wire() {
    let map = MidiMap::new(app_map());
    let wire = serde_json::to_string(&map).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<MidiAssignment>>(&wire).unwrap(),
        app_map(),
        "the wire form is the entry list"
    );
    assert_eq!(serde_json::from_str::<MidiMap>(&wire).unwrap(), map);

    let twice = serde_json::to_string(&[app_map()[0], app_map()[0]]).unwrap();
    assert!(serde_json::from_str::<MidiMap>(&twice).is_err());
}

/// **A plugin that re-declares its controller table is read again on the
/// update that hears it**: `assignments()` answers the new table, `effective`
/// lays the app's entries over it, the app sees `MidiMapChanged` once, and an
/// update with nothing new reports nothing.
#[test]
fn a_redeclared_table_replaces_the_declared_one_and_is_reported_once() {
    use crate::{PluginChange, SessionEvent};
    use tutti_plugin_types::PluginInvalidation;

    let (mut s, node, fake, invalidate) = hosting_reporting();
    assert!(s.plugin_view(node).unwrap().assignments().is_empty());

    let declared = vec![
        entry(Some(MidiChannel::of(0)), cc(74), CUTOFF),
        entry(None, cc(7), LEVEL),
    ];
    fake.declare_midi_map(&declared);
    invalidate.fire(PluginInvalidation::MidiMap);
    let out = super::update_raw(&mut s, Some(tutti_fixtures::main_thread()));
    let changed = out
        .iter()
        .filter(|e| {
            matches!(
                e,
                SessionEvent::Plugin(p) if matches!(p.change, PluginChange::MidiMapChanged)
            )
        })
        .count();
    assert_eq!(changed, 1);

    let view = s.plugin_view(node).unwrap();
    assert_eq!(view.assignments(), declared);
    let target = view.midi_map();
    s.set(target.to(MidiMap::new([entry(
        Some(MidiChannel::of(0)),
        cc(74),
        LEVEL,
    )])))
    .unwrap();
    let app = s.get(target).unwrap();
    let effective: Vec<_> = app
        .effective(s.plugin_view(node).unwrap().assignments())
        .collect();
    assert_eq!(
        effective,
        [
            entry(None, cc(7), LEVEL),
            entry(Some(MidiChannel::of(0)), cc(74), LEVEL),
        ]
    );

    let out = super::update_raw(&mut s, Some(tutti_fixtures::main_thread()));
    assert!(
        !out.iter().any(|e| matches!(e, SessionEvent::Plugin(_))),
        "{out:?}"
    );
}
