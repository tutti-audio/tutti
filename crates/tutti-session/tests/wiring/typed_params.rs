//! Typed params on keys: `lp.cutoff()` is a
//! reference whose value is in the unit the node declares, `Session::set`
//! takes it with a value of that unit and says why it refused, and a host's
//! own node is declared with a cells config.

#[cfg(feature = "export")]
use crate::bounced::first_frames;
use crate::filters::{filters, low_pass};
use tutti_buffers::InterleavedMut;
use tutti_buffers::{ChannelLayout, ChannelTopology};
#[cfg(feature = "export")]
use tutti_fixtures::WavePlanes;
use tutti_graph_node::{Cx, Io, Node, Prepare, Shape, Status};
use tutti_nodes::{CompressorConfig, CompressorControls, KeySource, SvfFilterConfig};
use tutti_session::Target;
use tutti_session::{MainOutput, Mention, NodeDecl, Session, WireStart as _, Wires};
use tutti_units::{Db, Hz, Q, SampleRate, Seconds, UnitAddr, UnitParam};

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// **A key's param method names the param it is called for, at the address
/// the node declares it at**, whatever the node: the kind is the method's,
/// the index 0, and the node is the key's. (An index other than 0 is a
/// node's `_at` method, held in `modulation/indexed_params.rs`.)
#[test]
fn a_keys_param_methods_name_their_kind_and_index() {
    let mut s = session();
    let [lp] = filters(&mut s, [1_000.0]);
    let cutoff = lp.cutoff();
    assert_eq!(cutoff.node(), lp.erase());
    assert_eq!(cutoff.addr(), UnitAddr::first(UnitParam::Cutoff));
    assert_eq!(lp.q().addr(), UnitAddr::first(UnitParam::Q));
    assert_eq!(lp.gain_db().addr(), UnitAddr::first(UnitParam::GainDb));
}

/// **A write through a key's param reaches the node's cell, in its unit**:
/// the filter's own control reads what `set` wrote.
#[test]
fn a_write_reaches_the_cell_the_key_names() {
    let mut s = session();
    s.patch((
        NodeDecl::new("lp", low_pass(1_000.0)),
        NodeDecl::new(
            "comp",
            CompressorConfig::new(ChannelTopology::MONO)
                .key(KeySource::Sidechain)
                .controls(CompressorControls {
                    threshold: Db::new(-20.0),
                    ratio: tutti_units::CompressionRatio::new(4.0),
                    attack: Seconds::new(0.01),
                    release: Seconds::new(0.1),
                    ..CompressorControls::DEFAULT
                }),
        ),
    ))
    .unwrap();
    let lp = s.key::<SvfFilterConfig>(&"lp").unwrap();
    let comp = s.key::<CompressorConfig>(&"comp").unwrap();
    s.set(lp.cutoff().to(Hz::new(2_500.0))).unwrap();
    s.set(lp.q().to(Q::new(1.5))).unwrap();
    assert_eq!(s.get(lp.cutoff()).unwrap(), Hz::new(2_500.0));
    assert_eq!(s.get(lp.q()).unwrap(), Q::new(1.5));
    assert_eq!(s.get(lp.gain_db()).unwrap(), Db::new(0.0), "the rest stays");

    // A `Seconds` param is an `f64` cell: the write is exact for a value an
    // `f32` holds.
    s.set(comp.attack().to(Seconds::new(0.25))).unwrap();
    assert_eq!(s.get(comp.attack()).unwrap(), Seconds::new(0.25));
}

/// A host's node with one param, a `Hz` cutoff.
#[derive(Clone)]
pub struct Mine {
    cells: MineCells,
}

#[derive(Clone, Debug, tutti_graph_node::Params)]
#[params(node = Mine, cells = MineCells)]
pub struct MineConfig {
    #[param(Cutoff, default = Hz::new(100.0))]
    cutoff: Hz,
}

impl From<MineConfig> for Mine {
    fn from(config: MineConfig) -> Self {
        Self {
            cells: MineCells::from_config(&config),
        }
    }
}

impl Node for Mine {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        // An output sample is an `f32`.
        io.output(0).fill(self.cells.cutoff.load().get() as f32);
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

/// **A host's node declared with a cells config is addressed and forks from its values**:
/// its key has the typed method its declaration gives, a set reaches the live node, and a
/// fork of it starts from the value set.
#[test]
fn a_params_wrapped_node_is_addressed_and_forks_from_its_values() {
    let mut s = session();
    s.patch((
        NodeDecl::new("mine", MineConfig::new()),
        Mention::new("mine").connect(MainOutput).unfaded(),
    ))
    .unwrap();
    let mine = s.key::<MineConfig>(&"mine").unwrap();
    let _ = s.update();

    s.set(mine.cutoff().to(Hz::new(440.0))).unwrap();
    assert_eq!(s.get(mine.cutoff()).unwrap(), Hz::new(440.0));
    let mut live = [0.0f32];
    s.render(&mut InterleavedMut::one_frame(&mut live).unwrap());
    assert_eq!(live, [440.0], "the live node reads it");

    #[cfg(feature = "export")]
    {
        let fork = s.bounce(first_frames(1)).expect("a Params node forks");
        s.set(mine.cutoff().to(Hz::new(880.0))).unwrap();
        let forked = s
            .apply(tutti_fixtures::block_on(fork))
            .unwrap()
            .into_main_output()
            .to_planes();
        assert_eq!(forked, [[440.0]], "the fork has the value set at the fork");
    }
}
