use tutti_units::{Feedback, Mix};

use super::*;

fn controls(room: f64, damp: f64) -> FreeverbControls {
    FreeverbControls {
        room: Mix::clamped(room),
        damp: Mix::clamped(damp),
    }
}

/// The scalings are Jezar's: the comb loop gain is `room * 0.28 + 0.7` and the damping
/// `damp * 0.4`, so the General MIDI room (0.5, 0.5) is a loop gain of 0.84 and a damping of
/// 0.2, and the ends of the range are 0.7 to 0.98 and 0 to 0.4.
#[test]
fn the_scalings_are_freeverbs() {
    let gm = FreeverbControls::GENERAL_MIDI;
    assert_eq!(gm, FreeverbControls::default());
    assert!((gm.feedback().get() - 0.84).abs() < 1e-15);
    assert!((gm.damping() - 0.2).abs() < 1e-15);
    assert!((controls(0.0, 0.0).feedback().get() - 0.7).abs() < 1e-15);
    assert!((controls(1.0, 1.0).feedback().get() - 0.98).abs() < 1e-15);
    assert_eq!(controls(0.0, 0.0).damping(), 0.0);
    assert!((controls(1.0, 1.0).damping() - 0.4).abs() < 1e-15);
}

/// Every control a [`Mix`] can hold gives a loop under the stable bound, whatever `from_raw`
/// was handed: a value past an end lands on it.
#[test]
fn every_control_is_within_the_stable_loop() {
    assert_eq!(
        controls(9.0, -2.0).feedback(),
        controls(1.0, 0.0).feedback()
    );
    assert_eq!(controls(9.0, -2.0).damping(), 0.0);
    for room in [
        -1e30f64,
        -1.0,
        0.0,
        0.3,
        1.0,
        5.0,
        1e30,
        f64::NAN,
        f64::INFINITY,
    ] {
        let g = controls(room, 0.5).feedback();
        assert!(
            g >= Feedback::of(0.7) && g <= Feedback::of(0.98),
            "room {room}: {g:?}"
        );
    }
}
