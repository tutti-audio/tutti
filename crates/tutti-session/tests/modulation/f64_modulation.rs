//! A modulation lane drives a declared param on an `f64` session, and the render
//! holds a figure `f32` cannot: the lane's segments are `f32` by spec, the audio
//! they scale is `f64`.

use crate::common::declared::{AmpConfig, DcConfig};

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_modulation::Macro;
use tutti_session::{
    Declarations, Graph, MainOutput, Mention, ModulatorDecl, NodeDecl, RangeDecl, Session,
    WireStart,
};
use tutti_units::LineRange;
use tutti_units::{Amplitude, Bipolar, SampleRate};

const BLOCK: usize = 128;

/// One part in 2^40 above one: past `f32`'s 24-bit significand, inside `f64`'s 53.
const FINE: f64 = 1.0 + 1.0 / 1_099_511_627_776.0;

/// An `f64` session whose `FINE` source runs through a gain of base 1 on
/// `lo..=2`, a macro of `value` routed into the gain at depth 0.25, rendered for
/// twelve blocks: the first output channel.
fn render(lo: f64, value: f64) -> Vec<f64> {
    let mut s = Session::builder()
        .float::<f64>()
        .sample_rate(SampleRate::SR_48K)
        .build()
        .expect("an f64 session builds");
    let dc = NodeDecl::new("dc", DcConfig::new().value(FINE));
    let amp = NodeDecl::new("amp", AmpConfig::new());
    let source = ModulatorDecl::macro_("source", Macro(value));
    let mut d = Declarations::<&'static str, Graph<f64>>::default();
    d.extend([RangeDecl::new(
        amp.ends().volume(),
        LineRange::new(Amplitude::new(lo), Amplitude::new(2.0)).unwrap(),
    )]);
    d.extend([source.modulate(amp.ends().volume(), Bipolar::of(0.25))]);
    d.extend([source]);
    d.extend([Mention::new("dc").connect(Mention::new("amp")).unfaded()]);
    d.extend([Mention::new("amp").connect(MainOutput).unfaded()]);
    d.extend([dc]);
    d.extend([amp]);
    s.patch(d).unwrap();
    for _ in 0..6 {
        let _ = s.update();
    }
    assert_eq!(s.modulation_problems(), vec![], "the declarations apply");

    let mut heard = Vec::new();
    let mut block = vec![0.0f64; BLOCK * 2];
    for _ in 0..12 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
        heard.extend(block.chunks(2).map(|frame| frame[0]));
    }
    heard
}

/// **A route onto a native param on an `f64` session scales `FINE` by the
/// analytic gain.** The gain's base is 1; a macro at 0.5 routed at depth 0.25
/// over the range `0..=2` (span 2) offsets it by `0.25 * 0.5 * 2`, so the render
/// is `FINE * 1.25` in every frame past the lane's start.
#[test]
fn a_route_onto_a_param_scales_an_f64_render_by_the_analytic_gain() {
    assert_ne!(f64::from(FINE as f32), FINE, "f32 would round FINE away");
    for (frame, &x) in render(0.0, 0.5).iter().enumerate().skip(512) {
        assert_eq!(x, FINE * 1.25, "frame {frame}");
    }
}

/// **A declared range reaches the port's cell at `f64`.** The gain's base is 1 and
/// the range is `1 + 2^-30..=2`, a lower bound `f32` rounds to 1. A macro of 0
/// leaves the lane at the base, below the range, so the port clamps to the lower
/// bound: the render is `FINE * (1 + 2^-30)` bit for bit in every frame past the
/// lane's start. An `f32`-rounded bound would render `FINE`.
#[test]
fn a_declared_range_reaches_the_ports_cell_at_f64() {
    let lo = 1.0 + 1.0 / 1_073_741_824.0;
    assert_ne!(f64::from(lo as f32), lo, "f32 loses the lower bound");
    assert_ne!(FINE * lo, FINE, "the figures differ at f64");
    for (frame, &x) in render(lo, 0.0).iter().enumerate().skip(512) {
        assert_eq!(x, FINE * lo, "frame {frame}");
    }
}
