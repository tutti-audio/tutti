//! The plugin node's controller map, through the real node over the fake
//! plugin: a mapped controller moves its parameter by the analytic figure and
//! is taken out of the plugin's MIDI, an unmapped message is not.

use std::sync::Arc;

use tutti_fixtures::{main_thread, midi};
use tutti_graph_node::{Event, Node, Offset};
use tutti_node_contract::Direct;
use tutti_plugin_types::fake::{Call, FakeLoaded, FakePlugin};
use tutti_plugin_types::{
    Control, Driven, Loaded, MaxBlock, MidiAssignment, MidiMapApplied, MidiSource, Prepare, Request,
};
use tutti_tempo::TempoMap;
use tutti_timeline::TempoReader;
use tutti_ump::{CCNumber, MidiChannel, U7};
use tutti_units::{Bpm, Messages, ParamId, SampleRate, Samples};

use super::client::PluginNode;
use super::instance::Instance;
use crate::{MidiTranslation, client_over};
use tutti_rt::Mutex;

const SR: SampleRate = SampleRate::SR_48K;
const BLOCK: usize = 64;
const LEVEL: ParamId = ParamId::new(1);
const OTHER: ParamId = ParamId::new(2);

fn tempo() -> TempoReader {
    TempoReader::fixed(Arc::new(
        TempoMap::constant(Bpm::of(120.0)).expect("a tempo"),
    ))
}

fn cc74(param: ParamId) -> MidiAssignment {
    MidiAssignment {
        channel: Some(MidiChannel::of(0)),
        source: MidiSource::ControlChange(U7::of(74)),
        param,
    }
}

/// A node over a fake declaring parameters 1 and 2 and the controller table
/// `declared`, built as an out-of-process node is: over an activated plugin, never
/// pumped.
fn rig(
    declared: &[MidiAssignment],
) -> (
    FakePlugin,
    Direct<PluginNode<FakeLoaded>>,
    Arc<Mutex<Instance<FakeLoaded>>>,
    MidiTranslation,
) {
    rig_answering(declared, MidiMapApplied::Host)
}

/// [`rig`], the plugin's wiring saying `applied` applies its declared table.
fn rig_answering(
    declared: &[MidiAssignment],
    applied: MidiMapApplied,
) -> (
    FakePlugin,
    Direct<PluginNode<FakeLoaded>>,
    Arc<Mutex<Instance<FakeLoaded>>>,
    MidiTranslation,
) {
    let (fake, loaded) = FakePlugin::new();
    fake.declare(&[(LEVEL, false), (OTHER, false)]);
    fake.declare_midi_map(declared);
    fake.apply_midi_map(applied);
    let main = main_thread();
    let wiring = loaded.wiring(main);
    let descriptor = loaded.info().clone();
    let prepare = Prepare::new(SR, MaxBlock::new(Samples::new(BLOCK)).expect("a block"));
    let Ok(activation) = loaded.activate(main, prepare) else {
        panic!("the fake activates");
    };
    let client = client_over::<FakeLoaded, f32>(
        activation,
        prepare,
        descriptor,
        &wiring,
        [LEVEL, OTHER],
        0,
        None,
    )
    .expect("the fake is narrow");
    let inner = Arc::clone(&client.inner);
    let slot = client.midi_translation();
    slot.install();
    let unit = Direct::new(client.bind(tempo()), SR, BLOCK);
    (fake, unit, inner, slot)
}

/// The node's event input fed `events`, one block rendered.
fn block(unit: &mut Direct<PluginNode<FakeLoaded>>, events: &[(usize, tutti_ump::Ump)]) {
    let port = unit.node.shape().event_input(0).expect("an event input");
    let events: Vec<Event> = events
        .iter()
        .map(|&(frame, ump)| Event::midi(Offset::of(Samples::new(frame), Samples::new(BLOCK)), ump))
        .collect();
    unit.events(port, &events);
    unit.block();
}

fn params(fake: &FakePlugin) -> Vec<(ParamId, f64)> {
    fake.calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::BlockParam(id, value) => Some((id, value.get())),
            _ => None,
        })
        .collect()
}

fn midi_seen(fake: &FakePlugin) -> usize {
    fake.calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::BlockMidi(n) => Some(n),
            _ => None,
        })
        .sum()
}

fn cc(channel: u8, controller: CCNumber, word: u32) -> tutti_ump::Ump {
    midi::cc(MidiChannel::of(channel), controller, word)
}

