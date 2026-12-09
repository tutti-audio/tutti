//! The case a changed controller table is told by, and its oracle.

use super::{activated, main_thread, tick, tick_until};
use crate::spec::{self, Mode};
use crate::{Format, Hosting, Shell, select_table, set_mode};
use tutti_plugin_types::{Lifecycle, Loaded, MidiAssignment, PluginWiring};

/// A plugin's changed controller table reaches the app unasked: see
/// [`table_changes_reach_the_app`].
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: vst3.IMidiMapping.getMidiControllerAssignment, vst3.IComponentHandler.restartComponent, tutti.midimap.notice#1
pub fn a_changed_controller_table_reaches_the_app_unasked<F: Format, H: Hosting<F>>() {
    let mut loaded = H::load();
    set_mode::<F, _>(&mut H::loaded_shell(&mut loaded), Mode::Silent);
    table_changes_reach_the_app::<F, _>(loaded, |lifecycle, table| {
        let Lifecycle::Active { controller, .. } = lifecycle else {
            panic!("{}: the plugin is active", F::NAME);
        };
        let mut shell = H::shell(controller);
        select_table::<F, _>(&mut shell, table);
        // A served plugin's answer to this save follows what its server sent
        // before it, on the one ordered control connection.
        shell.save_project().expect("saves");
    });
}

/// A changed controller table reaches the app unasked, in either hosting: the
/// production driver ([`Lifecycle::drive`]) steps the plugin's request and
/// handles it, and the app then reads the notice it is told
/// ([`Notice::MidiMapChanged`](tutti_plugin_types::Notice::MidiMapChanged)) and the wiring. A restore that selects the second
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
fn table_changes_reach_the_app<F: Format, L: Loaded>(
    loaded: L,
    mut select: impl FnMut(&mut Lifecycle<L>, u32),
) {
    let main = main_thread();
    let (mut lifecycle, mut state, mut hand) = activated(loaded);
    for (table, changed) in [
        (spec::SECOND_TABLE_SELECTED, true),
        (spec::SECOND_TABLE_SELECTED, false),
        (0, true),
    ] {
        select(&mut lifecycle, table);
        let told = if changed && declared_table::<F>(table).is_some() {
            tick_until(
                "the table's change notice",
                &mut lifecycle,
                &mut state,
                &mut hand,
                |_, told| told,
            )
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
