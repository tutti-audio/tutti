//! The config `#[derive(Params)]` writes: generic over the graph float, plain
//! `options` with a default, and the derives an author puts beside it.

use std::sync::Arc;

use tutti_buffers::{ChannelLayout, Float};
use tutti_graph::testing as common;
use tutti_graph::testing::prepare;
use tutti_graph_node::NodeKey;
use tutti_graph_node::{Cx, HasParam, Io, Node, ParamNode, Params, Prepare, Shape, Status};

const NODE: NodeKey = NodeKey(1);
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

/// A config in one module and its node in a sibling: the derive's cells, constructors and
/// `declared_*` methods reach across them, a node names its fork with `fork =`, and a
/// `#[published_group]` declares the cells its controls hold.
mod grouped {
    pub(crate) mod config {
        use std::sync::Arc;

        use tutti_buffers::Float;
        use tutti_graph_node::{
            HasPublished, Initials, NodeParts, Params, PublishedGroup, PublishedKind,
        };
        use tutti_units::Hz;

        use super::node::{LevelControls, Levelled};

        /// The published level's kind.
        pub(crate) enum LevelKind {}

        impl PublishedKind for LevelKind {
            type Value = u32;
        }

        impl<F: Float> HasPublished<LevelKind> for Levelled<F> {}

        /// The group: one published value the node's controls hold.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub(crate) struct Levels(pub(crate) u32);

        impl<F: Float> PublishedGroup<F> for Levels {
            type Controls = LevelControls;

            fn initials(&self, initials: Initials) -> Initials {
                initials.published::<LevelKind>(self.0)
            }

            fn declare(parts: NodeParts<LevelControls, F>) -> NodeParts<LevelControls, F> {
                let cell = Arc::new(parts.controls.level.clone());
                parts.published::<Levelled<F>, LevelKind>(cell)
            }
        }

        #[derive(Clone, Debug, Params)]
        #[params(
            node = Levelled<F>,
            cells = LevelledCells,
            controls = LevelControls,
            fork = Levelled::<F>::fork_source,
            node_generics(F: Float),
        )]
        pub(crate) struct LevelledConfig {
            #[param(Cutoff, default = Hz::new(1_000.0))]
            cutoff: Hz,
            #[option(default = 0)]
            seed: u8,
            #[published_group]
            levels: Levels,
        }

        impl<F: Float> From<LevelledConfig> for Levelled<F> {
            fn from(config: LevelledConfig) -> Self {
                Self::over(
                    tutti_rt::Publisher::new(config.levels.0),
                    LevelledCells::from_config(&config),
                )
            }
        }
    }

    pub(crate) mod node {
        use std::marker::PhantomData;

        use tutti_buffers::{ChannelLayout, Float};
        use tutti_graph_node::{
            Cx, ForkCause, ForkSource, Forked, Io, Node, NodeControls, ParamSet, Prepare,
            RenderMode, Shape, Status,
        };
        use tutti_rt::{Mutex, Publisher, Reader};

        use super::config::LevelledCells;

        /// Two outputs: the level it lends and the cutoff cell it holds. It owns its level only
        /// until its controls take it.
        pub(crate) struct Levelled<F: Float> {
            pub(crate) cells: LevelledCells,
            held: Mutex<Option<Publisher<u32>>>,
            reader: Reader<u32>,
            float: PhantomData<fn() -> F>,
        }

        /// The controls: the level's writer, taken from the node.
        pub(crate) struct LevelControls {
            pub(crate) params: ParamSet,
            pub(crate) level: Publisher<u32>,
        }

        impl<F: Float> NodeControls<Levelled<F>> for LevelControls {
            fn from_node(params: ParamSet, node: &Levelled<F>) -> Self {
                let level = node
                    .held
                    .lock()
                    .take()
                    .expect("the controls are built once");
                Self { params, level }
            }
        }

        /// A fork starts from the level the live cell holds when it is taken.
        struct LevelFork {
            level: Publisher<u32>,
            cells: LevelledCells,
        }

        impl<F: Float> ForkSource<F> for LevelFork {
            fn fork(&self, _: RenderMode) -> Result<Forked<F>, ForkCause> {
                let level = Publisher::new(*self.level.current());
                Ok(Forked::new(Box::new(Levelled::<F>::over(
                    level,
                    self.cells.detached(),
                ))))
            }
        }

        impl<F: Float> Levelled<F> {
            pub(crate) fn over(level: Publisher<u32>, cells: LevelledCells) -> Self {
                Self {
                    cells,
                    reader: level.reader(),
                    held: Mutex::new(Some(level)),
                    float: PhantomData,
                }
            }

            /// Runs before the controls take the level: a fork source holds a copy of it.
            pub(crate) fn fork_source(&self) -> Option<Box<dyn ForkSource<F>>> {
                let level = self
                    .held
                    .lock()
                    .clone()
                    .expect("the fork source is made before the controls take the level");
                Some(Box::new(LevelFork {
                    level,
                    cells: self.cells.clone(),
                }))
            }
        }

        impl<F: Float> Node<F> for Levelled<F> {
            fn shape(&self) -> Shape {
                Shape::source_unassigned(ChannelLayout::STEREO).param_ports(self.declared_ports())
            }
            fn prepare(&mut self, _: &Prepare) {}
            fn process(&mut self, _: &Cx<'_>, mut io: Io<'_, F>) -> Status {
                io.output(0)
                    .fill(F::from_f64(f64::from(*self.reader.lend())));
                io.output(1)
                    .fill(F::from_f64(self.cells.cutoff.load().get()));
                Status::Modified
            }
            fn reset(&mut self) {}
            fn param_base(&self, port: usize) -> Option<f64> {
                self.declared_base(port)
            }
        }
    }
}

