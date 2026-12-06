//! A wire option lands on the last wire of a list and on no other, whether the list is
//! still a chain or ended at a port.

use super::*;
use tutti_units::{Gain, Samples};

/// A chain of two wires, neither with an option.
fn chain() -> Chain<&'static str> {
    let one = Mention::new("a").connect(Mention::new("b")).wires;
    Chain {
        wires: vec![one[0].clone(), one[0].clone()],
    }
}

/// What each wire of `wires` has set, in order.
fn options(wires: &[WireDecl<&'static str>]) -> Vec<(bool, Option<Gain>, Option<Samples>)> {
    wires
        .iter()
        .map(|w| (w.unfaded, w.initial, w.delay))
        .collect()
}

/// **`unfaded`, `feedback` and `initial_gain` of a `Chain` apply to its last wire only.**
#[test]
fn a_chains_options_apply_to_its_last_wire_only() {
    let gain = Gain::new(0.5);
    let delay = Samples::new(64);
    let wires = chain().unfaded().feedback(delay).initial_gain(gain).wires;
    assert_eq!(
        options(&wires),
        [(false, None, None), (true, Some(gain), Some(delay))]
    );
}

/// **The same options of a `Connected` apply to its last wire only.**
#[test]
fn a_connecteds_options_apply_to_its_last_wire_only() {
    let gain = Gain::new(0.5);
    let delay = Samples::new(64);
    let ended = chain().ended::<ChannelWire, ToNode>();
    let wires = ended.unfaded().feedback(delay).initial_gain(gain).wires;
    assert_eq!(
        options(&wires),
        [(false, None, None), (true, Some(gain), Some(delay))]
    );
}
