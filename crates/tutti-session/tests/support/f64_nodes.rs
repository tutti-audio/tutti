//! Two nodes in any sample format and a figure `f32` cannot hold: what the
//! `f64` session tests render.

#![allow(dead_code, reason = "each area binary uses the nodes it needs")]

use std::marker::PhantomData;
use tutti_buffers::ChannelLayout;
use tutti_buffers::Float;
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Params, Prepare, Shape, Status};
use tutti_session::{Clock, Key, MainOutput, Mention, NodeDecl, Session, WireStart, Wires};
use tutti_units::{Amplitude, UnitParam};

/// One part in 2^40 above one: past `f32`'s 24-bit significand, inside `f64`'s 53.
pub(crate) const FINE: f64 = 1.0 + 1.0 / 1_099_511_627_776.0;

/// A constant source in any sample format.
#[derive(Clone, PartialEq)]
pub(super) struct Dc(pub f64);

impl<F: Float> Node<F> for Dc {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        io.output(0).fill(F::from_f64(self.0));
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// Multiplies a mono signal by its `Amplitude` param, in any sample format.
#[derive(Clone)]
pub struct Gain<F: Float> {
    cells: GainCells,
    float: PhantomData<fn() -> F>,
}

#[derive(Clone, Debug, Params)]
#[params(node = Gain<F>, cells = GainCells, node_generics(F: Float))]
pub struct GainConfig {
    #[param(Volume, default = Amplitude::UNITY)]
    volume: Amplitude,
}

impl<F: Float> From<GainConfig> for Gain<F> {
    fn from(config: GainConfig) -> Self {
        Self {
            cells: GainCells::from_config(&config),
            float: PhantomData,
        }
    }
}

impl<F: Float> Node<F> for Gain<F> {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_, F>) -> Status {
        let lane = self
            .declared_param::<{ UnitParam::Volume as u16 }, _>(&io)
            .narrowed();
        let knob = self.cells.volume.load().get();
        let (ins, mut outs) = io.split();
        let (heard, out) = (ins.get(0), outs.get(0));
        match lane {
            // The driven lane, a gain per frame.
            Some(lane) => {
                for ((o, &x), &g) in out.iter_mut().zip(heard).zip(lane) {
                    *o = x * g;
                }
            }
            // The cell holds an `f32` word, widened once per block.
            None => {
                let g = F::from_f64(knob);
                for (o, &x) in out.iter_mut().zip(heard) {
                    *o = x * g;
                }
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}

    fn param_base(&self, k: usize) -> Option<f64> {
        self.declared_base(k)
    }
}

/// `FINE` through one gain per name of `gains` (each at unity) into the main
/// output, with no fade: the gains' keys, in order.
pub(crate) fn fine_through_gains<C: Clock<Float = f64>>(
    session: &mut Session<&'static str, C>,
    gains: &[&'static str],
) -> Vec<Key<Gain<f64>>> {
    let lanes: Vec<_> = gains
        .iter()
        .map(|&name| {
            (
                NodeDecl::new(name, GainConfig::new()),
                Mention::new("dc")
                    .output(0)
                    .connect(Mention::new(name).input(0))
                    .unfaded(),
                Mention::new(name).connect(MainOutput).unfaded(),
            )
        })
        .collect();
    session
        .patch((NodeDecl::new("dc", ForkByClone(Dc(FINE))), lanes))
        .expect("patches");
    gains
        .iter()
        .map(|name| session.key::<GainConfig>(name).expect("declared"))
        .collect()
}
