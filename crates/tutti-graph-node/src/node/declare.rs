//! A node's params, declared once (`#[derive(Params)]`, or
//! [`declare_params!`](crate::declare_params) for `settings` and `published`
//! values), and the typed vocabulary they are declared in: [`ParamValue`],
//! [`Stepped`], [`HasParam`].
//!
//! A node with params says three things about them: which the graph may
//! modulate (its [`Shape`](crate::Shape)'s ports), which a host reaches by
//! address (its [`ParamSet`]), and what unit each is in (what a typed key
//! hands a caller). The declaration states them once, next to the node's
//! cells, and generates all three, so they cannot drift and the unit is
//! checked against the cell's own type.
//!
//! # `#[derive(Params)]`
//!
//! The derive is written on the node's config struct, whose fields are the
//! config's values, and `#[params(node = Node, cells = Cells)]` names the node
//! it builds and the cells struct it writes (`node_generics(F: Float)` gives the
//! node's own generics when they are not the config's). Each field takes one
//! attribute:
//!
//! - `#[param(Kind, default = ..)]`: a param addressed by the
//!   [`UnitParam`] `Kind`, whose value the field's type is: a unit, an
//!   `Option<unit>` (a param the node has only when the config gives a value; no
//!   `default`), or `[unit; N]` (`N` indices, each at `default`). A param is a port
//!   the graph may modulate; `set` makes it reachable by address only, and `whole`
//!   keeps the graph from smoothing its base (a node that smooths its own params,
//!   or one whose value cannot be interpolated).
//! - `#[param(Kind, stepped, default = ..)]`: a [`Stepped`] value (a `bool`, a
//!   `#[derive(Stepped)]` enum or an integer word) held as its step index in a
//!   [`LiveWriter`](crate::LiveWriter). It is reached by address and is no port.
//! - `#[required]`: a constructor argument, structure of the config.
//! - `#[option(default = ..)]`: a plain value with a default, structure of the
//!   config, no cell.
//!
//! It writes the cells struct (`from_config`, `detached`), the config's `new` and
//! one chained option per param and option, the node's `declared_*` methods, its
//! [`HasParam`] impls and those of the config, [`ParamNode`](crate::ParamNode),
//! [`IntoNode`] and [`NodeConfig`](crate::NodeConfig). The node holds a field `cells`
//! of the cells type and derives `Clone`; the config derives `Clone`.
//!
//! ```
//! use tutti_buffers::{ChannelLayout, Float};
//! use tutti_graph_node::{Cx, Io, Node, ParamNode, Params, Prepare, Shape, Status, Stepped};
//! use tutti_units::{Amplitude, Hz, UnitParam};
//!
//! #[derive(Clone, Copy, Debug, PartialEq, Stepped)]
//! pub enum Wave { Sine, Saw }
//!
//! #[derive(Clone)]
//! pub struct Tone<F: Float> {
//!     cells: ToneCells,
//!     float: std::marker::PhantomData<fn() -> F>,
//! }
//!
//! #[derive(Clone, Debug, Params)]
//! #[params(node = Tone<F>, cells = ToneCells, node_generics(F: Float))]
//! pub struct ToneConfig {
//!     #[param(Cutoff, default = Hz::new(440.0))]
//!     freq: Hz,
//!     #[param(Volume, default = Amplitude::UNITY)]
//!     level: Amplitude,
//!     #[param(Index, stepped, default = Wave::Sine)]
//!     wave: Wave,
//! }
//!
//! impl<F: Float> From<ToneConfig> for Tone<F> {
//!     fn from(config: ToneConfig) -> Self {
//!         Self { cells: ToneCells::from_config(&config), float: std::marker::PhantomData }
//!     }
//! }
//!
//! impl<F: Float> Node<F> for Tone<F> {
//!     fn shape(&self) -> Shape {
//!         Shape::source_unassigned(ChannelLayout::MONO)
//!             .param_ports(self.declared_ports())
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_, F>) -> Status {
//!         io.output(0).fill(F::from_unit(self.cells.level.load()));
//!         Status::Modified
//!     }
//!     fn reset(&mut self) {}
//!     fn param_base(&self, port: usize) -> Option<f64> {
//!         self.declared_base(port)
//!     }
//! }
//!
//! let tone = Tone::<f32>::from(ToneConfig::new().freq(Hz::new(880.0)));
//! let set = tone.param_set();
//! assert_eq!(set.get(UnitParam::Cutoff), Some(880.0));
//! assert_eq!(set.get(UnitParam::Volume), Some(1.0));
//! // A switch is its step index, and `set` refuses what is not a step.
//! assert_eq!(set.set(UnitParam::Index, 1.0), Ok(()));
//! assert_eq!(tone.cells.wave.get(), Wave::Saw);
//! assert!(set.set(UnitParam::Index, 0.5).is_err());
//! ```
//!
//! A config generic over the graph float, with a `required` value and an option:
//!
//! ```
//! use std::sync::Arc;
//! use tutti_buffers::{ChannelLayout, Float};
//! use tutti_graph_node::{Cx, Io, Node, ParamNode, Params, Prepare, Shape, Status};
//! use tutti_units::{Hz, UnitParam};
//!
//! #[derive(Clone)]
//! pub struct Table<F: Float> {
//!     table: Arc<[F]>,
//!     seed: u64,
//!     cells: TableCells<F>,
//! }
//!
//! #[derive(Clone, Debug, PartialEq, Params)]
//! #[params(node = Table<F>, cells = TableCells)]
//! pub struct TableConfig<F: Float> {
//!     #[required]
//!     table: Arc<[F]>,
//!     #[param(Cutoff, default = Hz::new(1_000.0))]
//!     cutoff: Hz,
//!     #[option(default = 0)]
//!     seed: u64,
//! }
//!
//! impl<F: Float> From<TableConfig<F>> for Table<F> {
//!     fn from(config: TableConfig<F>) -> Self {
//!         Self {
//!             cells: TableCells::from_config(&config),
//!             table: config.table,
//!             seed: config.seed,
//!         }
//!     }
//! }
//!
//! impl<F: Float> Node<F> for Table<F> {
//!     fn shape(&self) -> Shape {
//!         Shape::source_unassigned(ChannelLayout::MONO)
//!             .param_ports(self.declared_ports())
//!     }
//!     fn prepare(&mut self, _: &Prepare) {}
//!     fn process(&mut self, _: &Cx<'_>, _: Io<'_, F>) -> Status {
//!         Status::Modified
//!     }
//!     fn reset(&mut self) {}
//! }
//!
//! let table: Arc<[f64]> = Arc::from([0.5, 1.0]);
//! let config = TableConfig::new(Arc::clone(&table)).seed(7);
//! assert!(config == TableConfig::new(Arc::clone(&table)).seed(7));
//! assert!(config != TableConfig::new(table));
//! let node = Table::<f64>::from(config);
//! assert_eq!(node.seed, 7);
//! assert_eq!(node.param_set().get(UnitParam::Cutoff), Some(1_000.0));
//! ```
//!
//! A counted param is never an `Option`: `[Option<Db>; 2]` does not compile.
//!
//! ```compile_fail
//! use tutti_graph_node::Params;
//! use tutti_units::Db;
//!
//! #[derive(Clone, Debug, Params)]
//! #[params(node = Bands, cells = BandsCells)]
//! struct BandsConfig {
//!     #[param(Threshold, default = None)]
//!     bands: [Option<Db>; 2],
//! }
//!
//! #[derive(Clone)]
//! struct Bands {
//!     cells: BandsCells,
//! }
//! ```
//!
//! The unit a field states is checked against the cell: a cutoff in a unit the
//! cell is not does not compile, and a stepped field must be [`Stepped`].
//!
//! ```compile_fail
//! use tutti_graph_node::Params;
//!
//! #[derive(Clone, Debug, Params)]
//! #[params(node = Gate, cells = GateCells)]
//! struct GateConfig {
//!     #[param(Index, stepped, default = 0.5)]
//!     mode: f64,
//! }
//!
//! #[derive(Clone)]
//! struct Gate {
//!     cells: GateCells,
//! }
//! ```

use std::sync::Arc;
use std::sync::atomic::Ordering;

use atomic_float::AtomicF64;

use tutti_rt::{Param, ParamCell};
use tutti_units::{
    Amplitude, ArcRange, Azimuth, Balance, Bipolar, BitDepth, Cents, CentsSpan, CompressionRatio,
    Db, Drive, Elevation, Feedback, Gain, HoldFactor, Hz, LineRange, Metres, Mix, ModulationIndex,
    Normalized, Pan, ParamRange, Q, Resonance, SampleSpan, Seconds, Semitones, Spread, StereoWidth,
    Unit, UnitAddr, UnitParam,
};

use crate::node::IntoNode;
use crate::node::controls::{DeclaredUnit, ParamSet, Params};
use crate::node::io::Io;
use crate::node::param::{MAX_PARAM_PORTS, ParamInput, ParamPorts};
use tutti_buffers::Float;

mod sealed {
    pub trait Sealed {}
}

/// What a param's value is: one of the units tutti defines ([`Scalar`], a
/// listed set), or a [`Stepped`] value for a switch or a mode (`Bypass`,
/// `Solo`, a filter's type: the cell holds the step index). `Stepped` is the
/// open way a type becomes a param value; the private supertrait closes every
/// other way, so a type that is neither a listed unit nor `Stepped` is no
/// param value.
pub trait ParamValue: Copy + PartialEq + Send + Sync + 'static + sealed::Sealed {
    /// The value as the `f64` the param's cell carries: the unit's raw.
    fn to_cell(self) -> f64;

    /// The value a cell's `f64` stands for: the inverse of
    /// [`to_cell`](Self::to_cell).
    fn from_cell(cell: f64) -> Self;

    /// The value a cell's `f64` stands for when the unit accepts it, `None`
    /// when it refuses: a ranged unit by its own `new`, every other unit and
    /// `bool` by being finite. [`from_cell`](Self::from_cell) is the saturating
    /// read of a cell already written; this is the judgement of a write.
    fn from_cell_checked(cell: f64) -> Option<Self>;
}

