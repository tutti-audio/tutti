//! A stepped param: the codec every `Stepped` type has as a `ParamValue`, a
//! stepped row of a `#[derive(Params)]` node reached through its `ParamSet`, and
//! the typed end of its cell.

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{
    Cx, DeclaredUnit, Io, LiveWriter, Node, NodeConfig, ParamNode, ParamSet, ParamValue, Params,
    Prepare, SetError, Shape, Status, Stepped,
};
use tutti_rt::RtScope;
use tutti_units::{DelaySync, Hz, KeyFilter, UnitAddr, UnitParam};

#[derive(Clone, Copy, Debug, PartialEq, Stepped)]
pub enum Wave {
    Sine,
    Saw,
    Square,
}

/// What every stepped type holds to: its steps round-trip, the decode holds at the
/// last step from `COUNT` on, and the cell reads saturate.
fn assert_codec<T: Stepped + std::fmt::Debug>(values: &[T]) {
    for &v in values {
        assert_eq!(T::from_step(v.step()), v);
        assert_eq!(T::from_cell(v.to_cell()), v);
        assert_eq!(T::from_cell_checked(v.to_cell()), Some(v));
    }
    let (first, last) = (T::from_step(0), T::from_step(T::COUNT - 1));
    assert_eq!(T::from_step(T::COUNT), last);
    assert_eq!(T::from_step(u32::MAX), last);
    assert_eq!(
        T::from_cell(-3.0),
        first,
        "below the first step holds at it"
    );
    assert_eq!(
        T::from_cell(f64::from(T::COUNT) + 98.0),
        last,
        "past the last holds at it"
    );
    assert_eq!(T::from_cell(f64::INFINITY), last);
    assert_eq!(T::from_cell(0.4), first, "the nearest step");
    assert_eq!(T::from_cell(f64::NAN), first, "a NaN read is step 0");
    for bad in [
        0.5,
        -1.0,
        f64::from(T::COUNT),
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert_eq!(T::from_cell_checked(bad), None, "{bad}");
    }
}

/// An enum's steps are its variants in declaration order.
#[test]
fn an_enum_is_stepped_in_declaration_order() {
    assert_codec(&[Wave::Sine, Wave::Saw, Wave::Square]);
    assert_eq!(Wave::COUNT, 3);
    assert_eq!(
        [Wave::Sine, Wave::Saw, Wave::Square].map(Stepped::step),
        [0, 1, 2]
    );
    assert_eq!(Wave::from_cell(1.4), Wave::Saw);
    assert_eq!(Wave::from_cell(1.6), Wave::Square);
}

/// The units' own enums are stepped in declaration order too: `DelaySync` and `KeyFilter` are
/// the steps of the `Sync` and `KeyFilter` params, the last holding past the end.
#[test]
fn the_unit_enums_are_stepped_in_declaration_order() {
    assert_codec(&[DelaySync::Free, DelaySync::Synced]);
    assert_eq!(DelaySync::COUNT, 2);
    assert_eq!(
        [DelaySync::Free, DelaySync::Synced].map(Stepped::step),
        [0, 1]
    );
    assert_codec(&[KeyFilter::Off, KeyFilter::HighPass, KeyFilter::BandPass]);
    assert_eq!(KeyFilter::COUNT, 3);
    assert_eq!(
        [KeyFilter::Off, KeyFilter::HighPass, KeyFilter::BandPass].map(Stepped::step),
        [0, 1, 2]
    );
    assert_eq!(KeyFilter::from_cell(1.6), KeyFilter::BandPass);
    assert_eq!(KeyFilter::from_cell_checked(0.5), None);
}

/// A `bool` has two steps and an integer word has all its values.
#[test]
fn a_bool_and_an_integer_word_are_stepped() {
    assert_codec(&[false, true]);
    assert_eq!(<bool as Stepped>::COUNT, 2);
    assert_codec(&[0_u8, 7, 255]);
    assert_eq!(<u8 as Stepped>::COUNT, 256);
    assert_codec(&[0_u16, 40_000, u16::MAX]);
    assert_eq!(<u16 as Stepped>::COUNT, 65_536);
}

