//! Host conformance of the report lane's rebuild: a rescan that changes the
//! declared parameters keeps, bounds and closes the unread edits, driven by a
//! real plugin across the real CLAP FFI. The fixture is `clap_params_state_conformance`'s.

use tutti_clap_host::ClapLoaded;
use tutti_clap_test_plugin::params_state::{ProbeParam, probe_params};
use tutti_plugin_types::{EditPasses, ParamEdit, RescanScope};
use tutti_units::ParamId;

use crate::support::active::Activate;
use crate::support::probe::{
    CUTOFF_QUARTER, OUT_GESTURE_BEGIN, OUT_GESTURE_END, OUT_PARAM_VALUE, Probe, drag, param,
    queue_drag, render_block, reported_by,
};
use crate::support::{ParamHole, main_thread};
/// Fills `loaded`'s report lane with changes of `param` until it refuses one,
/// then sends 152 more. Returns the number of changes sent.
fn overfill_lane(probe: &Probe, loaded: &mut ClapLoaded, param: &ProbeParam) -> u64 {
    let (mut sent, mut extra) = (0, 0);
    let before = EditPasses::dropped_reported_edits(loaded);
    while extra < 152 {
        assert!(sent < 1_000_000, "the lane never refused a change");
        extra += usize::from(EditPasses::dropped_reported_edits(loaded) > before);
        probe.queue_output(OUT_PARAM_VALUE, param.id, param.default);
        let _ = loaded.flush_params(main_thread(), Vec::new());
        sent += 1;
    }
    sent
}

/// A rescan that removes a parameter rebuilds the lane: the unread edits of the
/// parameters that remain are handed out first, in order, the edits of the
/// removed one are dropped and counted once, and the lane goes on over the
/// remaining ids.
///
/// Spec: tutti.params.edit#6
#[test]
fn a_rescan_that_removes_a_parameter_keeps_the_edits_of_the_others() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let (kept, removed) = (param(0), param(2));
    probe.queue_output(OUT_GESTURE_BEGIN, kept.id, 0.0);
    probe.queue_output(OUT_PARAM_VALUE, kept.id, CUTOFF_QUARTER);
    probe.queue_output(OUT_GESTURE_BEGIN, removed.id, 0.0);
    probe.queue_output(OUT_PARAM_VALUE, removed.id, removed.default);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    // The enumeration stops at index 2: the third parameter is gone.
    let _hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    probe.queue_output(OUT_GESTURE_END, kept.id, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    assert_eq!(
        EditPasses::dropped_reported_edits(&loaded),
        2,
        "the removed parameter's begin and change"
    );
    assert_eq!(reported_by(&mut loaded), drag(kept, 0.25));
    assert_eq!(
        EditPasses::dropped_reported_edits(&loaded),
        2,
        "counted once"
    );
}

