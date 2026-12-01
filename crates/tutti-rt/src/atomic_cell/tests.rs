use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
enum Mode {
    Off,
    Preroll,
    Always = 7,
}
atomic_word!(Mode {
    Off,
    Preroll,
    Always
});

/// A word is the variant's discriminant, and every variant decodes back.
#[test]
fn every_variant_round_trips_through_its_discriminant() {
    for (mode, word) in [(Mode::Off, 0), (Mode::Preroll, 1), (Mode::Always, 7)] {
        assert_eq!(mode.to_word(), word);
        assert_eq!(Mode::from_word(word), Some(mode));
    }
}

/// A word that is no variant's discriminant is refused: the gap between
/// explicit discriminants and the words past the last.
#[test]
fn a_word_no_variant_encodes_is_refused() {
    for word in [2, 6, 8, 255, 256, u64::MAX] {
        assert_eq!(Mode::from_word(word), None, "word {word}");
    }
}

/// A cell returns the last value set, for each variant in turn.
#[test]
fn a_get_returns_the_last_set() {
    let cell = AtomicCell::new(Mode::Preroll);
    assert_eq!(cell.load(), Mode::Preroll);
    for mode in [Mode::Always, Mode::Off, Mode::Always] {
        cell.store(mode);
        assert_eq!(cell.load(), mode);
    }
}

/// A `AtomicWord` whose decode refuses its own encoding is caught at the
/// write that would have stored the word.
#[test]
#[should_panic(expected = "refuses the word")]
fn a_broken_encoding_is_refused_at_the_write() {
    #[derive(Clone, Copy)]
    struct Broken;
    impl AtomicWord for Broken {
        fn to_word(self) -> u64 {
            1
        }
        fn from_word(_: u64) -> Option<Self> {
            None
        }
    }
    let _ = AtomicCell::new(Broken);
}

/// `swap` returns the value it replaced and leaves the new one.
#[test]
fn swap_returns_the_replaced_value() {
    let cell = AtomicCell::new([0u32, 0]);
    cell.store([7, 8]);
    assert_eq!(cell.swap([0, 0]), [7, 8]);
    assert_eq!(cell.load(), [0, 0]);
    assert_eq!(cell.swap([1, 2]), [0, 0]);
    assert_eq!(cell.load(), [1, 2]);
}

/// A pair keeps both halves apart, at the extremes of each.
#[test]
fn a_pair_of_words_round_trips_both_halves() {
    for pair in [[0, 0], [u32::MAX, 0], [0, u32::MAX], [1, u32::MAX - 1]] {
        let cell = AtomicCell::new(pair);
        assert_eq!(cell.load(), pair);
    }
    assert_eq!([1u32, 2].to_word(), 1 | 2 << 32);
}

/// An integer is its own word, and a word past its range decodes to `None`.
#[test]
fn an_integer_is_its_own_word_and_a_wider_word_is_refused() {
    assert_eq!(AtomicCell::new(0xA5u8).load(), 0xA5);
    assert_eq!(AtomicCell::new(0xBEEFu16).load(), 0xBEEF);
    assert_eq!(AtomicCell::new(u32::MAX).load(), u32::MAX);
    assert_eq!(AtomicCell::new(u64::MAX - 1).load(), u64::MAX - 1);
    assert_eq!(u8::from_word(256), None);
    assert_eq!(u16::from_word(1 << 16), None);
    assert_eq!(u32::from_word(1 << 32), None);
}

/// A `bool` is `0` or `1`, and any other word decodes to `None`.
#[test]
fn a_bool_is_zero_or_one() {
    let flag = AtomicCell::new(false);
    flag.store(true);
    assert!(flag.load());
    assert_eq!(bool::from_word(2), None);
}

/// A pending rate is taken once and the latest parked wins.
#[test]
fn a_pending_rate_is_taken_once_and_the_latest_wins() {
    let cell = AtomicCell::new(None);
    assert_eq!(cell.swap(None), None, "a new cell is empty");
    cell.store(Some(SampleRate::SR_44K1));
    cell.store(Some(SampleRate::SR_48K));
    assert_eq!(cell.swap(None), Some(SampleRate::SR_48K));
    assert_eq!(cell.swap(None), None, "a take empties the cell");
}

/// A rate loads what was stored and `swap` answers the old one; a word that is
/// no rate is refused.
#[test]
fn a_rate_loads_what_was_stored_and_swap_answers_the_old_one() {
    let cell = AtomicCell::new(SampleRate::SR_44K1);
    assert_eq!(cell.load(), SampleRate::SR_44K1);
    cell.store(SampleRate::SR_96K);
    assert_eq!(cell.swap(SampleRate::SR_48K), SampleRate::SR_96K);
    assert_eq!(cell.load(), SampleRate::SR_48K);
    assert_eq!(SampleRate::from_word(0), None);
    assert_eq!(SampleRate::from_word((-1.0f64).to_bits()), None);
}

