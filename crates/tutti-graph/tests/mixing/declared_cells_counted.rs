//! A counted param whose length is a required config field (`#[param(Kind, count = ..)]`
//! on a `Vec`): its rows, initials, driven reads, fork and the caps `new` refuses.

use std::fmt::Debug;
use std::marker::PhantomData;
use std::sync::Arc;

use tutti_buffers::{ChannelLayout, Float};
use tutti_graph::testing::param_in;
use tutti_graph::{
    Editor, EventOutputPort, Executor, OutputPort, PortSource, testing as common,
    testing::WireDeclared,
};
use tutti_graph_node::{
    Cx, Io, MAX_PARAM_PORTS, Node, NodeConfig, NodeControls, NodeKey, ParamInput, ParamNode,
    ParamSet, Params, Prepare, SetError, Shape, Status,
};
use tutti_units::{Amplitude, Db, Hz, Mix, UnitAddr, UnitParam};

use crate::steps::Steps;
use common::prepare;

/// `-(count - index)` dB: count 2 gives `[-2, -1]`, count 3 gives `[-3, -2, -1]`.
fn threshold(index: usize, count: usize) -> Db {
    Db::new(index as f64 - count as f64)
}

/// `1000 * (index + 1) / count` Hz: count 2 gives `[500, 1000]`.
fn crossover(index: usize, count: usize) -> Hz {
    Hz::new(1_000.0 * (index + 1) as f64 / count as f64)
}

fn dry(_: usize, _: usize) -> Mix {
    Mix::DRY
}

/// Two counted port params of one `u16` count, outputs one per threshold.
#[derive(Clone)]
pub struct Banked {
    cells: BankedCells,
}

#[derive(Clone, Debug, Params)]
#[params(node = Banked, cells = BankedCells)]
pub struct BankedConfig {
    #[required]
    bands: u16,
    #[param(Threshold, count = bands, default = threshold)]
    thresholds: Vec<Db>,
    #[param(Cutoff, count = bands, default = crossover)]
    crossovers: Vec<Hz>,
}

impl From<BankedConfig> for Banked {
    fn from(config: BankedConfig) -> Self {
        Self {
            cells: BankedCells::from_config(&config),
        }
    }
}

