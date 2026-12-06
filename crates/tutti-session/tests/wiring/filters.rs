//! Low-pass filters declared under keys: the one node the value tests address.

use tutti_buffers::ChannelLayout;
use tutti_nodes::{SvfFilterConfig, SvfFilterNode, SvfType};
use tutti_session::{Key, NodeDecl, Session};
use tutti_units::{Hz, Q};

const NAMES: [&str; 8] = ["f0", "f1", "f2", "f3", "f4", "f5", "f6", "f7"];

/// A low-pass filter at `cutoff` and a Q of 0.75.
pub(crate) fn low_pass(cutoff: f64) -> SvfFilterConfig {
    SvfFilterConfig::new(ChannelLayout::MONO, SvfType::LowPass)
        .freq(Hz::new(cutoff))
        .q(Q::new(0.75))
}

/// One low-pass filter per cutoff, declared in one patch (a patch without a
/// key removes its node): the keys, in order.
pub(crate) fn filters<const N: usize>(
    s: &mut Session,
    cutoffs: [f64; N],
) -> [Key<SvfFilterNode<f32>>; N] {
    assert!(N <= NAMES.len(), "names for {} filters", NAMES.len());
    let decls: Vec<_> = cutoffs
        .iter()
        .zip(NAMES)
        .map(|(&cutoff, name)| NodeDecl::new(name, low_pass(cutoff)))
        .collect();
    s.patch(decls).expect("patches");
    std::array::from_fn(|i| s.key::<SvfFilterConfig>(&NAMES[i]).expect("declared"))
}
