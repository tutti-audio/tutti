//! The config `#[derive(Params)]` writes: generic over the graph float, plain
//! `options` with a default, and the derives an author puts beside it.

use std::sync::Arc;

use tutti_buffers::{ChannelLayout, Float};
use tutti_graph_node::{Cx, HasParam, Io, Node, ParamNode, Params, Prepare, Shape, Status};
use tutti_units::{Hz, Mix, UnitParam};

/// A node holding a table of the graph float, so its config and its cells
/// are generic over it.
#[derive(Clone)]
pub struct Table<F: Float> {
    table: Arc<[F]>,
    cells: TableCells<F>,
}

#[derive(Clone, Debug, Params)]
#[params(node = Table<F>, cells = TableCells)]
pub struct TableConfig<F: Float> {
    #[required]
    table: Arc<[F]>,
    #[param(Cutoff, default = Hz::new(1_000.0))]
    cutoff: Hz,
}

impl<F: Float> From<TableConfig<F>> for Table<F> {
    fn from(config: TableConfig<F>) -> Self {
        Self {
            cells: TableCells::from_config(&config),
            table: config.table,
        }
    }
}

impl<F: Float> Node<F> for Table<F> {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_, F>) -> Status {
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

/// A config generic over the float builds at either width, holds the table it
/// was given, and its cells read back the param's default.
#[test]
fn a_config_generic_over_the_float_builds_at_both_widths_and_reads_back_its_param() {
    let narrow = Table::<f32>::from(TableConfig::new(Arc::from([0.5_f32, 1.0])));
    assert_eq!(&*narrow.table, &[0.5_f32, 1.0]);
    assert_eq!(narrow.param_set().get(UnitParam::Cutoff), Some(1_000.0));

    let wide = Table::<f64>::from(TableConfig::new(Arc::from([0.25_f64])).cutoff(Hz::new(440.0)));
    assert_eq!(&*wide.table, &[0.25_f64]);
    assert_eq!(wide.param_set().get(UnitParam::Cutoff), Some(440.0));
}

/// A node with `options`: plain values with a default, no param.
#[derive(Clone)]
pub struct Seeded {
    seed: u64,
    voices: u8,
    cells: SeededCells,
}

#[derive(Clone, Debug, Params)]
#[params(node = Seeded, cells = SeededCells)]
pub struct SeededConfig {
    #[param(Wet, default = Mix::DRY)]
    wet: Mix,
    #[option(default = 0)]
    seed: u64,
    #[option(default = 32)]
    voices: u8,
}

impl From<SeededConfig> for Seeded {
    fn from(config: SeededConfig) -> Self {
        Self {
            seed: config.seed,
            voices: config.voices,
            cells: SeededCells::from_config(&config),
        }
    }
}

impl Node for Seeded {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

/// `Config::new()` holds each option's declared default, and a chained option
/// holds what it was given and leaves the others at their default.
#[test]
fn an_option_holds_its_default_until_its_chained_option_sets_it() {
    let default = Seeded::from(SeededConfig::new());
    assert_eq!((default.seed, default.voices), (0, 32));

    let set = Seeded::from(SeededConfig::new().seed(7));
    assert_eq!((set.seed, set.voices), (7, 32));
}

/// An option is not a param: it has no address, so the node's set holds only
/// the declared param.
#[test]
fn an_option_is_not_a_param() {
    let node = Seeded::from(SeededConfig::new().seed(7).voices(4));
    assert_eq!(node.param_set().params().count(), 1);
}

/// A config with a passed-through `#[derive(Copy, PartialEq)]`.
#[derive(Clone)]
pub struct Plain {
    cells: PlainCells,
}

#[derive(Clone, Copy, Debug, PartialEq, Params)]
#[params(node = Plain, cells = PlainCells)]
pub struct PlainConfig {
    #[param(Cutoff, default = Hz::new(1_000.0))]
    cutoff: Hz,
    #[param(Wet)]
    wet: Option<Mix>,
    #[option(default = 0)]
    seed: u64,
}

/// A derive written on the config reaches the struct: `Copy` copies it and
/// `PartialEq` tells two configs apart by every entry.
#[test]
fn a_derive_passed_to_the_config_makes_it_copy_and_comparable() {
    let config = PlainConfig::new().cutoff(Hz::new(500.0));
    let copy = config;
    assert!(config == copy);
    assert!(config != PlainConfig::new());
    assert!(PlainConfig::new() == PlainConfig::new());
    assert!(PlainConfig::new().seed(1) != PlainConfig::new());
    assert!(PlainConfig::new().wet(Some(Mix::WET)) != PlainConfig::new());
}

/// The unit a config states for the param kind `P`, which only compiles when the config
/// has that param.
fn unit_of<C: HasParam<P>, const P: u16>() -> std::any::TypeId
where
    C::Unit: 'static,
{
    std::any::TypeId::of::<C::Unit>()
}

/// A cells-form config states its node's params in the node's units, with no float to name:
/// `TableConfig` is generic over one, and `Cutoff` is `Hz` for every `F`.
#[test]
fn a_cells_config_states_its_params_unit_at_every_float() {
    const CUTOFF: u16 = UnitParam::Cutoff as u16;
    let hz = std::any::TypeId::of::<Hz>();
    assert_eq!(unit_of::<TableConfig<f32>, CUTOFF>(), hz);
    assert_eq!(unit_of::<TableConfig<f64>, CUTOFF>(), hz);
    assert_eq!(unit_of::<Table<f32>, CUTOFF>(), hz);
}

/// A config that keeps its own constructors: the derive writes the required-argument
/// one under the name `new =` gives, and a hand constructor builds through it.
#[derive(Clone)]
pub struct Checked {
    seed: u64,
    cells: CheckedCells,
}

#[derive(Clone, Debug, PartialEq, Params)]
#[params(node = Checked, cells = CheckedCells, new = from_seed)]
pub struct CheckedConfig {
    #[required]
    seed: u64,
    #[param(Cutoff, default = Hz::new(250.0))]
    cutoff: Hz,
}

/// The config's own fallible constructor: the one way a caller builds it.
#[derive(Debug, PartialEq)]
pub struct Odd;

impl CheckedConfig {
    pub fn new(seed: u64) -> Result<Self, Odd> {
        if seed % 2 == 1 {
            Err(Odd)
        } else {
            Ok(Self::from_seed(seed))
        }
    }
}

impl From<CheckedConfig> for Checked {
    fn from(config: CheckedConfig) -> Self {
        Self {
            seed: config.seed,
            cells: CheckedCells::from_config(&config),
        }
    }
}

/// A hand constructor builds through the derived one, so the seed it checked is the node's
/// and a param's default is the one its attribute states.
#[test]
fn a_hand_constructor_builds_through_the_derived_one_and_a_default_is_its_attribute() {
    assert_eq!(CheckedConfig::new(3), Err(Odd));
    let node = Checked::from(CheckedConfig::new(4).expect("an even seed"));
    assert_eq!(node.seed, 4);
    assert_eq!(node.declared_set().get(UnitParam::Cutoff), Some(250.0));
    let moved = CheckedConfig::new(4)
        .expect("an even seed")
        .cutoff(Hz::new(900.0));
    assert_eq!(
        Checked::from(moved).declared_set().get(UnitParam::Cutoff),
        Some(900.0)
    );
}
