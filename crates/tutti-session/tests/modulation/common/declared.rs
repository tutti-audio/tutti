//! Nodes for the modulation a patch declares: a source that shows the value its
//! param lane delivers, and a source with a burst for a follower to follow.

#![allow(dead_code)]

use tutti_buffers::ChannelLayout;
use tutti_graph::{Cx, Io, Node, Prepare, Shape, Status, declare_params};
use tutti_units::Hz;

/// A mono source whose output is its `Cutoff` param port's value: the lane's
/// frames under modulation, the knob without it.
#[derive(Clone)]
pub struct Level {
    cells: LevelCells,
}

declare_params!([] Level, LevelConfig, LevelCells {
    params { Cutoff => cutoff: Hz = Hz::new(0.5) }
});

impl From<LevelConfig> for Level {
    fn from(config: LevelConfig) -> Self {
        Self {
            cells: LevelCells::from_config(&config),
        }
    }
}

impl Node for Level {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        match io.param(0).narrowed() {
            Some(v) => io.output(0).copy_from_slice(v),
            None => {
                let knob = self.declared_base(0).unwrap_or(0.0);
                io.output(0).fill(knob as f32);
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

/// A stereo source of `level / 10` on executor frames `[from, to)`, else 0.
#[derive(Clone)]
pub struct Burst {
    from: u64,
    to: u64,
    level: u64,
    cells: BurstCells,
}

declare_params!([] Burst, BurstConfig, BurstCells {
    options { from: u64 = 4_800, to: u64 = 7_200, level: u64 = 8 }
});

impl From<BurstConfig> for Burst {
    fn from(config: BurstConfig) -> Self {
        Self {
            from: config.from,
            to: config.to,
            level: config.level,
            cells: BurstCells::from_config(&config),
        }
    }
}

impl Node for Burst {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::STEREO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let base = cx.env.frame.get();
        let level = self.level as f32 / 10.0;
        for c in 0..2 {
            for (i, x) in io.output(c).iter_mut().enumerate() {
                let f = base + i as u64;
                *x = if (self.from..self.to).contains(&f) {
                    level
                } else {
                    0.0
                };
            }
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// A second node type with a cutoff at the address `Level`'s has.
#[derive(Clone)]
pub struct Hum {
    cells: HumCells,
}

declare_params!([] Hum, HumConfig, HumCells {
    params { Cutoff => cutoff: Hz = Hz::new(1_000.0) }
});

impl From<HumConfig> for Hum {
    fn from(config: HumConfig) -> Self {
        Self {
            cells: HumCells::from_config(&config),
        }
    }
}

impl Node for Hum {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

/// A node that halves its input: its output differs from its aligned input, so
/// a mix between them is audible.
#[derive(Clone)]
pub struct Halve {
    layout: ChannelLayout,
    cells: HalveCells,
}

declare_params!([] Halve, HalveConfig, HalveCells {
    required { layout: ChannelLayout }
});

impl From<HalveConfig> for Halve {
    fn from(config: HalveConfig) -> Self {
        Self {
            layout: config.layout,
            cells: HalveCells::from_config(&config),
        }
    }
}

impl Node for Halve {
    fn shape(&self) -> Shape {
        Shape::through_unassigned(self.layout)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        let (ins, mut outs) = io.split();
        for (o, &x) in outs.get(0).iter_mut().zip(ins.get(0)) {
            *o = x * 0.5;
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}
