use super::*;
use crate::atomic_word;
use tutti_units::{ReadRate, Seconds};

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
enum Mode {
    Off,
    On,
}
atomic_word!(Mode { Off, On });

/// A word reads back what was set, for a unit, a `bool` and an enum, through a reader
/// made before the set.
#[test]
fn a_word_reads_what_was_set() {
    let unit = LiveWriter::new(ReadRate::new(0.5));
    let reader = unit.reader();
    for rate in [ReadRate::new(2.0), ReadRate::new(-1.5), ReadRate::new(0.1)] {
        unit.set(rate);
        assert_eq!(reader.get(), rate);
        assert_eq!(unit.get(), rate);
    }

    let switch = LiveWriter::new(false);
    let reader = switch.reader();
    for on in [true, false, true] {
        switch.set(on);
        assert_eq!(reader.get(), on);
    }

    let mode = LiveWriter::new(Mode::Off);
    let reader = mode.reader();
    mode.set(Mode::On);
    assert_eq!(reader.get(), Mode::On);
}

/// A clone of a word writer writes the cell every reader, and every clone of a reader,
/// reads.
#[test]
fn a_cloned_word_writer_shares_its_cell() {
    let a = LiveWriter::new(Seconds::new(1.0));
    let b = a.clone();
    let reader = a.reader();
    let second = reader.clone();
    b.set(Seconds::new(2.5));
    assert_eq!(reader.get(), Seconds::new(2.5));
    assert_eq!(second.get(), Seconds::new(2.5));
    assert_eq!(a.get(), Seconds::new(2.5));
}

/// A fixed reader holds the value it was built with.
#[test]
fn a_fixed_reader_never_changes() {
    let reader = LiveReader::fixed(Mode::On);
    for _ in 0..3 {
        assert_eq!(reader.get(), Mode::On);
    }
}