/// **A controller the plugin declared moves its parameter by the controller's
/// value over the 32-bit full scale, and the plugin is not also sent it as MIDI**,
/// from the first block of a node that was never pumped (an export's fork);
/// a controller and a note nothing maps reach the plugin as MIDI.
#[test]
fn a_declared_controller_moves_its_parameter_and_leaves_the_plugins_midi() {
    let (fake, mut unit, _inner, _slot) = rig(&[cc74(LEVEL)]);
    let word = 0x4000_0000_u32;
    block(
        &mut unit,
        &[
            (5, cc(0, CCNumber::BRIGHTNESS, word)),
            (6, cc(0, CCNumber::MOD_WHEEL, word)),
            (7, midi::note_on(MidiChannel::of(0), 60, 100)),
        ],
    );
    assert_eq!(
        params(&fake),
        [(LEVEL, f64::from(word) / f64::from(u32::MAX))]
    );
    assert_eq!(midi_seen(&fake), 2, "the mod wheel and the note remain");
}

/// **An app entry written to the translation replaces the declared one for its
/// channel and message and the node follows from its next block**, and the
/// declared one is the node's again once the app's entries are emptied.
#[test]
fn the_apps_entry_replaces_the_declared_one_from_the_next_block() {
    let (fake, mut unit, _inner, slot) = rig(&[cc74(LEVEL)]);
    slot.write_app(&[cc74(OTHER)]);
    let word = u32::MAX;
    block(&mut unit, &[(0, cc(0, CCNumber::BRIGHTNESS, word))]);
    assert_eq!(params(&fake), [(OTHER, 1.0)]);

    fake.clear_calls();
    slot.write_app(&[]);
    block(&mut unit, &[(0, cc(0, CCNumber::BRIGHTNESS, word))]);
    assert_eq!(params(&fake), [(LEVEL, 1.0)]);
}

/// **A plugin whose wiring says it applies its own declared table has it left to
/// itself.**
#[test]
fn a_plugin_that_applies_its_own_table_is_not_translated() {
    let (fake, mut unit, _inner, _slot) = rig_answering(&[cc74(LEVEL)], MidiMapApplied::Plugin);
    block(&mut unit, &[(0, cc(0, CCNumber::BRIGHTNESS, u32::MAX))]);
    assert!(params(&fake).is_empty());
    assert_eq!(midi_seen(&fake), 1);
}

/// **A table the plugin re-declares (`kMidiCCAssignmentChanged`) is the node's
/// from the next tick.**
#[test]
fn a_redeclared_table_is_the_nodes_after_the_tick() {
    let (fake, mut unit, inner, _slot) = rig(&[cc74(LEVEL)]);
    fake.declare_midi_map(&[cc74(OTHER)]);
    assert!(Request::MidiCcAssignmentChanged.raise(fake.request_flags()));
    let changes = inner.lock().pump(main_thread());
    assert!(
        matches!(
            changes.reports.as_slice(),
            [tutti_plugin_types::PluginInvalidation::MidiMap]
        ),
        "the handle's subscribers are told once: {:?}",
        changes.reports
    );
    block(&mut unit, &[(0, cc(0, CCNumber::BRIGHTNESS, u32::MAX))]);
    assert_eq!(params(&fake), [(OTHER, 1.0)]);
}

/// **tutti.midimap.model#3 through the node: the unit's declared winner is left
/// to the unit.** Declared (channel 0, CC74) to `LEVEL` and applied by the plugin
/// (an AU), the app's (any channel, CC74) to `OTHER`: on channel 0 the node takes
/// nothing and the message reaches the unit, on channel 1 it drives `OTHER`; with
/// the declared table host-applied, channel 0 drives `LEVEL`.
///
/// Spec: tutti.midimap.model#3
#[test]
fn a_declared_winner_the_unit_applies_reaches_the_unit_and_the_apps_entry_takes_the_rest() {
    let any_channel_cc74 = MidiAssignment {
        channel: None,
        ..cc74(OTHER)
    };
    let (fake, mut unit, _inner, slot) = rig_answering(&[cc74(LEVEL)], MidiMapApplied::Plugin);
    slot.write_app(&[any_channel_cc74]);
    block(&mut unit, &[(0, cc(0, CCNumber::BRIGHTNESS, u32::MAX))]);
    assert!(params(&fake).is_empty(), "the unit's own row on channel 0");
    assert_eq!(midi_seen(&fake), 1, "the message reaches the unit");

    fake.clear_calls();
    block(&mut unit, &[(0, cc(1, CCNumber::BRIGHTNESS, u32::MAX))]);
    assert_eq!(params(&fake), [(OTHER, 1.0)]);
    assert_eq!(midi_seen(&fake), 0);

    let (fake, mut unit, _inner, slot) = rig(&[cc74(LEVEL)]);
    slot.write_app(&[any_channel_cc74]);
    block(&mut unit, &[(0, cc(0, CCNumber::BRIGHTNESS, u32::MAX))]);
    assert_eq!(params(&fake), [(LEVEL, 1.0)], "a host-applied table wins");
}

