//! The case a changed controller table is told by, and its oracle.

use super::main_thread;
use crate::spec::{self, Mode};
use crate::{BLOCK, Format, RATE, ThroughController, prepare, select_table, set_mode};
use tutti_buffers::FloatWidth;
use tutti_plugin_types::{
    Event, Hand, HostOp, Lifecycle, Loaded, MidiAssignment, Notice, PluginWiring, State,
};

/// A plugin's changed controller table reaches the app unasked, in-process: see
/// [`table_changes_reach_the_app`].
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: vst3.IMidiMapping.getMidiControllerAssignment, vst3.IComponentHandler.restartComponent, tutti.midimap.notice#1
pub fn a_changed_controller_table_reaches_the_app_unasked<F: Format>() {
    let mut loaded = F::load();
    set_mode::<F, _>(&mut loaded, Mode::Silent);
    table_changes_reach_the_app::<F, _>(loaded, |lifecycle, table| {
        let Lifecycle::Active { controller, .. } = lifecycle else {
            panic!("{}: the plugin is active", F::NAME);
        };
        select_table::<F, _>(&mut ThroughController(controller), table);
    });
}

/// How long a wait for the notice of a changed table is allowed to run: it only
/// guards a hang.
const NOTICE_HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

/// A changed controller table reaches the app unasked, in either hosting: the
/// production driver ([`Lifecycle::drive`]) steps the plugin's request and
/// handles it, and the app then reads the notice it is told
/// ([`Notice::MidiMapChanged`]) and the wiring. A restore that selects the second
/// table is told and reads the spec's second table; one that keeps the selection
/// is told nothing; the first table comes back the same way. A format with no
/// table ([`spec::MidiTables::Undeclared`]) is told nothing and reads none.
///
/// `select` restores a state selecting a table, through the hosting's shell and
/// returning once the plugin has answered it. A served plugin's notice arrives
/// after the answer, so a changed table is ticked for until it is told.
///
/// # Panics
///
/// Panics when the notice or the wiring disagrees with the spec.
pub fn table_changes_reach_the_app<F: Format, L: Loaded>(
    loaded: L,
    mut select: impl FnMut(&mut Lifecycle<L>, u32),
) {
    let main = main_thread();
    let mut hand = Hand::local();
    let mut lifecycle = Lifecycle::new(loaded);
    let mut state = Lifecycle::<L>::initial_state();
    // The host's idle pass, as the plugin node's pump runs it: what the plugin
    // asked for is stepped as a request, then the tick.
    let tick = |lifecycle: &mut Lifecycle<L>, state: &mut State, hand: &mut Hand<_>| {
        let mut told = false;
        let mut asked = Vec::new();
        lifecycle
            .driven()
            .expect("a plugin")
            .take_requests(main, &mut asked);
        for event in asked.into_iter().map(Event::Request).chain([Event::Tick]) {
            let next = std::mem::replace(state, Lifecycle::<L>::initial_state());
            *state = lifecycle.drive(next, event, hand, main, |notice| {
                told |= matches!(notice, Notice::MidiMapChanged);
            });
        }
        told
    };
    state = lifecycle.drive(
        state,
        Event::Op(HostOp::Activate(prepare(RATE, BLOCK, FloatWidth::F32))),
        &mut hand,
        main,
        |_| {},
    );
    // What the setup raised is not the witness.
    tick(&mut lifecycle, &mut state, &mut hand);
    for (table, changed) in [
        (spec::SECOND_TABLE_SELECTED, true),
        (spec::SECOND_TABLE_SELECTED, false),
        (0, true),
    ] {
        select(&mut lifecycle, table);
        let told = if changed && declared_table::<F>(table).is_some() {
            tutti_fixtures::wait_until("the table's change notice", NOTICE_HANG_GUARD, || {
                tick(&mut lifecycle, &mut state, &mut hand)
            });
            true
        } else {
            tick(&mut lifecycle, &mut state, &mut hand)
        };
        let wiring = lifecycle.driven().expect("a plugin").wiring(main);
        assert_table_change::<F>(table, changed, told, &wiring);
    }
}

/// What the app reads after a restore selected `table`, which `changed` the
/// selection or kept it: told of a changed map exactly when it changed and the
/// format declares tables, then the wiring's assignments are the spec's table for
/// the selection.
fn assert_table_change<F: Format>(table: u32, changed: bool, told: bool, wiring: &PluginWiring) {
    let declared = declared_table::<F>(table);
    assert_eq!(
        told,
        changed && declared.is_some(),
        "{}: the app is told the map changed by the restore that changed the table and by no other (selected {table}, changed {changed})",
        F::NAME
    );
    assert_eq!(
        wiring.assignments,
        declared.unwrap_or(&[]),
        "{}: the table the app reads after selecting {table}",
        F::NAME
    );
}

/// The table the spec says `F` declares once `table` is selected, or `None`
/// where the format declares none.
fn declared_table<F: Format>(table: u32) -> Option<&'static [MidiAssignment]> {
    match F::SURFACE.midi_tables {
        spec::MidiTables::Undeclared => None,
        spec::MidiTables::Declared { first, second } => {
            Some(if table == 0 { first } else { second })
        }
    }
}