use grouped::config::{LevelKind, LevelledConfig, Levels};
use grouped::node::Levelled;

/// A group's initials come from the group, and its value is no structure: two configs that
/// differ only in the group are the same node, and a different option is another.
#[test]
fn a_published_group_gives_initials_and_no_structure() {
    use tutti_graph_node::{Initials, NodeConfig};
    let config = LevelledConfig::new(Levels(3));
    assert_eq!(
        NodeConfig::<f32>::initials(&config).published_values(),
        Initials::new().published::<LevelKind>(3).published_values()
    );
    assert!(NodeConfig::<f32>::same_structure(
        &config,
        &LevelledConfig::new(Levels(9))
    ));
    assert!(!NodeConfig::<f32>::same_structure(
        &config,
        &LevelledConfig::new(Levels(3)).seed(1)
    ));
}

/// The parts of a node that names its fork carry the group's cell as a published entry the
/// node adopts, declared over the controls that took the level.
#[test]
fn a_groups_parts_carry_its_entry_adopted_once() {
    use tutti_graph_node::IntoNode;
    let node = Levelled::<f32>::from(LevelledConfig::new(Levels(3)));
    let parts = IntoNode::<f32>::into_parts(node);
    assert_eq!(parts.published.len(), 1);
    assert_eq!(parts.adopted.len(), 1);
    assert!(parts.published[0].cell::<LevelKind>().is_some());
    assert!(parts.fork.is_some());
    assert_eq!(*parts.controls.level.current(), 3);
}

/// A fork reads the group's cell at the value it holds when the fork is taken, not the value
/// the node was built with, and its cell is its own afterwards.
#[test]
fn a_fork_reads_the_groups_cell_as_it_is_now() {
    use tutti_graph::{
        Editor, Executor, ForkTarget, OutputPort, PortSource, testing::WireDeclared,
    };
    let (mut ed, mut exec): (Editor, Executor) = Editor::new(prepare(64));
    let controls = ed
        .insert(
            NODE,
            "levelled",
            Levelled::<f32>::from(LevelledConfig::new(Levels(3))),
        )
        .controls;
    ed.wire_declared_outputs(
        (0..2)
            .map(|port| PortSource::Node(OutputPort::new(NODE, port)))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    ed.commit().expect("commits");
    exec.apply_pending();
    assert_eq!(controls.params.get(UnitParam::Cutoff), Some(1_000.0));
    controls.level.publish(9);
    let (mut fork_ed, mut fork_exec) = ed.fork(ForkTarget::MainOutput, prepare(64)).expect("forks");
    controls.level.publish(1);
    let fork = common::block(&mut fork_exec, 64, 2);
    assert!(
        fork[0].iter().all(|&x| x == 9.0),
        "the fork holds the level at the fork"
    );
    assert!(fork[1].iter().all(|&x| x == 1_000.0), "and the cutoff");
    fork_ed.collect();
    let live = common::block(&mut exec, 64, 2);
    assert!(live[0].iter().all(|&x| x == 1.0), "the live node moved on");
}