/// **A write is pending until a block a Processor ran takes its table**: it
/// stays pending with no block and applies after the first block (the second
/// write superseding the first).
///
/// Spec: tutti.midimap.set#4
#[test]
fn a_write_is_applied_once_a_block_with_a_processor_took_the_table() {
    let (_fake, mut unit, _inner, slot) = rig(&[]);
    let first = slot.write_app(&[cc74(LEVEL)]);
    let second = slot.write_app(&[cc74(OTHER)]);
    let (reached, entries) = slot.applied();
    assert!(!reached.has_reached(first), "no block has run");
    assert!(entries.is_empty());

    block(&mut unit, &[]);
    let (reached, entries) = slot.applied();
    assert!(reached.has_reached(first) && reached.has_reached(second));
    assert_eq!(
        entries,
        [cc74(OTHER)],
        "the second write superseded the first"
    );
}

/// **A successor that is built follows no reading until it is installed**: a
/// successor that is built and dropped (a swap the graph refused) leaves the
/// reading with the node that renders, applied after its next block and naming
/// the map it applies; one that is installed reads every write pending until a
/// block a Processor ran, which a block with no Processor does not give.
///
/// Spec: tutti.midimap.set#4
#[test]
fn a_successor_takes_the_reading_when_installed_and_not_when_built() {
    let (_fake, mut unit, _inner, slot) = rig(&[]);
    let first = slot.write_app(&[cc74(LEVEL)]);
    block(&mut unit, &[]);
    let second = slot.write_app(&[cc74(OTHER)]);

    let dropped = unit
        .node
        .client
        .rebinder(tempo())
        .prepare()
        .expect("a successor");
    drop(dropped);
    assert!(!slot.applied().0.has_reached(second), "not yet taken");
    assert_eq!(slot.applied().1, [cc74(LEVEL)], "what the node applies");
    block(&mut unit, &[]);
    let (reached, entries) = slot.applied();
    assert!(
        reached.has_reached(second),
        "the node in service still reads"
    );
    assert_eq!(entries, [cc74(OTHER)]);

    let third = slot.write_app(&[cc74(LEVEL)]);
    let (mut successor, _pending) = unit
        .node
        .client
        .rebinder(tempo())
        .prepare()
        .expect("a successor");
    assert!(successor.client.rt_unlent(), "no Processor yet");
    block(&mut unit, &[]);
    assert!(
        slot.applied().0.has_reached(third),
        "built, not yet installed: the node in service reads"
    );
    slot.install();
    let (reached, entries) = slot.applied();
    assert!(!reached.has_reached(first), "pending until its first block");
    assert!(entries.is_empty());
    let mut successor = Direct::new(successor, SR, BLOCK);
    block(&mut successor, &[]);
    assert!(
        !slot.applied().0.has_reached(third),
        "a block with no Processor loses its points"
    );
}

/// **A program change or polyphonic pressure a mapped entry names is counted
/// once per message and still reaches the plugin**; a mapped controller, an
/// unmapped message and a message of another group count nothing.
///
/// Spec: tutti.midimap.translate#3, tutti.midimap.counter#1
#[test]
fn a_message_the_host_cannot_translate_is_counted_and_reaches_the_plugin() {
    let (fake, mut unit, _inner, slot) = rig(&[]);
    slot.write_app(&[MidiAssignment {
        channel: None,
        source: MidiSource::ProgramChange,
        param: LEVEL,
    }]);
    let channel = MidiChannel::of(3);
    let program = midi::program_change(channel, 5, None);
    let poly = midi::poly_pressure(channel, 60, 1);
    let other_group = midi::program_change(
        tutti_ump::Address {
            group: tutti_ump::MidiGroup::of(1),
            channel,
        },
        5,
        None,
    );
    let note = midi::note_on(channel, 60, 100);
    block(
        &mut unit,
        &[
            (0, program),
            (1, program),
            (2, poly),
            (3, other_group),
            (4, note),
        ],
    );
    assert_eq!(
        slot.untranslatable(),
        Messages::new(2),
        "the program changes"
    );
    assert_eq!(midi_seen(&fake), 5, "every message reached the plugin");

    slot.write_app(&[cc74(LEVEL)]);
    block(
        &mut unit,
        &[(0, program), (1, cc(0, CCNumber::BRIGHTNESS, 1))],
    );
    assert_eq!(
        slot.untranslatable(),
        Messages::new(2),
        "no entry names one now"
    );
}
