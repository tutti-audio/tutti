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
    let mut reader = unit.reader();
    for rate in [ReadRate::new(2.0), ReadRate::new(-1.5), ReadRate::new(0.1)] {
        unit.set(rate);
        assert_eq!(reader.read(), rate);
        assert_eq!(reader.get(), rate);
        assert_eq!(unit.get(), rate);
    }

    let switch = LiveWriter::new(false);
    let mut reader = switch.reader();
    for on in [true, false, true] {
        switch.set(on);
        assert_eq!(reader.read(), on);
    }

    let mode = LiveWriter::new(Mode::Off);
    let mut reader = mode.reader();
    mode.set(Mode::On);
    assert_eq!(reader.read(), Mode::On);
}

/// A clone of a word writer writes the cell every reader, and every clone of a reader,
/// reads.
#[test]
fn a_cloned_word_writer_shares_its_cell() {
    let a = LiveWriter::new(Seconds::new(1.0));
    let b = a.clone();
    let mut reader = a.reader();
    let mut second = reader.clone();
    b.set(Seconds::new(2.5));
    assert_eq!(reader.read(), Seconds::new(2.5));
    assert_eq!(second.read(), Seconds::new(2.5));
    assert_eq!(a.get(), Seconds::new(2.5));
}

/// A fixed reader holds the value it was built with, and a copy read leaves it as it was.
#[test]
fn a_fixed_reader_never_changes() {
    let mut reader = LiveReader::<Mode>::fixed(Mode::On);
    for _ in 0..3 {
        assert_eq!(reader.read(), Mode::On);
    }
    let mut copy = reader.read();
    copy = if copy == Mode::On { Mode::Off } else { copy };
    assert_eq!(copy, Mode::Off);
    assert_eq!(reader.read(), Mode::On, "the read is a copy");
}