/// A [`ParamValue`] that is a number in a unit (not a switch): what a declared
/// range is a range of. Sealed.
pub trait Scalar: ParamValue + Unit<Raw = f64> {
    /// The range the unit takes: an [`ArcRange`] for the circular [`Azimuth`],
    /// a [`LineRange`] of the unit for the rest.
    type Range: Into<ParamRange> + Copy + PartialEq + std::fmt::Debug + Send + Sync + 'static;

    /// The unit's own range that `range` is, or `None` for the other kind:
    /// the inverse of the conversion into [`ParamRange`].
    fn range_from(range: ParamRange) -> Option<Self::Range>;
}

macro_rules! scalar_unit {
    ($unit:ty, $range:ty, $from:expr, $checked:expr) => {
        impl sealed::Sealed for $unit {}
        impl ParamValue for $unit {
            fn to_cell(self) -> f64 {
                <$unit as Unit>::to_raw(self)
            }
            fn from_cell(cell: f64) -> Self {
                <$unit as Unit>::from_raw(cell)
            }
            fn from_cell_checked(cell: f64) -> Option<Self> {
                let checked: fn(f64) -> Option<$unit> = $checked;
                checked(cell)
            }
        }
        impl Scalar for $unit {
            type Range = $range;

            fn range_from(range: ParamRange) -> Option<$range> {
                let from: fn(ParamRange) -> Option<$range> = $from;
                from(range)
            }
        }
    };
}

/// The units whose range is a line. `ranged` units judge a write by their own
/// `new`; `finite` units accept any finite number.
macro_rules! scalar_units {
    (ranged $($unit:ty),+ $(,)?) => {$(
        scalar_units!(@one $unit, <$unit>::new);
    )+};
    (finite $($unit:ty),+ $(,)?) => {$(
        scalar_units!(@one $unit, |cell| cell.is_finite().then(|| <$unit as Unit>::from_raw(cell)));
    )+};
    (@one $unit:ty, $checked:expr) => {
        scalar_unit!($unit, LineRange<$unit>, |range| match range {
            ParamRange::Line(line) => LineRange::new(
                <$unit as ParamValue>::from_cell(line.lo()),
                <$unit as ParamValue>::from_cell(line.hi()),
            ),
            ParamRange::Circular(_) => None,
        }, $checked);
    };
}

scalar_unit!(
    Azimuth,
    ArcRange,
    |range| match range {
        ParamRange::Circular(arc) => Some(arc),
        ParamRange::Line(_) => None,
    },
    |cell| cell.is_finite().then(|| Azimuth::from_raw(cell))
);

scalar_units!(
    ranged CentsSpan,
    Bipolar,
    Metres,
    ModulationIndex,
    Normalized,
    SampleSpan,
);

scalar_units!(
    finite
    Amplitude,
    Balance,
    BitDepth,
    Cents,
    CompressionRatio,
    Db,
    Drive,
    Elevation,
    Feedback,
    Gain,
    HoldFactor,
    Hz,
    Mix,
    Pan,
    Q,
    Resonance,
    Seconds,
    Semitones,
    Spread,
    StereoWidth,
);

/// A value that is one of a fixed number of steps: what a switch or a mode is,
/// stored as its step index in the same cell as every other param.
///
/// A `bool` has two steps, an enum its variants in declaration order
/// (`#[derive(Stepped)]`), a `u8` or `u16` its values. Every `Stepped` type is a
/// [`ParamValue`] whose cell holds the step index: [`from_cell`](ParamValue::from_cell)
/// rounds to the nearest step and holds at the last, and
/// [`from_cell_checked`](ParamValue::from_cell_checked) accepts a whole step only.
pub trait Stepped: Copy + PartialEq + Send + Sync + 'static {
    /// How many steps there are: at least one.
    const COUNT: u32;

    /// This value's step, below [`COUNT`](Self::COUNT).
    fn step(self) -> u32;

    /// The value at `index`, holding at the last step for any index at or
    /// past [`COUNT`](Self::COUNT): a total decode, so an audio-thread read
    /// cannot fail.
    fn from_step(index: u32) -> Self;
}

impl Stepped for bool {
    const COUNT: u32 = 2;

    fn step(self) -> u32 {
        u32::from(self)
    }

    fn from_step(index: u32) -> Self {
        index != 0
    }
}

macro_rules! stepped_words {
    ($($word:ty),+) => {$(
        impl Stepped for $word {
            const COUNT: u32 = <$word>::MAX as u32 + 1;

            fn step(self) -> u32 {
                u32::from(self)
            }

            fn from_step(index: u32) -> Self {
                <$word>::try_from(index).unwrap_or(<$word>::MAX)
            }
        }
    )+};
}

stepped_words!(u8, u16);

impl<T: Stepped> sealed::Sealed for T {}
impl<T: Stepped> ParamValue for T {
    fn to_cell(self) -> f64 {
        f64::from(self.step())
    }

    fn from_cell(cell: f64) -> Self {
        const { assert!(T::COUNT >= 1) };
        // `as` saturates: a NaN is step 0, and `from_step` holds at the last step.
        T::from_step(cell.round() as u32)
    }

    fn from_cell_checked(cell: f64) -> Option<Self> {
        const { assert!(T::COUNT >= 1) };
        let step =
            cell.is_finite() && cell.fract() == 0.0 && cell >= 0.0 && cell < f64::from(T::COUNT);
        // A whole number below `COUNT` is exactly a `u32`.
        step.then(|| T::from_step(cell as u32))
    }
}

/// That the node `Self` has a native param of the kind `P` (a packed
/// [`UnitAddr`] at index 0: `UnitParam::Cutoff as u16`), whose value is in
/// `Unit`. What a typed key's param method for that kind needs, and what
/// [`declare_params!`](crate::declare_params) writes from the node's own
/// cells.
pub trait HasParam<const P: u16> {
    /// The unit the param's value is in.
    type Unit: ParamValue;
}

/// That the node `Self` has several params of the kind `P`, numbered from 0:
/// what a typed key's indexed method (`threshold_at`) needs. Whether index `i`
/// exists is the graph's to say when it is used.
pub trait HasParams<const P: u16>: HasParam<P> {}

/// A [`Params`](struct@crate::Params) node has the params its node does.
impl<N: HasParam<P>, const P: u16> HasParam<P> for Params<N> {
    type Unit = N::Unit;
}
impl<N: HasParams<P>, const P: u16> HasParams<P> for Params<N> {}

/// A cell the macro's `Cells` struct holds: one `Param<U>`, or an array of
/// them for a kind with several indices. What lets the generated `from_config`
/// and `detached` treat both alike.
///
/// Hidden: `declare_params!` writes the calls; an array is built from an
/// array of values, so a count the declaration states is the count the
/// option takes.
#[doc(hidden)]
pub trait OwnedCell: Sized {
    /// The initial value: a unit, or an array of them.
    type Value;

    /// A cell (or each of an array's) holding `value`.
    fn from_value(value: Self::Value) -> Self;

    /// A copy that shares nothing with `self` and holds the values it holds
    /// now ([`Param::detach`]). Control thread: allocates.
    #[must_use]
    fn detached(&self) -> Self;
}

impl<U: Scalar> OwnedCell for Param<U> {
    type Value = U;

    fn from_value(value: U) -> Self {
        Param::new(value)
    }

    fn detached(&self) -> Self {
        let mut cell = self.handle();
        cell.detach();
        cell
    }
}

impl<C: OwnedCell, const N: usize> OwnedCell for [C; N] {
    type Value = [C::Value; N];

    fn from_value(value: [C::Value; N]) -> Self {
        value.map(C::from_value)
    }

    fn detached(&self) -> Self {
        std::array::from_fn(|i| self[i].detached())
    }
}

impl<C: OwnedCell> OwnedCell for Option<C> {
    type Value = Option<C::Value>;

    fn from_value(value: Option<C::Value>) -> Self {
        value.map(C::from_value)
    }

