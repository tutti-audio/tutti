//! Song Position Pointer as a value of time (M1 p.30).

use tutti_midi_protocol::song_position;
use tutti_ump::U14;
use tutti_units::Beat;

/// M1 p.30: a Song Position Pointer counts MIDI beats, each a sixteenth note,
/// so a quarter note is 4 and beat 2.0 is 8; it rounds to the nearest.
#[test]
fn a_song_position_counts_sixteenths_rounded_to_the_nearest() {
    let at = |beat: f64| song_position(Beat::new(beat)).map(U14::get);
    assert_eq!(at(0.0), Some(0));
    assert_eq!(at(2.0), Some(8));
    assert_eq!(at(0.37), Some(1));
    assert_eq!(at(0.38), Some(2));
}

/// The pointer is 14 bits, 0 to 16383 sixteenths: the first and the last fit.
#[test]
fn a_song_position_is_some_at_both_edges_of_the_field() {
    assert_eq!(song_position(Beat::new(0.0)), Some(U14::of(0)));
    assert_eq!(song_position(Beat::new(16_383.0 / 4.0)), Some(U14::MAX));
    assert_eq!(U14::MAX.get(), 16_383);
}

/// A beat the 14-bit field cannot hold has no pointer: past the last
/// sixteenth, before the start, NaN and infinite, none clamped.
#[test]
fn a_song_position_is_none_past_the_field_before_zero_and_for_nan() {
    assert_eq!(song_position(Beat::new(4096.0)), None);
    assert_eq!(song_position(Beat::new(16_384.0 / 4.0 - 0.01)), None);
    assert_eq!(song_position(Beat::new(1.0e9)), None);
    assert_eq!(song_position(Beat::new(-3.0)), None);
    assert_eq!(song_position(Beat::new(-0.01)), None);
    assert_eq!(song_position(Beat::new(f64::NAN)), None);
    assert_eq!(song_position(Beat::new(f64::INFINITY)), None);
    assert_eq!(song_position(Beat::new(f64::NEG_INFINITY)), None);
}
