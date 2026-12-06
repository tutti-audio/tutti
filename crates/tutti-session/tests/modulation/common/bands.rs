//! A node with two params of one kind, for the indexed-address suite.
//!
//! [`Bands`] addresses a `Threshold` at index 0 and another at index 1, each a
//! cell of its own, and writes what port 0 reads to output 0 and what port
//! 1 reads to output 1 (the port's frames under modulation, the knob
//! without it). It is declared as [`BandsConfig`].

use tutti_buffers::ChannelLayout;
use tutti_graph_node::{Cx, Io, Node, ParamInput, Params, Prepare, Shape, Status};
use tutti_units::{Db, UnitParam};

/// Two thresholds, as above.
#[derive(Clone)]
pub struct Bands {
    cells: BandsCells,
}

#[derive(Clone, Debug, Params)]
#[params(node = Bands, cells = BandsCells)]
pub struct BandsConfig {
    #[param(Threshold, default = Db::new(0.0))]
    bands: [Db; 2],
}

impl From<BandsConfig> for Bands {
    fn from(config: BandsConfig) -> Self {
        Self {
            cells: BandsCells::from_config(&config),
        }
    }
}

impl Node for Bands {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::STEREO).param_ports(self.declared_ports())
    }

    fn prepare(&mut self, _: &Prepare) {}

    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        for band in 0..2u8 {
            let read = self.declared_param_at::<{ UnitParam::Threshold as u16 }, _>(&io, band);
            let out = usize::from(band);
            match read {
                ParamInput::Frames { narrow: v, .. } | ParamInput::Smoothing { narrow: v, .. } => {
                    io.output(out).copy_from_slice(v);
                }
                ParamInput::Base => {
                    let base = self.cells.bands[out].load().get();
                    io.output(out).fill(base as f32);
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