    fn detached(&self) -> Self {
        self.as_ref().map(C::detached)
    }
}

/// What one `params` entry of the cells form is the value of: a unit `U`
/// (the cell is a `Param<U>`) or an `Option<U>` (the node has the param only
/// when the config gives a value). It names the cell the node holds.
///
/// Hidden: `declare_params!` names it to write the cell's type from the one
/// type an entry states. It appears only in private fields: the entry's unit
/// is read from the entry's tokens, so no generated public signature names it.
#[doc(hidden)]
pub trait ParamEntry: Copy {
    /// The cell the node holds; its initial value is `Self`.
    type Cell: OwnedCell<Value = Self>;
}

impl<U: Scalar> ParamEntry for U {
    type Cell = Param<U>;
}

impl<U: Scalar> ParamEntry for Option<U> {
    type Cell = Option<Param<U>>;
}

impl<U: Scalar, const N: usize> ParamEntry for [U; N] {
    type Cell = [Param<U>; N];
}

/// What `NodeConfig::initials` and `same_structure` read of one `params` entry
/// of the cells form: the initial values it gives, and whether it gives any.
///
/// Hidden: `declare_params!` names it for the entry's value (`U`, `Option<U>`
/// or `[U; N]`).
#[doc(hidden)]
pub trait Initial: Copy {
    /// Adds each initial value this entry gives, at the address of `kind`
    /// and its index.
    fn extend(self, kind: UnitParam, initials: crate::Initials) -> crate::Initials;

    /// Whether the node has the param at all: an `Option` entry with no value
    /// has no port, so it is structure.
    fn present(self) -> bool {
        true
    }
}

impl<U: Scalar> Initial for U {
    fn extend(self, kind: UnitParam, initials: crate::Initials) -> crate::Initials {
        initials.param(UnitAddr::first(kind), self.to_cell())
    }
}

impl<U: Scalar> Initial for Option<U> {
    fn extend(self, kind: UnitParam, initials: crate::Initials) -> crate::Initials {
        match self {
            Some(value) => value.extend(kind, initials),
            None => initials,
        }
    }

    fn present(self) -> bool {
        self.is_some()
    }
}

impl<U: Scalar, const N: usize> Initial for [U; N] {
    fn extend(self, kind: UnitParam, initials: crate::Initials) -> crate::Initials {
        self.into_iter()
            .enumerate()
            .fold(initials, |initials, (index, value)| {
                // The macro's `N` is a kind's index count, at most a byte.
                initials.param(UnitAddr::new(kind, index as u8), value.to_cell())
            })
    }
}

/// A node `Self` the config `C` makes at the float `F`: `From<C>`, and a node the
/// graph runs. Naming `F` keeps the cells form's `NodeConfig` from resting on a
/// constant where-clause, which a node with no `From<C>` (a test's) would make an
/// error instead of leaving the config without a `NodeConfig`.
#[doc(hidden)]
pub trait BuiltFrom<C, F: Float>: IntoNode<F> + Send + 'static {
    /// The node `config` makes.
    fn built_from(config: C) -> Self;
}

impl<C, F: Float, N: IntoNode<F> + Send + 'static + From<C>> BuiltFrom<C, F> for N {
    fn built_from(config: C) -> Self {
        Self::from(config)
    }
}

/// A type that is `PartialEq`, for a float `F`: the bound the cells form puts on
/// a `required` or `options` field. Naming `F` keeps the bound from being a
/// constant where-clause, which a field that is not `PartialEq` would make an
/// error instead of leaving the config without a `NodeConfig`.
#[doc(hidden)]
pub trait CompareIn<F>: PartialEq {}

impl<F, T: PartialEq> CompareIn<F> for T {}

/// Whether a setting of type `T` is structure, by what its entry names after
/// `@`: `()` (no kind, no address) compares it, and `(Kind,)` leaves it a value
/// the running node is written. Only the kindless case needs `T: PartialEq`.
#[doc(hidden)]
pub trait SettingStructure<F, T> {
    fn same(a: &T, b: &T) -> bool;
}

impl<F, T: CompareIn<F>> SettingStructure<F, T> for () {
    fn same(a: &T, b: &T) -> bool {
        a == b
    }
}

impl<F, K, T> SettingStructure<F, T> for (K,) {
    fn same(_: &T, _: &T) -> bool {
        true
    }
}

/// A cell a declaration names, whose value is in `U`: what makes the unit a
/// declaration states agree with the cell's own type. Implemented for a
/// `&Param<U>` (any unit but its own does not compile), for a switch's
/// `&Arc<AtomicF64>` (`bool` only: 0.0 off, 1.0 on), and for an `Option` of either, where the
/// node has the param only sometimes.
#[doc(hidden)]
pub trait Cells<U: ParamValue> {
    /// Whether the node has the param only sometimes: its value then cannot
    /// be interpolated (an encoded `None`), so its port lands whole.
    const OPTIONAL: bool = false;

    /// The cell's value as an `f64`, or `None` where the node has no such
    /// param.
    fn base(&self) -> Option<f64>;

    /// The cell, shared. Clones the `Arc`: control thread.
    fn cell(&self) -> Option<ParamCell>;
}

impl<U: Scalar> Cells<U> for &Param<U> {
    fn base(&self) -> Option<f64> {
        Some(self.load().to_cell())
    }

    fn cell(&self) -> Option<ParamCell> {
        Some(Param::cell(self))
    }
}

impl<U: Scalar> Cells<U> for &Option<Param<U>> {
    const OPTIONAL: bool = true;

    fn base(&self) -> Option<f64> {
        self.as_ref().map(|cell| cell.load().to_cell())
    }

    fn cell(&self) -> Option<ParamCell> {
        self.as_ref().map(Param::cell)
    }
}

impl Cells<bool> for &Arc<AtomicF64> {
    fn base(&self) -> Option<f64> {
        Some(self.load(Ordering::Acquire))
    }

    fn cell(&self) -> Option<ParamCell> {
        Some(ParamCell::from(Arc::clone(self)))
    }
}

impl<U: ParamValue, C: Cells<U>> Cells<U> for Option<C> {
    const OPTIONAL: bool = true;

    fn base(&self) -> Option<f64> {
        self.as_ref().and_then(Cells::base)
    }

    fn cell(&self) -> Option<ParamCell> {
        self.as_ref().and_then(Cells::cell)
    }
}

/// One declared param, as a declaration visits it.
#[doc(hidden)]
pub struct Row<'a> {
    addr: UnitAddr,
    unit: DeclaredUnit,
    port: bool,
    whole: bool,
    base: f64,
    cell: &'a dyn Fn() -> Option<ParamCell>,
}

impl std::fmt::Debug for Row<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Row")
            .field("addr", &self.addr)
            .field("port", &self.port)
            .field("whole", &self.whole)
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