/// A rescan that removes a parameter the app holds open ends its gesture, once:
/// the app is handed one `End` whether the plugin's own `End` was unread when
/// the lane was rebuilt (dropped, counted) or was flushed after it (refused as
/// undeclared, counted).
///
/// Spec: tutti.params.edit#1
fn removed_parameter_gesture_is_ended(end_before_rescan: bool) {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let removed = ParamId::new(param(2).id);
    probe.queue_output(OUT_GESTURE_BEGIN, removed.get(), 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    assert_eq!(reported_by(&mut loaded), [ParamEdit::Begin(removed)]);

    if end_before_rescan {
        probe.queue_output(OUT_GESTURE_END, removed.get(), 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }
    let _hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    if !end_before_rescan {
        probe.queue_output(OUT_GESTURE_END, removed.get(), 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }

    assert_eq!(reported_by(&mut loaded), [ParamEdit::End(removed)]);
    assert_eq!(reported_by(&mut loaded), [], "ended once");
    assert_eq!(EditPasses::dropped_reported_edits(&loaded), 1);
}

#[test]
fn a_rescan_ends_the_gesture_of_a_removed_parameter_whose_end_was_unread() {
    removed_parameter_gesture_is_ended(true);
}

#[test]
fn a_rescan_ends_the_gesture_of_a_removed_parameter_whose_end_came_after() {
    removed_parameter_gesture_is_ended(false);
}

/// A parameter whose gesture the app holds open, removed by one rescan and
/// declared again by the next, with no take between.
fn held_open_then_removed_then_redeclared() -> (Probe, ClapLoaded, ParamId) {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let held = ParamId::new(param(2).id);
    probe.queue_output(OUT_GESTURE_BEGIN, held.get(), 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    assert_eq!(reported_by(&mut loaded), [ParamEdit::Begin(held)]);

    let hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    drop(hole);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    (probe, loaded, held)
}

/// The `End` a rescan owes for a removed parameter survives a second rescan
/// that declares the parameter again before the app reads.
///
/// Spec: tutti.params.edit#1
#[test]
fn an_owed_end_survives_a_second_rescan_that_redeclares_the_parameter() {
    let (_probe, mut loaded, held) = held_open_then_removed_then_redeclared();

    assert_eq!(reported_by(&mut loaded), [ParamEdit::End(held)]);
    assert_eq!(reported_by(&mut loaded), [], "ended once");
}

/// An `End` owed for a removed parameter is older than the edits of the lane
/// built after it: a later rescan that keeps the parameter hands it out first.
///
/// Spec: tutti.params.edit#1
#[test]
fn an_owed_end_is_handed_out_before_a_later_gesture_of_the_redeclared_parameter() {
    let (probe, mut loaded, held) = held_open_then_removed_then_redeclared();
    probe.queue_output(OUT_GESTURE_BEGIN, held.get(), 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    let _hole = ParamHole::at(3);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);

    assert_eq!(
        reported_by(&mut loaded),
        [ParamEdit::End(held), ParamEdit::Begin(held)]
    );
}

/// The staged edits a rebuild keeps are bounded by one lane's room: rescans
/// that change the ids with no take between do not stack the overfilled lanes.
///
/// Spec: tutti.params.edit#6
#[test]
fn rescans_without_a_take_bound_the_staged_changes() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let dragged = param(0);
    let mut sent = overfill_lane(&probe, &mut loaded, dragged);
    let one = reported_by(&mut loaded).len() as u64;

    let mut holes = Vec::new();
    for round in 0..3 {
        sent += overfill_lane(&probe, &mut loaded, dragged);
        holes.push(ParamHole::at(3 - round));
        EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    }
    let delivered = reported_by(&mut loaded)
        .iter()
        .filter(|e| matches!(e, ParamEdit::Change { .. }))
        .count() as u64;
    let dropped = EditPasses::dropped_reported_edits(&loaded);

    assert!(delivered < 2 * one, "{delivered} staged against {one}");
    // Each rescan replays the latest value of the parameter once.
    assert!(
        (sent..=sent + 3).contains(&(one + delivered + dropped)),
        "delivered {} + dropped {dropped} against {sent} sent",
        one + delivered
    );
}

/// Whole gestures are all that bounding the staged edits drops past the
/// changes: begins and ends of a kept parameter still alternate, and the loss
/// is counted in pairs.
///
/// Spec: tutti.params.edit#1
#[test]
fn a_rebuild_drops_whole_gestures_past_the_staged_room() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let dragged = param(0);
    let id = ParamId::new(dragged.id);
    for _ in 0..2_000 {
        probe.queue_output(OUT_GESTURE_BEGIN, dragged.id, 0.0);
        probe.queue_output(OUT_GESTURE_END, dragged.id, 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }
    let _hole = ParamHole::at(3);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);

    let dropped = EditPasses::dropped_reported_edits(&loaded);
    assert!(
        dropped > 0 && dropped.is_multiple_of(2),
        "dropped {dropped}"
    );
    let mut open = false;
    for edit in reported_by(&mut loaded).iter().filter(|e| e.id() == id) {
        match edit {
            ParamEdit::Begin(_) => {
                assert!(!open, "no begin inside an open gesture");
                open = true;
            }
            ParamEdit::End(_) => {
                assert!(open, "no end without its begin");
                open = false;
            }
            ParamEdit::Change { .. } => {}
        }
    }
    assert!(!open);
}

/// A gesture the app holds open on a parameter that survives a rescan is still
/// ended when the new, full lane refuses its `End`.
///
/// Spec: tutti.params.edit#1
#[test]
fn a_gesture_open_across_a_rescan_is_ended_when_the_new_lane_refuses_its_end() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let (dragged, held) = (param(0), param(1));
    let held_id = ParamId::new(held.id);
    probe.queue_output(OUT_GESTURE_BEGIN, held.id, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    let mut seen = reported_by(&mut loaded);

    let _hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    overfill_lane(&probe, &mut loaded, dragged);
    for _ in 0..200 {
        probe.queue_output(OUT_GESTURE_BEGIN, dragged.id, 0.0);
        probe.queue_output(OUT_GESTURE_END, dragged.id, 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }
    probe.queue_output(OUT_GESTURE_END, held.id, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    seen.extend(reported_by(&mut loaded));

    let of_held: Vec<_> = seen.iter().filter(|e| e.id() == held_id).collect();
    assert_eq!(
        of_held,
        [&ParamEdit::Begin(held_id), &ParamEdit::End(held_id)]
    );
}

/// The edits of an id the lane does not declare are counted in
/// `dropped_reported_edits` while inactive, and the next activation's first
/// block does not report them as a fault.
///
/// Spec: tutti.params.edit#6
#[test]
fn an_undeclared_id_flushed_while_inactive_is_counted_not_faulted() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let ghost = 777;
    assert!(probe_params().iter().all(|p| p.id != ghost));
    probe.queue_output(OUT_GESTURE_BEGIN, ghost, 0.0);
    probe.queue_output(OUT_GESTURE_END, ghost, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    assert_eq!(
        EditPasses::dropped_reported_edits(&loaded),
        2,
        "counted where the flush sent them, with no take between"
    );

    let mut inst = loaded
        .activate_at::<f32>(48_000.0, 512)
        .map_err(|(_, e)| e)
        .expect("activates");
    let mut out = tutti_plugin_types::ProcessOutput::default();
    render_block(&mut inst, &mut out);
    assert_eq!(out.faults().iter().count(), 0, "not carried into the block");
}

/// A gesture whose end the full lane refused is still closed after a rescan
/// rebuilds the lane: the rebuild reads the old lane's repairs out with its
/// unread edits, so every begin the app is handed has its end, in order.
#[test]
fn a_rebuilt_lane_closes_a_gesture_whose_end_was_refused() {
    // Changes past the lane's change room, then gestures past any reserve.
    const GESTURES: usize = 200;
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let (dragged, held) = (param(0), param(1));
    overfill_lane(&probe, &mut loaded, dragged);
    // One gesture stays open across the others, so the lane fills on a begin.
    probe.queue_output(OUT_GESTURE_BEGIN, held.id, 0.0);
    for _ in 0..GESTURES {
        probe.queue_output(OUT_GESTURE_BEGIN, dragged.id, 0.0);
        probe.queue_output(OUT_GESTURE_END, dragged.id, 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }

    let _hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    probe.queue_output(OUT_GESTURE_END, held.id, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    let edits = reported_by(&mut loaded);
    for p in [dragged, held] {
        let id = ParamId::new(p.id);
        let mut open = false;
        for edit in edits.iter().filter(|e| e.id() == id) {
            match edit {
                ParamEdit::Begin(_) => {
                    assert!(!open, "no begin inside an open gesture");
                    open = true;
                }
                ParamEdit::End(_) => {
                    assert!(open, "no end without its begin");
                    open = false;
                }
                ParamEdit::Change { .. } => {}
            }
        }
        assert!(!open, "the last gesture of {} is closed", p.id);
    }
    assert!(edits.contains(&ParamEdit::End(ParamId::new(held.id))));
}

/// A rescan during an activation takes effect at the rejoin: a parameter the
/// rescan declared is reported once the instance is inactive again.
///
/// Spec: tutti.params.edit#6
#[test]
fn a_rescan_during_an_activation_takes_effect_at_the_rejoin() {
    let probe = Probe::acquire();
    let hole = ParamHole::at(2);
    let loaded = probe.load();
    let mut inst = loaded
        .activate_at::<f32>(48_000.0, 512)
        .map_err(|(_, e)| e)
        .expect("activates");
    drop(hole);
    EditPasses::rescan_parameters(inst.controller_mut(), main_thread(), RescanScope::Info);
    let mut loaded = inst.deactivate();

    let added = param(2);
    queue_drag(&probe, added, added.default);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    assert_eq!(
        reported_by(&mut loaded).len(),
        3,
        "the new parameter's drag"
    );
    assert_eq!(EditPasses::dropped_reported_edits(&loaded), 0);
}

/// Bounding the staged edits drops only superseded changes: the one value of a
/// parameter, older than a flood of another's, is still delivered.
///
/// Spec: tutti.params.edit#3
#[test]
fn a_rebuild_keeps_the_latest_value_of_each_parameter_past_the_staged_room() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let (flooded, once) = (param(0), param(1));
    probe.queue_output(OUT_PARAM_VALUE, once.id, once.default);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    overfill_lane(&probe, &mut loaded, flooded);
    for _ in 0..200 {
        probe.queue_output(OUT_GESTURE_BEGIN, flooded.id, 0.0);
        probe.queue_output(OUT_GESTURE_END, flooded.id, 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }
    let _hole = ParamHole::at(3);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);

    let id = ParamId::new(once.id);
    assert_eq!(
        reported_by(&mut loaded)
            .iter()
            .filter(|e| e.id() == id)
            .count(),
        1
    );
}