/// An optional beat survives the word for every finite beat, zero and negatives
/// included, and `None` is a word no finite beat has.
#[test]
fn an_optional_beat_round_trips_and_none_is_no_beat() {
    let cell = AtomicCell::new(None::<Beat>);
    assert_eq!(cell.load(), None);
    for raw in [0.0, -0.0, -3.5, 1.0e-300, 1.0e12] {
        let beat = Beat::new(raw);
        cell.store(Some(beat));
        assert_eq!(cell.load(), Some(beat));
    }
    assert_eq!(<Option<Beat>>::from_word(f64::NAN.to_bits()), None);
    assert_eq!(<Option<Beat>>::from_word(f64::INFINITY.to_bits()), None);
}

/// Both `f64` units round-trip through the cell bit for bit: a value `f32` cannot
/// hold, an hour's position at 48 kHz plus a fraction, and a `NaN` whose payload
/// bits survive.
#[test]
fn an_f64_unit_round_trips_its_bits() {
    use tutti_units::{ReadRate, SamplePosition};
    let nan = f64::from_bits(0x7ff8_0000_dead_beef);
    assert!(nan.is_nan());

    let cell = AtomicCell::new(ReadRate::UNITY);
    for want in [1.0 + f64::EPSILON, 0.1, 17.4, nan] {
        cell.store(ReadRate::new(want));
        assert_eq!(cell.load().get().to_bits(), want.to_bits(), "{want}");
    }
    assert_eq!(
        AtomicCell::new(ReadRate::new(nan)).load().get().to_bits(),
        nan.to_bits()
    );
    let cell = AtomicCell::new(SamplePosition::new(0.0));
    for want in [172_800_000.0 + 0.25, 1.0 / 3.0, -0.0, nan] {
        cell.store(SamplePosition::new(want));
        assert_eq!(cell.load().get().to_bits(), want.to_bits(), "{want}");
    }
}

/// Every listed unit decodes the word of its own value, and the by-kind `f64` is its raw.
#[test]
fn every_listed_unit_round_trips_by_word_and_by_cell() {
    fn check<U: AtomicWord + std::fmt::Debug + PartialEq>(value: U, raw: f64) {
        assert_eq!(U::from_word(value.to_word()), Some(value));
        assert_eq!(value.to_cell().to_bits(), raw.to_bits());
        assert_eq!(U::from_cell(raw), Some(value));
    }
    check(Amplitude::new(0.5), 0.5);
    check(Bipolar::of(-0.25), -0.25);
    check(Hz::new(440.0), 440.0);
    check(PlaybackRate::of(1.5), 1.5);
    check(ReadRate::new(-2.0), -2.0);
    check(SamplePosition::new(-0.0), -0.0);
    check(Seconds::new(0.125), 0.125);
    check(SrcRatio::new(48_000.0 / 44_100.0), 48_000.0 / 44_100.0);
}

/// A range-checked unit refuses a word or an `f64` outside its range, and a `NaN`,
/// where an unranged unit keeps every word.
#[test]
fn a_range_checked_unit_refuses_a_value_outside_its_range() {
    for raw in [2.0, -1.0000001, f64::NAN, f64::INFINITY] {
        assert_eq!(Bipolar::from_word(raw.to_bits()), None, "{raw}");
        assert_eq!(Bipolar::from_cell(raw), None, "{raw}");
    }
    for raw in [8.0, 0.0, f64::NAN] {
        assert_eq!(PlaybackRate::from_word(raw.to_bits()), None, "{raw}");
        assert_eq!(PlaybackRate::from_cell(raw), None, "{raw}");
    }
    assert_eq!(Bipolar::from_cell(1.0), Some(Bipolar::MAX));
    let nan = f64::from_bits(0x7ff8_0000_dead_beef);
    assert_eq!(
        Hz::from_cell(nan).map(|hz| hz.get().to_bits()),
        Some(nan.to_bits())
    );
}

/// A unit whose `from_raw` does not check, and whose `new` does.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Narrow(f64);

impl Unit for Narrow {
    type Raw = f64;
    fn from_raw(v: f64) -> Self {
        Self(v)
    }
    fn to_raw(self) -> f64 {
        self.0
    }
}

impl Narrow {
    fn new(raw: f64) -> Option<Self> {
        (0.0..=1.0).contains(&raw).then_some(Self(raw))
    }
}
word_of_unit!(unranged: ; ranged: Narrow);

/// A write of a value outside a ranged unit's range, built through the unchecked
/// `from_raw`, panics at the control-side write, naming the type.
#[test]
#[should_panic(expected = "Narrow")]
fn a_store_outside_a_ranged_units_range_panics_at_the_write() {
    AtomicCell::new(Narrow(0.5)).store(Narrow::from_raw(2.0));
}

/// An enum word crosses by-kind as its step index: each valid index gives its step, and
/// a fraction, a negative, a `NaN`, an infinity or an index past the last step is refused.
#[test]
fn a_step_index_is_exact_and_a_bad_one_is_refused() {
    for (mode, index) in [(Mode::Off, 0.0), (Mode::Preroll, 1.0), (Mode::Always, 7.0)] {
        assert_eq!(mode.to_cell(), index);
        assert_eq!(Mode::from_cell(index), Some(mode));
    }
    for bad in [0.5, -1.0, f64::NAN, f64::INFINITY, 2.0, 8.0, 2f64.powi(60)] {
        assert_eq!(Mode::from_cell(bad), None, "{bad}");
    }
    assert_eq!(bool::from_cell(1.0), Some(true));
    assert_eq!(bool::from_cell(2.0), None);
}