/// A declaration's visitor: called with each param the node has, in the order
/// declared; `false` stops the walk.
#[doc(hidden)]
pub type Visit<'a> = &'a mut dyn FnMut(Row<'_>) -> bool;

/// Visits one declared param of unit `U`.
#[doc(hidden)]
pub fn row<U: ParamValue, C: Cells<U>>(
    visit: Visit<'_>,
    addr: UnitAddr,
    port: bool,
    whole: bool,
    cell: C,
) -> bool {
    let Some(base) = cell.base() else {
        return true;
    };
    visit(Row {
        addr,
        unit: DeclaredUnit::of::<U>(),
        port,
        whole: whole || C::OPTIONAL,
        base,
        cell: &|| cell.cell(),
    })
}

/// The ports a declaration gives the node's shape: its params that are
/// ports, in the order declared.
#[doc(hidden)]
pub fn ports(walk: impl FnOnce(Visit<'_>) -> bool) -> ParamPorts {
    let mut addrs = [UnitAddr::first(tutti_units::UnitParam::Cutoff); MAX_PARAM_PORTS];
    let (mut n, mut whole) = (0, 0u32);
    walk(&mut |row| {
        if row.port {
            addrs[n] = row.addr;
            whole |= u32::from(row.whole) << n;
            n += 1;
        }
        true
    });
    ParamPorts::of(&addrs[..n]).whole(whole)
}

/// The [`ParamSet`] a declaration gives the node: every param it has.
#[doc(hidden)]
pub fn set(walk: impl FnOnce(Visit<'_>) -> bool) -> ParamSet {
    let mut set = ParamSet::builder();
    walk(&mut |row| {
        if let Some(cell) = (row.cell)() {
            set = std::mem::replace(&mut set, ParamSet::builder()).param(row.unit, row.addr, cell);
        }
        true
    });
    set.build()
}

/// Port `k`'s cell value: what [`Node::param_base`](crate::Node::param_base)
/// answers.
#[doc(hidden)]
pub fn base(walk: impl FnOnce(Visit<'_>) -> bool, k: usize) -> Option<f64> {
    let (mut next, mut found) = (0, None);
    walk(&mut |row| {
        if !row.port {
            return true;
        }
        if next == k {
            found = Some(row.base);
            return false;
        }
        next += 1;
        true
    });
    found
}

/// The block's read of the param declared at `addr`: the port its row is,
/// counted among the declaration's ports as [`ports`] counts them, so a
/// reordered row moves the read with it. A param the node has no port for
/// (a row after a `;`, or an `Option` cell that is `None`) reads
/// [`ParamInput::Base`].
#[doc(hidden)]
pub fn input<'a, F: Float>(
    walk: impl FnOnce(Visit<'_>) -> bool,
    io: &Io<'a, F>,
    p: u16,
    index: u8,
) -> ParamInput<'a, F> {
    let addr = UnitAddr::try_from(p | u16::from(index) << 8)
        .expect("`HasParam<P>` is declared only for a `UnitParam` kind");
    let (mut next, mut found) = (0, None);
    walk(&mut |row| {
        if !row.port {
            return true;
        }
        if row.addr == addr {
            found = Some(next);
            return false;
        }
        next += 1;
        true
    });
    found.map_or(ParamInput::Base, |k| io.param(k))
}

/// Declares a node's params once, next to its cells: what a host reaches by
/// address (its [`ParamSet`]), what the graph may modulate (its shape's
/// ports), and the unit each is in (a typed key's
/// [`HasParam`]).
///
/// ```
/// use tutti_graph_node::declare_params;
/// use tutti_units::{Hz, Q};
/// use tutti_rt::Param;
///
/// struct Filter {
///     cutoff: Param<Hz>,
///     q: Param<Q>,
/// }
///
/// declare_params!([] Filter, n {
///     Cutoff => Hz = &n.cutoff,
///     Q => Q = &n.q,
/// });
///
/// let filter = Filter { cutoff: Param::new(Hz::new(1_000.0)), q: Param::new(Q::new(0.7)) };
/// // The shape's ports, the node's `ParamSet` and the base of port 1:
/// assert_eq!(filter.declared_ports().as_slice().len(), 2);
/// assert_eq!(filter.declared_set().set(tutti_units::UnitParam::Cutoff, 2_000.0), Ok(()));
/// assert_eq!(filter.declared_base(0), Some(2_000.0));
/// ```
///
/// The unit a row states is checked against the cell's own type: a cutoff
/// declared in the wrong unit does not compile.
///
/// ```compile_fail
/// use tutti_graph_node::declare_params;
/// use tutti_units::{Db, Hz};
/// use tutti_rt::Param;
///
/// struct Filter {
///     cutoff: Param<Db>,
/// }
///
/// // `cutoff` is a `Param<Db>`, not a `Param<Hz>`.
/// declare_params!([] Filter, n {
///     Cutoff => Hz = &n.cutoff,
/// });
/// ```
///
/// # Form
///
/// `declare_params!([generics] Type, n { rows })`, where `n` names the node in
/// the rows' cell expressions. Each row is `Kind => Unit = cell`, a
/// [`UnitParam`] kind, the unit its value is in, and
/// the cell: a `&Param<Unit>`, a `&Arc<AtomicF64>` for a `bool` switch, or an
/// `Option` of either for a param the node has only sometimes. The rows are
/// the node's ports in this order, and its set in this order.
///
/// - **Several of a kind** are a group, `[i in range] { rows }`: each row is
///   addressed at index `i`, and the group's rows repeat for each `i` before
///   the next (a band's params, then the next band's). The kind then has the
///   indexed `HasParams`.
/// - **A param that is not a port** (set by address, never modulated) follows
///   a `;` in its group, or in the node's rows.
/// - **A param that lands whole** takes the flag `{ whole }` after its unit
///   (`Volume => Amplitude { whole } = &n.gain`): the graph never smooths its
///   base ([`ParamPorts::whole`]). Mark a param the node smooths itself,
///   or whose value cannot be interpolated. A row whose cell is an `Option`
///   lands whole by construction, with no flag. In the cells form the flag
///   follows the unit too (`Volume => gain: Amplitude { whole } = default`).
///
/// It generates, on the type, `declared_ports` (a
/// [`ParamPorts`], marks included, for the shape's
/// [`param_ports`](crate::Shape::param_ports)), `declared_set` (the
/// node's [`ParamSet`], for [`ParamNode::param_set`](crate::ParamNode::param_set)) and
/// `declared_base` (port `k`'s cell value, for
/// [`Node::param_base`](crate::Node::param_base)), and the type's
/// [`HasParam`] impls.
///
/// A hand-written [`NodeConfig`](crate::NodeConfig) states the same params: `declare_params!([generics]
/// Type, n { rows } config [config generics] Config, [..] Other)` also writes the
/// [`HasParam`] impls on each config named, from the same rows. A config is
/// float-free in what it declares, so a key's param method needs no float to name
/// it. The cells form writes them on its config itself. A config states the params
/// only: the published and derived values stay the node's.
///
/// # Settings
///
/// A value that is one word by its encoding (a mode: a fieldless enum derived
/// with `#[derive(AtomicWord)]`) is not a param: it has no
/// address and no port, and cannot be modulated. It is a
/// [`AtomicCell<T>`](tutti_rt::AtomicCell) field of the type that owns the cells (the
/// node, or the `Arc`-shared controls a node reads), declared after the rows:
///
/// ```text
/// declare_params!([] Node, n { rows } settings NodeConfig { mode: Mode = Mode::Off });
/// declare_params!([] Controls, settings ControlsConfig { mode: Mode = Mode::Off });
/// ```
///
/// With no rows the `n { rows }` part is left out. Each entry writes:
///
/// - the config named after `settings`: its `new()` holds each entry's
///   default and a chained option per entry (`.mode(Mode::On)`) sets the
///   initial value. Its fields are
///   private to the module that declares it, where the type's constructor
///   builds each cell with `AtomicCell::new(config.mode)`;
/// - the control-side handle `owner.mode()`, a `&AtomicCell<Mode>`: `store` lands
///   at once, with no pending slot;
/// - the type check that the field `mode` is an `AtomicCell<Mode>` and that `Mode`
///   is an [`AtomicWord`](tutti_rt::AtomicWord).
///
/// The node reads `self.mode.load()` once per block.
///
/// ```
/// use tutti_graph_node::declare_params;
/// use tutti_rt::{AtomicCell, AtomicWord};
///
/// #[derive(Clone, Copy, Debug, PartialEq, AtomicWord)]
/// enum Mode { Off, On }
///
/// #[derive(Debug)]
/// struct Controls {
///     mode: AtomicCell<Mode>,
/// }
///
/// declare_params!([] Controls, settings ControlsConfig { mode: Mode = Mode::Off });
///
/// impl Controls {
///     fn new(config: ControlsConfig) -> Self {
///         Self { mode: AtomicCell::new(config.mode) }
///     }
/// }
///
/// let controls = Controls::new(ControlsConfig::new().mode(Mode::On));
/// assert_eq!(controls.mode().load(), Mode::On);
/// controls.mode().store(Mode::Off);
/// assert_eq!(controls.mode.load(), Mode::Off);
/// ```
///
/// A cell that is not an `AtomicCell` of the declared type does not compile:
///
/// ```compile_fail
/// use tutti_graph_node::declare_params;
/// use tutti_rt::{AtomicCell, AtomicWord};
///
/// #[derive(Clone, Copy, Debug, AtomicWord)]
/// enum Mode { Off }
///
/// struct Controls {
///     mode: u8,
/// }
///
/// declare_params!([] Controls, settings ControlsConfig { mode: Mode = Mode::Off });
/// ```
///
/// # The cells form
///
/// `declare_params!([generics] Type, #[attr] Config<generics>, Cells<generics> { required { .. } params { .. } options { .. } settings { .. } published { .. } })`
/// writes the node's cells and its config from one list, so the node is added
/// bare (`graph.add(node)`, never `Params(node)`). Every block is optional, so
/// a node with no params states `settings`, `required` or nothing. Each `params`
/// entry is `Kind => field: Unit = default`, or `Kind => field[N]: Unit = default`
/// for a kind with `N` indices (addressed `0..N`, each at `default`). The node
/// holds a field named `cells` of type `Cells` (and no other `Param`: `fork_fresh`
/// detaches only `cells`) and derives `Clone`.
///
/// - **An `Option` entry**, `Kind => field: Option<Unit> = None`, is a param the
///   node has only when the config gives a value (`.field(Some(value))`): absent,
///   it is no port and not in the set.
/// - **A set-only entry** follows a `;` after the last entry that is a port
///   (`Cutoff => cutoff: Hz = .. ; Wet => wet: Mix = ..`): reached by address
///   and typed, never a port.
/// - **A setting**, `settings { mode: Mode = Mode::Off }`, is a value that is one
///   word by its encoding (an [`AtomicWord`](tutti_rt::AtomicWord)), not a param: no
///   address, no port. `Cells` holds it as a shared
///   [`AtomicCell`](tutti_rt::AtomicCell) (a clone shares it, a fork gets its
///   own at the value it holds), `cells.mode()` hands it out, and the config
///   has a chained option `.mode(Mode::On)`; the node reads `cells.mode().load()`
///   once per block. A setting written `sync @ SyncSetting: LfoSync = LfoSync::Free` (a
///   [`Setting`](tutti_units::Setting) marker after `@`) is one the session's key
///   sets and reads (`key.sync()`): the macro writes the node's
///   [`HasSetting`](crate::HasSetting) for the kind and the cell in
///   [`ParamNode::settings`](crate::ParamNode::settings), which
///   [`param_parts`](crate::param_parts) puts in the node's [`NodeParts`](crate::NodeParts).
///   A setting with no kind has no address, so nothing can write a changed
///   initial to a running node: it is structure, compared by
///   [`NodeConfig::same_structure`](crate::NodeConfig::same_structure) (its type
///   must be `PartialEq`), and a change builds a new node.
///
/// - **A published value**, `published { events: ClipEventsKind }`
///   (`name: Kind`), is a value a session writes at `update()` and the node
///   reads once per block. The [`PublishedKind`](crate::PublishedKind) names
///   what it is and fixes the type it holds, `Kind::Value`. `Cells` holds it as
///   a [`PublishedCell`](crate::PublishedCell) (a clone shares the publisher
///   and registers a reader of its own; a fork gets its own at the value it
///   holds), `cells.events()` hands the cell out and the node calls `lend()` on
///   it once per block, never keeping the `Loan` across blocks. The value starts
///   at `Kind::Value`'s `Default`; `events: ClipEventsKind = expr` starts at
///   `expr` and gives the config a chained option `.events(value)`. The macro
///   writes the node's [`HasPublished`](crate::HasPublished) for the kind, which
///   the session's key method for the kind needs, and puts each cell in the
///   node's [`NodeParts`](crate::NodeParts) as a published entry, which the
///   session writes and adopts. A published value is no param: it has no address and cannot be
///   modulated.
///
/// - **An option**, `options { seed: u64 = 0 }`, is a plain value of the config
///   with a default: it is no cell and no param, and not shared. The node reads
///   `config.seed` when it is built.
/// - **Generics** follow the config's and the cells' names
///   (`Config<F: Float>`, `Cells<F: Float>`), one `Name: Trait` per type
///   parameter: for a config that holds a value of the graph float (a table, a
///   wave). A generic config has a cells of the same parameters, since
///   `Cells::from_config` takes it; the cells hold them in a marker field the
///   macro writes.
/// - **Attributes** before the config's name pass to its struct. The config
///   derives `Clone` and `Debug`; an author adds the rest
///   (`#[derive(Copy, PartialEq)]`), which the macro never infers (an `Arc`
///   entry has neither).
///
/// The macro writes:
///
/// - `Cells`, with a sharing `Clone`, `detached()` (own cells at the values the
///   cells hold now) and `from_config(&Config)`;
/// - `Config::new(required..)`, taking the `required` entries in order, each as
///   `impl Into<its type>` (none when the block is left out), and a chained option per param, option and
///   setting (`.field(value)`; `.field([a, b])` for a counted param) for its
///   initial value;
/// - the params' ports, [`ParamSet`] and [`HasParam`] impls the rows form writes;
/// - [`ParamNode`](crate::ParamNode) (a fork detaches the cells and resets the node), and
///   [`IntoNode`], whose controls are the node's [`ParamSet`];
/// - [`NodeConfig`](crate::NodeConfig) for the config, with the node as its
///   `Node` (its `From<Config>` builds it): the `required` and `options` fields
///   and whether each `Option` param is given are its structure, so each
///   `required` and `options` type must be `PartialEq`, or the config has no
///   `NodeConfig`. The config's generics are the node's, so the config names
///   its node.
///
/// The node's `Node` impl forwards to the declaration: `shape` takes
/// `self.declared_ports()` ([`Shape::param_ports`](crate::Shape::param_ports)) and `param_base` answers
/// `self.declared_base(port)`. The fields of `Cells` and `Config`
/// are private to the declaring module, where the node's `From<Config>` builds
/// its cells with `Cells::from_config`.
///
/// `#[derive(Params)]` (the module docs) writes the same items for a config of
/// `params`, `required` and `options`; it has no `settings` or `published` entry,
/// which only this form declares.
///
/// # Reading a driven param
///
/// `process` reads a param through the declaration, never by a port index:
/// `declared_param::<{ UnitParam::Cutoff as u16 }, _>(&io)` (`declared_param_at`
/// with the group's `index` for a repeated kind) is the [`ParamInput`] of the
/// port whose row names that kind, so reordering or inserting a row moves the
/// read with it. A kind the node does not declare does not compile. It walks
/// the rows (a handful of loads), so read it once per block, not per frame.
///
/// ```
/// use tutti_graph_node::{declare_params, Cx, Io, Node, Prepare, Shape, Status};
/// use tutti_units::{Amplitude, Hz, Real, UnitParam};
/// use tutti_rt::Param;
/// use tutti_buffers::ChannelLayout;
///
/// struct Tone {
///     level: Param<Amplitude>,
///     freq: Param<Hz>,
/// }
///
/// // Declared in this order; the reads below do not depend on it.
/// declare_params!([] Tone, n {
///     Cutoff => Hz = &n.freq,
///     Volume => Amplitude = &n.level,
/// });
///
/// impl Node for Tone {
///     fn shape(&self) -> Shape {
///         Shape::source_unassigned(ChannelLayout::MONO)
///             .param_ports(self.declared_ports())
///     }
///     fn prepare(&mut self, _: &Prepare) {}
///     fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
///         let level = self
///             .declared_param::<{ UnitParam::Volume as u16 }, _>(&io)
///             .narrowed()
///             .and_then(|v| v.last().copied())
///             .unwrap_or_else(|| f32::from_unit(self.level.load()));
///         io.output(0).fill(level);
///         Status::Modified
///     }
///     fn reset(&mut self) {}
/// }
/// ```
#[macro_export]
macro_rules! declare_params {
    // The cells form: the node's cells, its config and its traits, written
    // from the blocks it states. The `params` entries are gathered as tokens
    // (`@gather`), each with the unit its row is in, for the one rule that
    // writes them.
    ([$($g:tt)*] $ty:ty,
        $(#[$cattr:meta])* $cfg:ident $(<$($cn:ident : $cb:path),+ $(,)?>)?,
        $cells:ident $(<$($ln:ident : $lb:path),+ $(,)?>)? {
        $(required { $($req:ident : $rty:ty),* $(,)? })?
        $(params { $($ptoks:tt)* })?
        $(options { $($oname:ident : $oty:ty = $odefault:expr),+ $(,)? })?
        $(settings { $($sname:ident $(@ $skind:ty)? : $sty:ty = $sdefault_value:expr),+ $(,)? })?
        $(published { $($pubtoks:tt)* })?
    }) => {
        $crate::declare_params!(@pub {
            [$($g)*] [$($g)*] $ty,
            [$(#[$cattr])*] $cfg [$($($cn : $cb,)+)?] [$($($cn,)+)?],
            $cells [$($($ln : $lb,)+)?] [$($($ln,)+)?] [$(marker $($ln,)+)?],
            [$($($req : $rty,)*)?]
            [$($($oname : $oty = $odefault,)+)?]
            [$($($sname [$($skind)?] : $sty = $sdefault_value,)+)?]
        } { $($($ptoks)*)? } [] [] @ $($($pubtoks)*)?);
    };

    // The `published` entries, one at a time: `name: Kind` starts at
    // `Kind::Value`'s default, `name: Kind = expr` starts at `expr` and has a
    // config option. The first list holds the entries with no default,
    // the second the entries with one.
    (@pub { $($top:tt)* } { $($pt:tt)* } [$($nd:tt)*] [$($d:tt)*] @) => {
        $crate::declare_params!(@gather { [$($nd)*] [$($d)*] $($top)* } [] port @ $($pt)*);
    };
    (@pub $top:tt $pt:tt [$($nd:tt)*] [$($d:tt)*] @ , $($rest:tt)*) => {
        $crate::declare_params!(@pub $top $pt [$($nd)*] [$($d)*] @ $($rest)*);
    };
    (@pub $top:tt $pt:tt [$($nd:tt)*] [$($d:tt)*] @
        $name:ident : $kind:ty = $default:expr , $($rest:tt)*) => {
        $crate::declare_params!(@pub $top $pt [$($nd)*] [$($d)* [$name $kind [$default]]]
            @ $($rest)*);
    };
    (@pub $top:tt $pt:tt [$($nd:tt)*] [$($d:tt)*] @
        $name:ident : $kind:ty = $default:expr) => {
        $crate::declare_params!(@pub $top $pt [$($nd)*] [$($d)* [$name $kind [$default]]]
            @);
    };
    (@pub $top:tt $pt:tt [$($nd:tt)*] [$($d:tt)*] @
        $name:ident : $kind:ty , $($rest:tt)*) => {
        $crate::declare_params!(@pub $top $pt [$($nd)* [$name $kind]] [$($d)*]
            @ $($rest)*);
    };
    (@pub $top:tt $pt:tt [$($nd:tt)*] [$($d:tt)*] @
        $name:ident : $kind:ty) => {
        $crate::declare_params!(@pub $top $pt [$($nd)* [$name $kind]] [$($d)*] @);
    };

    // The `params` tokens, an entry at a time: `[]` holds the entries so far,
    // `port` or `set` is the mode a `;` turns to `set`.
    (@gather $ctx:tt [$($acc:tt)*] $mode:ident @) => {
        $crate::declare_params!(@cells $ctx [$($acc)*]);
    };
    (@gather $ctx:tt [$($acc:tt)*] $mode:ident @ , $($rest:tt)*) => {
        $crate::declare_params!(@gather $ctx [$($acc)*] $mode @ $($rest)*);
    };
    (@gather $ctx:tt [$($acc:tt)*] $mode:ident @ ; $($rest:tt)*) => {
        $crate::declare_params!(@gather $ctx [$($acc)*] set @ $($rest)*);
    };
    // An entry whose unit is `Option<Unit>`: its row is in `Unit`.
    (@gather $ctx:tt [$($acc:tt)*] $mode:ident @
        $kind:ident => $field:ident : Option<$unit:ty> $({ $flag:ident })? = $($rest:tt)*) => {
        $crate::declare_params!(@default $ctx [$($acc)*]
            [$mode $kind $field [] [Option<$unit>] [$unit]
                [<Option<$unit> as $crate::__private::ParamEntry>::Cell] [Option<$unit>]
                [$($flag)?]] $($rest)*);
    };
    // An entry of a kind with `N` indices.
    (@gather $ctx:tt [$($acc:tt)*] $mode:ident @
        $kind:ident => $field:ident [$count:expr] : $unit:ty $({ $flag:ident })? = $($rest:tt)*) => {
        $crate::declare_params!(@default $ctx [$($acc)*]
            [$mode $kind $field [$count] [$unit] [$unit]
                [[$crate::__private::Param<$unit>; $count]] [[$unit; $count]]
                [$($flag)?]] $($rest)*);
    };
    (@gather $ctx:tt [$($acc:tt)*] $mode:ident @
        $kind:ident => $field:ident : $unit:ty $({ $flag:ident })? = $($rest:tt)*) => {
        $crate::declare_params!(@default $ctx [$($acc)*]
            [$mode $kind $field [] [$unit] [$unit]
                [<$unit as $crate::__private::ParamEntry>::Cell] [$unit]
                [$($flag)?]] $($rest)*);
    };
    // An entry's default, then what follows it.
    (@default $ctx:tt [$($acc:tt)*] [$mode:ident $($head:tt)*] $default:expr
        $(, $($rest:tt)*)?) => {
        $crate::declare_params!(@gather $ctx [$($acc)* [$mode $($head)* [$default]]]
            $mode @ $($($rest)*)?);
    };
    (@default $ctx:tt [$($acc:tt)*] [$mode:ident $($head:tt)*] $default:expr
        ; $($rest:tt)*) => {
        $crate::declare_params!(@gather $ctx [$($acc)* [$mode $($head)* [$default]]]
            $mode @ ; $($rest)*);
    };

    (@cells {
        [$([$pn:ident $pk:ty])*]
        [$([$dn:ident $dk:ty [$dd:expr]])*]
        $gall:tt [$($g:tt)*] $ty:ty,
        [$($cattr:tt)*] $cfg:ident [$($cd:tt)*] [$($cu:tt)*],
        $cells:ident [$($ld:tt)*] [$($lu:tt)*] [$(marker $($lm:ident,)+)?],
        [$($req:ident : $rty:ty,)*]
        [$($oname:ident : $oty:ty = $odefault:expr,)*]
        [$($sname:ident [$($skind:ty)?] : $sty:ty = $sdefault:expr,)*]
    } [$(
        [$mode:ident $kind:ident $field:ident [$($count:expr)?] [$unit:ty] [$row:ty] [$cell:ty] [$value:ty] [$($flag:ident)?] [$default:expr]]
    )*]) => {
        #[doc = concat!("The cells of a [`", stringify!($ty), "`], one per declared param and setting. `Clone` shares them; [`detached`](Self::detached) copies them apart.")]
        #[derive(Clone, Debug)]
        pub struct $cells<$($ld)*> {
            $($field: $cell,)*
            $($sname: $crate::__private::Arc<$crate::__private::AtomicCell<$sty>>,)*
            $($pn: $crate::PublishedCell<<$pk as $crate::PublishedKind>::Value>,)*
            $($dn: $crate::PublishedCell<<$dk as $crate::PublishedKind>::Value>,)*
            $(__generics: ::core::marker::PhantomData<fn() -> ($($lm,)+)>,)?
        }

        impl<$($ld)*> $cells<$($lu)*> {
            /// The cells at the values `config` holds.
            #[must_use]
            pub fn from_config(config: &$cfg<$($cu)*>) -> Self {
                // A node with no params and no settings reads nothing from it.
                let _ = config;
                Self {
                    $($field: $crate::__private::OwnedCell::from_value(config.$field),)*
                    $($sname: $crate::__private::Arc::new(
                        $crate::__private::AtomicCell::new(config.$sname)
                    ),)*
                    $($pn: $crate::PublishedCell::new(
                        <<$pk as $crate::PublishedKind>::Value as ::core::default::Default>::default()
                    ),)*
                    $($dn: $crate::PublishedCell::new(config.$dn.clone()),)*
                    $(__generics: ::core::marker::PhantomData::<fn() -> ($($lm,)+)>,)?
                }
            }

            /// Cells that share nothing with these, each holding the value its
            /// cell holds now.
            #[must_use]
            pub fn detached(&self) -> Self {
                Self {
                    $($field: $crate::__private::OwnedCell::detached(&self.$field),)*
                    $($sname: $crate::__private::Arc::new(
                        $crate::__private::AtomicCell::new(self.$sname.load())
                    ),)*
                    $($pn: self.$pn.detached(),)*
                    $($dn: self.$dn.detached(),)*
                    $(__generics: ::core::marker::PhantomData::<fn() -> ($($lm,)+)>,)?
                }
            }

            $(
                #[doc = concat!("The setting `", stringify!($sname), "`: `store` on the control side, `load` once per block on the audio side.")]
                #[must_use]
                pub fn $sname(&self) -> &$crate::__private::AtomicCell<$sty> {
                    &self.$sname
                }
            )*

            $(
                #[doc = concat!("The published value `", stringify!($pn), "`: `lend` it once per block on the audio side.")]
                #[must_use]
                pub fn $pn(&mut self) -> &mut $crate::PublishedCell<<$pk as $crate::PublishedKind>::Value> {
                    &mut self.$pn
                }
            )*

            $(
                #[doc = concat!("The published value `", stringify!($dn), "`: `lend` it once per block on the audio side.")]
                #[must_use]
                pub fn $dn(&mut self) -> &mut $crate::PublishedCell<<$dk as $crate::PublishedKind>::Value> {
                    &mut self.$dn
                }
            )*
        }

        #[doc = concat!("What a [`", stringify!($ty), "`] is made from: its required values, the initial value of each param and setting, and its options, set by a chained option.")]
        #[derive(Clone, Debug)]
        $($cattr)*
        pub struct $cfg<$($cd)*> {
            $($req: $rty,)*
            $($field: $value,)*
            $($oname: $oty,)*
            $($sname: $sty,)*
            $($dn: <$dk as $crate::PublishedKind>::Value,)*
        }

        impl<$($cd)*> $cfg<$($cu)*> {
            /// The configuration from its required values, every param, option and setting at its declared default.
            #[must_use]
            #[allow(clippy::new_without_default)]
            pub fn new($($req: impl ::core::convert::Into<$rty>),*) -> Self {
                Self {
                    $($req: $req.into(),)*
                    $($field: $crate::declare_params!(@fill [$($count)?] $default),)*
                    $($oname: $odefault,)*
                    $($sname: $sdefault,)*
                    $($dn: $dd,)*
                }
            }

            $(
                #[doc = concat!("The initial value of `", stringify!($field), "`.")]
                #[must_use]
                pub fn $field(mut self, value: $value) -> Self {
                    self.$field = value;
                    self
                }
            )*

            $(
                #[doc = concat!("The option `", stringify!($oname), "`.")]
                #[must_use]
                pub fn $oname(mut self, value: $oty) -> Self {
                    self.$oname = value;
                    self
                }
            )*

            $(
                #[doc = concat!("The initial value of the setting `", stringify!($sname), "`.")]
                #[must_use]
                pub fn $sname(mut self, value: $sty) -> Self {
                    self.$sname = value;
                    self
                }
            )*

            $(
                #[doc = concat!("The initial value of the published value `", stringify!($dn), "`.")]
                #[must_use]
                pub fn $dn(mut self, value: <$dk as $crate::PublishedKind>::Value) -> Self {
                    self.$dn = value;
                    self
                }
            )*
        }

        $crate::declare_params!(@munch [$($g)*] $ty, n, [[$($cd)*] $cfg<$($cu)*>], [];
            $($mode $kind => $field $([$count])? : $row [$($flag)?],)*);

        $crate::declare_params!(@config [$($g)*] [$($cd)*] {
            $ty, $cfg [$($cu)*],
            [$($req : $rty,)*] [$($oname : $oty,)*]
            [$($kind $field,)*] [$($sname [$($skind)?] : $sty,)*]
            [$($dn : $dk,)*]
        });

        impl<__LaneF: $crate::__private::Float, $($g)*> $crate::ParamNode<__LaneF> for $ty
        where
            $ty: $crate::Node<__LaneF> + Clone,
        {
            fn param_set(&self) -> $crate::ParamSet {
                self.declared_set()
            }

            fn fork_fresh(&self) -> Self {
                let mut fork = self.clone();
                fork.cells = self.cells.detached();
                $crate::Node::<__LaneF>::reset(&mut fork);
                fork
            }

            fn settings(&self) -> ::std::vec::Vec<$crate::ErasedSetting> {
                #[allow(unused_mut)]
                let mut settings = ::std::vec::Vec::new();
                $($(
                    settings.push($crate::ErasedSetting::new::<$ty, $skind>(
                        $crate::__private::Arc::clone(&self.cells.$sname),
                    ));
                )?)*
                settings
            }
        }

        $($($crate::declare_params!(@keyed $gall $ty, $skind, $sty);)?)*

        $($crate::declare_params!(@has $gall $ty, $pk);)*
        $($crate::declare_params!(@has $gall $ty, $dk);)*

        impl<__LaneF: $crate::__private::Float, $($g)*> $crate::IntoNode<__LaneF> for $ty
        where
            $ty: $crate::ParamNode<__LaneF> + Clone,
        {
            type Controls = $crate::ParamSet;

            fn into_parts(self) -> $crate::NodeParts<$crate::ParamSet, __LaneF> {
                // The published cells, shared with the node's: the session
                // writes and adopts them.
                #[allow(unused_variables, unused_mut)]
                let cells = self.cells.clone();
                #[allow(unused_mut)]
                let mut parts = $crate::param_parts(self);
                $(
                    parts = parts.published::<$ty, $pk>(
                        $crate::__private::Arc::new(cells.$pn.publisher().clone()),
                    );
                )*
                $(
                    parts = parts.published::<$ty, $dk>(
                        $crate::__private::Arc::new(cells.$dn.publisher().clone()),
                    );
                )*
                parts
            }
        }
    };

    // The `NodeConfig` of a cells-form config. A non-generic node builds at any float; a generic node whose config is not generic builds at
    // the node's own float; otherwise the config's generics name the node's.
    (@config [] [$($cd:tt)*] $body:tt) => {
        $crate::declare_params!(@config_impl [__LaneF: $crate::__private::Float, $($cd)*]
            __LaneF $body);
    };
    (@config [$f:ident : $($b:tt)+] [] $body:tt) => {
        $crate::declare_params!(@config_impl [$f: $($b)+] $f $body);
    };
    (@config [$($g:tt)+] [$($cd:tt)+] $body:tt) => {
        $crate::declare_params!(@config_impl [__LaneF: $crate::__private::Float, $($cd)+]
            __LaneF $body);
    };
    (@config_impl [$($ig:tt)*] $float:ident {
        $ty:ty, $cfg:ident [$($cu:tt)*],
        [$($req:ident : $rty:ty,)*] [$($oname:ident : $oty:ty,)*]
        [$($kind:ident $field:ident,)*] [$($sname:ident [$($skind:ty)?] : $sty:ty,)*]
        [$($dn:ident : $dk:ty,)*]
    }) => {
        impl<$($ig)*> $crate::NodeConfig<$float> for $cfg<$($cu)*>
        where
            $ty: $crate::__private::BuiltFrom<$cfg<$($cu)*>, $float>,
            $cfg<$($cu)*>: Clone + Send + 'static,
            $($rty: $crate::__private::CompareIn<$float>,)*
            $($oty: $crate::__private::CompareIn<$float>,)*
            $(($($skind,)?): $crate::__private::SettingStructure<$float, $sty>,)*
        {
            type Node = $ty;

            fn build(&self, _: &$crate::HostValues) -> $ty {
                <$ty as $crate::__private::BuiltFrom<Self, $float>>::built_from(
                    ::core::clone::Clone::clone(self),
                )
            }

            #[allow(unused_variables)]
            fn same_structure(&self, other: &Self) -> bool {
                true
                    $(&& self.$req == other.$req)*
                    $(&& self.$oname == other.$oname)*
                    $(&& <($($skind,)?) as $crate::__private::SettingStructure<$float, $sty>>::same(
                        &self.$sname,
                        &other.$sname,
                    ))*
                    $(&& $crate::__private::Initial::present(self.$field)
                        == $crate::__private::Initial::present(other.$field))*
            }

            #[allow(clippy::let_and_return)]
            fn initials(&self) -> $crate::Initials {
                let initials = $crate::Initials::new();
                $(let initials = $crate::__private::Initial::extend(
                    self.$field,
                    $crate::__private::UnitParam::$kind,
                    initials,
                );)*
                $($(let initials = initials.setting(
                    <$skind as $crate::__private::Setting>::KIND,
                    $crate::__private::AtomicWord::to_word(self.$sname),
                );)?)*
                $(let initials = initials.published::<$dk>(::core::clone::Clone::clone(&self.$dn));)*
                initials
            }
        }
    };

    // `$ty` has a setting of the kind `$kind`, held as the word `$word`.
    (@keyed [$($g:tt)*] $ty:ty, $kind:ty, $word:ty) => {
        impl<$($g)*> $crate::HasSetting<$kind> for $ty {
            type Word = $word;
        }
    };

    // `$ty` publishes a value of the kind `$kind`.
    (@has [$($g:tt)*] $ty:ty, $kind:ty) => {
        impl<$($g)*> $crate::HasPublished<$kind> for $ty {}
    };

    // The cells form's rows, written as the rows form: a kind with a count is
    // a group, and a set-only entry follows a `;`.
    (@munch [$($g:tt)*] $ty:ty, $n:ident, [[$($cg:tt)*] $($cty:tt)+], [$($acc:tt)*];) => {
        $crate::declare_params!([$($g)*] $ty, $n { $($acc)* } config [$($cg)*] $($cty)+);
    };
    (@munch [$($g:tt)*] $ty:ty, $n:ident, $cfg:tt, [$($acc:tt)*];
        port $kind:ident => $field:ident : $unit:ty [$($flag:ident)?], $($rest:tt)*) => {
        $crate::declare_params!(@munch [$($g)*] $ty, $n, $cfg,
            [$($acc)* $kind => $unit $({ $flag })? = &$n.cells.$field,];
            $($rest)*);
    };
    (@munch [$($g:tt)*] $ty:ty, $n:ident, $cfg:tt, [$($acc:tt)*];
        port $kind:ident => $field:ident [$count:expr] : $unit:ty [$($flag:ident)?], $($rest:tt)*) => {
        $crate::declare_params!(@munch [$($g)*] $ty, $n, $cfg,
            [$($acc)* [i in 0..$count] { $kind => $unit $({ $flag })? = &$n.cells.$field[i], },]; $($rest)*);
    };
    (@munch [$($g:tt)*] $ty:ty, $n:ident, $cfg:tt, [$($acc:tt)*];
        set $kind:ident => $field:ident : $unit:ty [$($flag:ident)?], $($rest:tt)*) => {
        $crate::declare_params!(@munch [$($g)*] $ty, $n, $cfg,
            [$($acc)* ; $kind => $unit $({ $flag })? = &$n.cells.$field,];
            $($rest)*);
    };
    (@munch [$($g:tt)*] $ty:ty, $n:ident, $cfg:tt, [$($acc:tt)*];
        set $kind:ident => $field:ident [$count:expr] : $unit:ty [$($flag:ident)?], $($rest:tt)*) => {
        $crate::declare_params!(@munch [$($g)*] $ty, $n, $cfg,
            [$($acc)* [i in 0..$count] { ; $kind => $unit $({ $flag })? = &$n.cells.$field[i], },]; $($rest)*);
    };

    // A default filled to a count.
    (@fill [] $default:expr) => { $default };
    (@fill [$count:expr] $default:expr) => { [$default; $count] };

    // A node's rows and its settings: the two forms below.
    ([$($g:tt)*] $ty:ty, $n:ident { $($rows:tt)* }
        settings $cfg:ident { $($set:tt)* }) => {
        $crate::declare_params!([$($g)*] $ty, $n { $($rows)* });
        $crate::declare_params!([$($g)*] $ty, settings $cfg { $($set)* });
    };

    // A type with settings and no params.
    ([$($g:tt)*] $ty:ty, settings $cfg:ident {
        $($name:ident : $st:ty = $default:expr),+ $(,)?
    }) => {
        const _: () = {
            fn is_a_atomic_word<T: $crate::__private::AtomicWord>() {}
            #[allow(dead_code)]
            fn every_setting_is_a_word() {
                $(is_a_atomic_word::<$st>();)+
            }
        };

        #[doc = concat!("The initial settings of a `", stringify!($ty), "`: each entry's value, set by a chained option.")]
        #[derive(Clone, Copy, Debug)]
        pub struct $cfg {
            $($name: $st,)+
        }

        impl $cfg {
            /// The configuration with every setting at its declared default.
            #[must_use]
            pub fn new() -> Self {
                Self { $($name: $default,)+ }
            }

            $(
                #[doc = concat!("The initial value of `", stringify!($name), "`.")]
                #[must_use]
                pub fn $name(mut self, value: $st) -> Self {
                    self.$name = value;
                    self
                }
            )+
        }

        impl Default for $cfg {
            fn default() -> Self {
                Self::new()
            }
        }

        impl<$($g)*> $ty {
            $(
                #[doc = concat!("The setting `", stringify!($name), "`: `store` on the control side, `load` once per block on the audio side. The owner hands out the cell: a node's settings are set through its key instead, and the session's click through its target.")]
                pub fn $name(&self) -> &$crate::__private::AtomicCell<$st> {
                    &self.$name
                }
            )+
        }
    };

    ([$($g:tt)*] $ty:ty, $n:ident { $($rows:tt)* }) => {
        $crate::declare_params!(@rows [$($g)*] $ty, $n { $($rows)* });
    };

    // The rows, and the same params stated by each config that builds the node.
    ([$($g:tt)*] $ty:ty, $n:ident { $($rows:tt)* }
        config $($configs:tt)+) => {
        $crate::declare_params!(@rows [$($g)*] $ty, $n { $($rows)* });
        $crate::declare_params!(@configs { $($rows)* } $($configs)+);
    };

    (@configs { $($rows:tt)* }) => {};
    (@configs { $($rows:tt)* } [$($cg:tt)*] $cty:ty $(, $($rest:tt)*)?) => {
        $crate::declare_params!(@has [$($cg)*] $cty; [] $($rows)*);
        $crate::declare_params!(@configs { $($rows)* } $($($rest)*)?);
    };

    (@rows [$($g:tt)*] $ty:ty, $n:ident { $($rows:tt)* }) => {
        impl<$($g)*> $ty {
            #[allow(dead_code)]
            fn declared_visit(&self, visit: $crate::__private::Visit<'_>) -> bool {
                let $n = self;
                // A node with no rows visits nothing.
                let _ = (&$n, &visit);
                $crate::declare_params!(@walk $n visit [] true; $($rows)*);
                true
            }

            /// The params the graph may modulate, in port order.
            #[allow(dead_code)]
            fn declared_ports(&self) -> $crate::ParamPorts {
                $crate::__private::ports(|visit| self.declared_visit(visit))
            }

            /// The params a host reaches by address.
            #[allow(dead_code)]
            fn declared_set(&self) -> $crate::ParamSet {
                $crate::__private::set(|visit| self.declared_visit(visit))
            }

            /// Port `k`'s cell value.
            #[allow(dead_code)]
            fn declared_base(&self, k: usize) -> Option<f64> {
                $crate::__private::base(|visit| self.declared_visit(visit), k)
            }

            /// What this block reads for the param of kind `P` (a
            /// `UnitParam` as `u16`), through the port its row declares.
            /// Does not compile for a kind the node does not declare.
            #[allow(dead_code)]
            fn declared_param<'a, const P: u16, __LaneF: $crate::__private::Float>(
                &self,
                io: &$crate::Io<'a, __LaneF>,
            ) -> $crate::ParamInput<'a, __LaneF>
            where
                Self: $crate::HasParam<P>,
            {
                $crate::__private::input(|visit| self.declared_visit(visit), io, P, 0)
            }

            /// [`declared_param`](Self::declared_param) for the group row
            /// `index` of kind `P` (a band's threshold).
            #[allow(dead_code)]
            fn declared_param_at<'a, const P: u16, __LaneF: $crate::__private::Float>(
                &self,
                io: &$crate::Io<'a, __LaneF>,
                index: u8,
            ) -> $crate::ParamInput<'a, __LaneF>
            where
                Self: $crate::HasParams<P>,
            {
                $crate::__private::input(|visit| self.declared_visit(visit), io, P, index)
            }
        }
        $crate::declare_params!(@has [$($g)*] $ty; [] $($rows)*);
    };

    // The walk: a row, a group, and the `;` that turns the rest to set-only.
    (@walk $n:ident $v:ident [$($i:ident)?] $port:tt;) => {};
    (@walk $n:ident $v:ident [$($i:ident)?] $port:tt; ; $($rest:tt)*) => {
        $crate::declare_params!(@walk $n $v [$($i)?] false; $($rest)*);
    };
    (@walk $n:ident $v:ident [] $port:tt;
        [$i:ident in $range:expr] { $($body:tt)* } $(, $($rest:tt)*)?) => {
        for $i in $range {
            $crate::declare_params!(@walk $n $v [$i] true; $($body)*);
        }
        $crate::declare_params!(@walk $n $v [] $port; $($($rest)*)?);
    };
    (@walk $n:ident $v:ident [$($i:ident)?] $port:tt;
        $kind:ident => $unit:ty $({ $flag:ident })? = $cell:expr $(, $($rest:tt)*)?) => {
        $crate::declare_params!(@row $v [$($i)?] $port; $kind, $unit, $crate::declare_params!(@whole $($flag)?), $cell);
        $crate::declare_params!(@walk $n $v [$($i)?] $port; $($($rest)*)?);
    };
    (@walk $n:ident $v:ident [$($i:ident)?] $port:tt;
        $kind:ident => $unit:ty $({ $flag:ident })? = $cell:expr ; $($rest:tt)*) => {
        $crate::declare_params!(@row $v [$($i)?] $port; $kind, $unit, $crate::declare_params!(@whole $($flag)?), $cell);
        $crate::declare_params!(@walk $n $v [$($i)?] false; $($rest)*);
    };

    // A row's flag: none, or `whole` (its port lands whole).
    (@whole) => { false };
    (@whole whole) => { true };

    (@row $v:ident [] $port:tt; $kind:ident, $unit:ty, $whole:expr, $cell:expr) => {
        if !$crate::__private::row::<$unit, _>(
            &mut *$v,
            $crate::__private::UnitAddr::first($crate::__private::UnitParam::$kind),
            $port,
            $whole,
            $cell,
        ) {
            return false;
        }
    };
    (@row $v:ident [$i:ident] $port:tt; $kind:ident, $unit:ty, $whole:expr, $cell:expr) => {
        if !$crate::__private::row::<$unit, _>(
            &mut *$v,
            $crate::__private::UnitAddr::new($crate::__private::UnitParam::$kind, $i as u8),
            $port,
            $whole,
            $cell,
        ) {
            return false;
        }
    };

    // The typed side: one `HasParam` per kind, `HasParams` for a group's.
    (@has [$($g:tt)*] $ty:ty; [$($grp:ident)?]) => {};
    (@has [$($g:tt)*] $ty:ty; [$($grp:ident)?] ; $($rest:tt)*) => {
        $crate::declare_params!(@has [$($g)*] $ty; [$($grp)?] $($rest)*);
    };
    (@has [$($g:tt)*] $ty:ty; []
        [$i:ident in $range:expr] { $($body:tt)* } $(, $($rest:tt)*)?) => {
        $crate::declare_params!(@has [$($g)*] $ty; [$i] $($body)*);
        $crate::declare_params!(@has [$($g)*] $ty; [] $($($rest)*)?);
    };
    (@has [$($g:tt)*] $ty:ty; [$($grp:ident)?]
        $kind:ident => $unit:ty $({ $flag:ident })? = $cell:expr $(, $($rest:tt)*)?) => {
        $crate::declare_params!(@one [$($g)*] $ty; [$($grp)?] $kind, $unit);
        $crate::declare_params!(@has [$($g)*] $ty; [$($grp)?] $($($rest)*)?);
    };
    (@has [$($g:tt)*] $ty:ty; [$($grp:ident)?]
        $kind:ident => $unit:ty $({ $flag:ident })? = $cell:expr ; $($rest:tt)*) => {
        $crate::declare_params!(@one [$($g)*] $ty; [$($grp)?] $kind, $unit);
        $crate::declare_params!(@has [$($g)*] $ty; [$($grp)?] $($rest)*);
    };

    (@one [$($g:tt)*] $ty:ty; [] $kind:ident, $unit:ty) => {
        impl<$($g)*> $crate::HasParam<{ $crate::__private::UnitParam::$kind as u16 }> for $ty {
            type Unit = $unit;
        }
    };
    (@one [$($g:tt)*] $ty:ty; [$i:ident] $kind:ident, $unit:ty) => {
        impl<$($g)*> $crate::HasParam<{ $crate::__private::UnitParam::$kind as u16 }> for $ty {
            type Unit = $unit;
        }
        impl<$($g)*> $crate::HasParams<{ $crate::__private::UnitParam::$kind as u16 }> for $ty {}
    };
}