impl Node for Banked {
    fn shape(&self) -> Shape {
        let outputs =
            u16::try_from(self.cells.thresholds.len()).expect("a count the config bounds");
        Shape::source_unassigned(ChannelLayout::from_count(outputs))
            .param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for (i, cell) in self.cells.thresholds.iter().enumerate() {
            let input = self.declared_param_at::<{ UnitParam::Threshold as u16 }, _>(&io, i as u8);
            match input {
                ParamInput::Base => io.output(i).fill(cell.load().get() as f32),
                ParamInput::Frames { narrow: v, .. } | ParamInput::Smoothing { narrow: v, .. } => {
                    io.output(i).copy_from_slice(v);
                }
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

fn threshold_at(i: u8) -> UnitAddr {
    UnitAddr::new(UnitParam::Threshold, i)
}

fn crossover_at(i: u8) -> UnitAddr {
    UnitAddr::new(UnitParam::Cutoff, i)
}

/// Each sized row is at `(kind, i)` for `i` in `0..count`, the first field's rows before the
/// second's.
#[test]
fn rows_sit_at_each_index_of_each_field_in_field_order() {
    let node = Banked::from(BankedConfig::new(3_u8));
    let expected: Vec<UnitAddr> = (0..3)
        .map(threshold_at)
        .chain((0..3).map(crossover_at))
        .collect();
    assert_eq!(node.declared_ports().as_slice(), expected);
    assert_eq!(node.param_set().params().count(), 6);
}

/// A default is a function of the index and the count, and the config's initials list each.
#[test]
fn initials_are_the_default_at_each_index_and_count() {
    let initials = |bands: u8| BankedConfig::new(bands).initials().params().to_vec();
    assert_eq!(
        initials(2),
        [
            (threshold_at(0), -2.0),
            (threshold_at(1), -1.0),
            (crossover_at(0), 500.0),
            (crossover_at(1), 1_000.0),
        ]
    );
    assert_eq!(
        initials(3)[..3],
        [
            (threshold_at(0), -3.0),
            (threshold_at(1), -2.0),
            (threshold_at(2), -1.0)
        ]
    );
}

/// A count is structure: configs of two counts differ, and the cells hold the defaults.
#[test]
fn the_count_is_structure_and_the_cells_hold_the_defaults() {
    assert!(!NodeConfig::<f32>::same_structure(
        &BankedConfig::new(2_u8),
        &BankedConfig::new(3_u8)
    ));
    assert!(NodeConfig::<f32>::same_structure(
        &BankedConfig::new(2_u8),
        &BankedConfig::new(2_u8)
    ));
    let node = Banked::from(BankedConfig::new(2_u8));
    assert_eq!(node.cells.crossovers[0].load(), Hz::new(500.0));
    assert_eq!(node.cells.crossovers[1].load(), Hz::new(1_000.0));
}

const NODE: NodeKey = NodeKey(1);
const SRC: NodeKey = NodeKey(2);

/// A read of index `i` follows the lane driven into `(Threshold, i)` and no other.
#[test]
fn a_read_at_an_index_follows_its_own_row() {
    let node = Banked::from(BankedConfig::new(3_u8));
    let (mut ed, mut exec): (Editor, Executor) = Editor::new(prepare(64));
    ed.insert(NODE, "banked", node);
    ed.insert(
        SRC,
        "steps",
        tutti_graph_node::ForkByClone(Steps {
            to: vec![(threshold_at(1), 7.0)],
        }),
    );
    ed.wire_declared_outputs(
        (0..3)
            .map(|port| PortSource::Node(OutputPort::new(NODE, port)))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    ed.connect_param(
        param_in(NODE, threshold_at(1)),
        EventOutputPort::new(SRC, 0),
    )
    .unwrap();
    ed.commit().expect("commits");
    exec.apply_pending();
    let outs = common::block(&mut exec, 64, 3);
    ed.collect();
    assert!(outs[0].iter().all(|&x| x == -3.0), "index 0 keeps its base");
    assert!(
        outs[1].iter().all(|&x| x == 7.0),
        "index 1 follows its lane"
    );
    assert!(outs[2].iter().all(|&x| x == -1.0), "index 2 keeps its base");
}

/// A fork's cells hold the values at the fork and share nothing with the original's.
#[test]
fn a_fork_shares_no_cell_with_the_original() {
    let node = Banked::from(BankedConfig::new(2_u8));
    node.cells.thresholds[0].store(Db::new(-40.0));
    let fork = ParamNode::<f32>::fork_fresh(&node);
    assert_eq!(fork.cells.thresholds[0].load(), Db::new(-40.0));
    node.cells.thresholds[0].store(Db::new(-5.0));
    fork.cells.thresholds[1].store(Db::new(-6.0));
    assert_eq!(fork.cells.thresholds[0].load(), Db::new(-40.0));
    assert_eq!(node.cells.thresholds[1].load(), Db::new(-1.0));
}

/// Two counted port rows whose counts sum past the node's port cap are refused at `new`.
#[test]
#[should_panic(expected = "its modulatable params are 34, but a node has at most 32")]
fn counted_port_rows_past_the_node_total_are_refused_at_new() {
    let _ = BankedConfig::new(17_u8);
}

/// Two counted port rows that together fill the node's ports build.
#[test]
fn counted_port_rows_filling_the_node_total_build() {
    let node = Banked::from(BankedConfig::new(MAX_PARAM_PORTS as u8 / 2));
    assert_eq!(node.declared_ports().as_slice().len(), MAX_PARAM_PORTS);
}

/// One counted port row; only its config and cells are built.
#[derive(Clone)]
pub struct Wide {
    cells: WideCells,
}

/// One counted set-only row; only its config and cells are built.
#[derive(Clone)]
pub struct SetOnly {
    cells: SetCells,
}

/// One counted port row.
#[derive(Clone, Debug, Params)]
#[params(node = Wide, cells = WideCells)]
pub struct WideConfig {
    #[required]
    bands: u16,
    #[param(Threshold, count = bands, default = threshold)]
    thresholds: Vec<Db>,
}

/// One counted set-only row.
#[derive(Clone, Debug, Params)]
#[params(node = SetOnly, cells = SetCells)]
pub struct SetConfig {
    #[required]
    bands: u16,
    #[param(Wet, set, count = bands, default = dry)]
    mixes: Vec<Mix>,
}

#[test]
fn a_port_row_at_the_port_cap_builds() {
    let cells = WideCells::from_config(&WideConfig::new(32_u16));
    assert_eq!(cells.detached().thresholds.len(), MAX_PARAM_PORTS);
}

#[test]
#[should_panic(expected = "`bands` is 33, but `thresholds` takes 1 to 32 indices")]
fn a_port_row_past_the_port_cap_is_refused_at_new() {
    let _ = WideConfig::new(33_u16);
}

#[test]
fn a_set_only_row_at_the_index_bound_builds() {
    let cells = SetCells::from_config(&SetConfig::new(256_u16));
    assert_eq!(cells.mixes.len(), 256);
}

#[test]
#[should_panic(expected = "`bands` is 257, but `mixes` takes 1 to 256 indices")]
fn a_set_only_row_past_the_index_bound_is_refused_at_new() {
    let _ = SetConfig::new(257_u16);
}

#[test]
#[should_panic(expected = "`bands` is 0, but `mixes` takes 1 to 256 indices")]
fn a_count_of_zero_is_refused_at_new() {
    let _ = SetConfig::new(0_u16);
}

/// A node over the float `F`, made from a config over some other type `S`: the cells are no
/// generic of either.
#[derive(Clone)]
pub struct Tagged<F: Float> {
    cells: TaggedCells,
    float: PhantomData<fn() -> F>,
}

#[derive(Clone, Debug, Params)]
#[params(node = Tagged<F>, cells = TaggedCells, node_generics(F: Float))]
pub struct TaggedConfig<S: Copy + Debug + Send + Sync + 'static> {
    #[option(default = PhantomData)]
    tag: PhantomData<S>,
    #[param(Volume, default = Amplitude::UNITY)]
    gain: Amplitude,
}

impl<F: Float, S: Copy + Debug + Send + Sync + 'static> From<TaggedConfig<S>> for Tagged<F> {
    fn from(config: TaggedConfig<S>) -> Self {
        Self {
            cells: TaggedCells::from_config::<S>(&config),
            float: PhantomData,
        }
    }
}

impl<F: Float> Node<F> for Tagged<F> {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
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

/// A config over a generic its node lacks builds a node at either float from one non-generic
/// cells struct, its param at its default or the chained value.
#[test]
fn a_config_over_a_generic_the_node_lacks_builds_at_both_floats() {
    let cells: TaggedCells = TaggedCells::from_config::<u8>(&TaggedConfig::<u8>::new());
    assert_eq!(cells.gain.load(), Amplitude::UNITY);

    let narrow = Tagged::<f32>::from(TaggedConfig::<u8>::new());
    assert_eq!(narrow.param_set().get(UnitParam::Volume), Some(1.0));
    let wide = Tagged::<f64>::from(TaggedConfig::<char>::new().gain(Amplitude::new(0.5)));
    assert_eq!(wide.param_set().get(UnitParam::Volume), Some(0.5));
    assert!(NodeConfig::<f64>::same_structure(
        &TaggedConfig::<char>::new(),
        &TaggedConfig::<char>::new().gain(Amplitude::new(0.25)),
    ));
}

/// A node with a bypass per band: counted stepped rows, no port.
#[derive(Clone)]
pub struct Switches {
    cells: SwitchCells,
}

fn off(_: usize, _: usize) -> bool {
    false
}

#[derive(Clone, Debug, Params)]
#[params(node = Switches, cells = SwitchCells)]
pub struct SwitchConfig {
    #[required]
    bands: u8,
    #[param(Bypass, stepped, count = bands, default = off)]
    bypass: Vec<bool>,
}

impl From<SwitchConfig> for Switches {
    fn from(config: SwitchConfig) -> Self {
        Self {
            cells: SwitchCells::from_config(&config),
        }
    }
}

impl Node for Switches {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Modified
    }
    fn reset(&mut self) {}
}

fn bypass_at(i: u8) -> UnitAddr {
    UnitAddr::new(UnitParam::Bypass, i)
}

/// A counted stepped row has a cell at `(kind, i)` for each index, no port, and each cell
/// lands a whole step only: a fraction is refused by name and writes nothing.
#[test]
fn a_counted_stepped_row_writes_a_whole_step_at_each_index() {
    let node = Switches::from(SwitchConfig::new(3_u8));
    assert!(node.declared_ports().as_slice().is_empty());
    let set = node.param_set();
    assert_eq!(set.params().count(), 3);
    assert_eq!(set.set(bypass_at(1), 1.0), Ok(()));
    assert!(node.cells.bypass[1].get());
    assert!(!node.cells.bypass[0].get() && !node.cells.bypass[2].get());
    assert_eq!(
        set.set(bypass_at(2), 0.7),
        Err(SetError::Refused {
            param: bypass_at(2),
            value: 0.7
        })
    );
    assert!(!node.cells.bypass[2].get());
    assert_eq!(
        SwitchConfig::new(2_u8).initials().params().to_vec(),
        [(bypass_at(0), 0.0), (bypass_at(1), 0.0)]
    );
    let fork = ParamNode::<f32>::fork_fresh(&node);
    node.cells.bypass[1].set(false);
    assert!(fork.cells.bypass[1].get(), "a fork's writers are its own");
}

/// A count is a row's own expression over the required fields: `bands - 1` crossovers.
#[derive(Clone)]
pub struct Cut {
    cells: CutCells,
}

#[derive(Clone, Debug, Params)]
#[params(node = Cut, cells = CutCells)]
pub struct CutConfig {
    #[required]
    bands: u8,
    #[param(Cutoff, count = usize::from(bands) - 1, default = crossover)]
    cuts: Vec<Hz>,
}

#[test]
fn a_count_expression_gives_one_row_less_than_its_field() {
    let cells = CutCells::from_config(&CutConfig::new(4_u8));
    assert_eq!(cells.cuts.len(), 3);
    assert_eq!(cells.cuts[2].load(), Hz::new(1_000.0));
}

#[test]
#[should_panic(expected = "`usize::from(bands) - 1` is 0, but `cuts` takes 1 to 32 indices")]
fn a_count_expression_of_zero_is_refused_at_new() {
    let _ = CutConfig::new(1_u8);
}

#[test]
#[should_panic(expected = "`usize::from(bands) - 1` is 39, but `cuts` takes 1 to 32 indices")]
fn a_count_expression_past_the_port_cap_is_refused_at_new() {
    let _ = CutConfig::new(40_u8);
}

/// The controls a node hands out beside its `ParamSet`.
#[derive(Clone)]
pub struct Metered {
    cells: MeteredCells,
    seen: Arc<()>,
}

#[derive(Clone, Debug, Params)]
#[params(node = Metered, cells = MeteredCells, controls = MeterView)]
pub struct MeteredConfig {
    #[param(Volume, default = Amplitude::UNITY)]
    gain: Amplitude,
}

pub struct MeterView {
    params: ParamSet,
    seen: Arc<()>,
}

impl NodeControls<Metered> for MeterView {
    fn from_node(params: ParamSet, node: &Metered) -> Self {
        Self {
            params,
            seen: Arc::clone(&node.seen),
        }
    }
}

impl Node for Metered {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, _: Io<'_>) -> Status {
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// An insertion returns the controls type the config names, built from the node's own handle
/// and its params.
#[test]
fn insertion_returns_the_controls_built_from_the_node() {
    let seen = Arc::new(());
    let node = Metered {
        cells: MeteredCells::from_config(&MeteredConfig::new()),
        seen: Arc::clone(&seen),
    };
    let (mut ed, _exec): (Editor, Executor) = Editor::new(prepare(64));
    let inserted = ed.insert(NODE, "metered", node);
    let controls: MeterView = inserted.controls;
    assert!(Arc::ptr_eq(&controls.seen, &seen), "the node's own handle");
    assert_eq!(controls.params.get(UnitParam::Volume), Some(1.0));
    assert_eq!(controls.params.set(UnitParam::Volume, 0.5), Ok(()));
}