/// A node with one of each kind of param and a stepped row of each kind.
#[derive(Clone)]
pub struct Voice {
    cells: VoiceCells,
}

#[derive(Clone, Debug, Params)]
#[params(node = Voice, cells = VoiceCells)]
pub struct VoiceConfig {
    #[param(Cutoff, default = Hz::new(1_000.0))]
    cutoff: Hz,
    #[param(Index, stepped, default = Wave::Saw)]
    wave: Wave,
    #[param(Bypass, stepped, default = false)]
    bypass: bool,
    #[param(Detune, stepped, default = 3)]
    voices: u8,
}

impl From<VoiceConfig> for Voice {
    fn from(config: VoiceConfig) -> Self {
        Self {
            cells: VoiceCells::from_config(&config),
        }
    }
}

impl Node for Voice {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let wave = self.cells.wave.get();
        io.output(0).fill(wave.step() as f32);
        Status::Modified
    }
    fn reset(&mut self) {}
}

fn addr(param: UnitParam) -> UnitAddr {
    param.into()
}

/// The set holds every row in field order, each in its declared unit; a stepped
/// row is addressable and no port.
#[test]
fn a_derived_node_declares_its_rows_in_field_order() {
    let voice = Voice::from(VoiceConfig::new());
    let set = voice.param_set();
    assert_eq!(
        set.params().collect::<Vec<_>>(),
        [
            UnitParam::Cutoff,
            UnitParam::Index,
            UnitParam::Bypass,
            UnitParam::Detune
        ]
        .map(addr)
    );
    assert_eq!(set.unit(UnitParam::Cutoff), Some(DeclaredUnit::of::<Hz>()));
    assert_eq!(set.unit(UnitParam::Index), Some(DeclaredUnit::of::<Wave>()));
    assert_eq!(
        set.unit(UnitParam::Bypass),
        Some(DeclaredUnit::of::<bool>())
    );
    assert_eq!(set.unit(UnitParam::Detune), Some(DeclaredUnit::of::<u8>()));
    assert_eq!(voice.declared_ports().as_slice(), [addr(UnitParam::Cutoff)]);
    assert_eq!(set.get(UnitParam::Index), Some(1.0));
    assert_eq!(set.get(UnitParam::Detune), Some(3.0));
}

/// `set` stores a whole step the row has and refuses the rest, leaving the cell.
#[test]
fn set_stores_a_whole_step_and_refuses_any_other_value() {
    let voice = Voice::from(VoiceConfig::new());
    let set = voice.param_set();
    assert_eq!(set.set(UnitParam::Index, 2.0), Ok(()));
    assert_eq!(voice.cells.wave.get(), Wave::Square);
    assert_eq!(set.get(UnitParam::Index), Some(2.0));
    for bad in [-1.0, f64::NAN, f64::INFINITY] {
        match set.set(UnitParam::Index, bad) {
            Err(SetError::Refused { param, value }) => {
                assert_eq!(param, addr(UnitParam::Index));
                assert_eq!(value.to_bits(), bad.to_bits());
            }
            other => panic!("{bad}: {other:?}"),
        }
        assert_eq!(set.get(UnitParam::Index), Some(2.0), "{bad} wrote nothing");
    }
    assert_eq!(set.set(UnitParam::Detune, 255.0), Ok(()));
    assert!(set.set(UnitParam::Detune, 256.0).is_err());
    assert_eq!(voice.cells.voices.get(), 255);
}

/// `set` refuses the step count and a fractional index by name, before any
/// decode, and leaves the cell as it was.
#[test]
fn set_refuses_the_step_count_and_a_fractional_index_leaving_the_cell() {
    let voice = Voice::from(VoiceConfig::new());
    let set = voice.param_set();
    for value in [f64::from(Wave::COUNT), 1.5] {
        assert_eq!(
            set.set(UnitParam::Index, value),
            Err(SetError::Refused {
                param: addr(UnitParam::Index),
                value
            })
        );
        assert_eq!(
            set.get(UnitParam::Index),
            Some(1.0),
            "{value} wrote nothing"
        );
        assert_eq!(voice.cells.wave.get(), Wave::Saw);
    }
}

/// The cell is the unchecked door: a raw 7.0 is stored and reads back as the last step.
#[test]
fn the_cell_answers_for_a_stepped_row_and_its_read_saturates() {
    let voice = Voice::from(VoiceConfig::new());
    let set = voice.param_set();
    let cell = set.cell(UnitParam::Index).expect("the row has a cell");
    cell.store(7.0, std::sync::atomic::Ordering::Release);
    assert_eq!(voice.cells.wave.get(), Wave::Square);
    assert_eq!(
        set.get(UnitParam::Index),
        Some(7.0),
        "the cell holds what was written"
    );
    let unit = set.unit(UnitParam::Index).expect("declared");
    let read = unit.value(7.0).downcast::<Wave>().expect("a `Wave`");
    assert_eq!(*read, Wave::Square);
}

/// A config's stepped initial is the value the cell starts at, and a value, not
/// structure: two configs differing in it make the same node.
#[test]
fn a_stepped_initial_is_a_value_in_the_config() {
    let base = VoiceConfig::new();
    let other = VoiceConfig::new().wave(Wave::Square).bypass(true);
    assert!(NodeConfig::<f32>::same_structure(&base, &other));
    let initial = |config: &VoiceConfig, param: UnitParam| {
        NodeConfig::<f32>::initials(config)
            .params()
            .iter()
            .find(|(a, _)| *a == addr(param))
            .map(|&(_, v)| v)
    };
    assert_eq!(initial(&base, UnitParam::Index), Some(1.0));
    assert_eq!(initial(&other, UnitParam::Index), Some(2.0));
    assert_eq!(initial(&other, UnitParam::Bypass), Some(1.0));
    let voice = Voice::from(other);
    assert!(voice.cells.bypass.get());
}

/// A fork starts from the step the cells hold and shares nothing with the node.
#[test]
fn a_fork_starts_from_the_current_step_and_owns_its_cell() {
    let voice = Voice::from(VoiceConfig::new());
    voice.cells.wave.set(Wave::Square);
    let fork = ParamNode::<f32>::fork_fresh(&voice);
    assert_eq!(fork.cells.wave.get(), Wave::Square);
    voice.cells.wave.set(Wave::Sine);
    assert_eq!(
        fork.cells.wave.get(),
        Wave::Square,
        "the fork's cell is its own"
    );
}

/// A clone of the writer shares its cell, a detached writer does not, and the cell
/// a `ParamSet` row holds is the writer's.
#[test]
fn a_writer_clone_shares_one_cell_and_a_detached_writer_does_not() {
    let writer = LiveWriter::new(Wave::Sine);
    let clone = writer.clone();
    writer.set(Wave::Saw);
    assert_eq!(clone.get(), Wave::Saw);
    clone.set(Wave::Square);
    assert_eq!(writer.get(), Wave::Square);
    let apart = writer.detached();
    writer.set(Wave::Sine);
    assert_eq!((apart.get(), clone.get()), (Wave::Square, Wave::Sine));
    // The cell a `ParamSet` row holds is this one.
    let set = ParamSet::builder()
        .param(DeclaredUnit::of::<Wave>(), UnitParam::Index, writer.cell())
        .build();
    assert_eq!(set.set(UnitParam::Index, 1.0), Ok(()));
    assert_eq!(writer.get(), Wave::Saw);
}

/// A read through the writer allocates and frees nothing inside a render's scope
/// (the area's allocator aborts the test otherwise).
#[test]
fn a_writer_read_allocates_nothing_in_a_render_scope() {
    let writer = LiveWriter::new(7_u8);
    let _inside = RtScope::enter();
    let sum: u32 = (0..1_000).map(|_| u32::from(writer.get())).sum();
    assert_eq!(sum, 7_000);
}
