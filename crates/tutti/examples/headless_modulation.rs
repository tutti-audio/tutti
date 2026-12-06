//! Headless modulation: an LFO and an envelope
//! follower on a filter's native params, declared in a patch on an offline
//! session ([`Session::patch`]) and applied by its update.
//!
//! A saw runs through a low-pass SVF. A 2 Hz sine LFO sweeps the cutoff;
//! a follower of a kick (a decaying burst on every half second) raises the
//! resonance on each hit. Then a patch that declares the LFO's depth again
//! republishes the LFO's lane with no plan sent. Prints the output's level per
//! 50 ms window.
//!
//! ```text
//! cargo run -p tutti --example headless_modulation
//! ```
//!
//! The umbrella's, so that it imports as an application does, from `tutti`'s
//! root; what the root does not carry (the node contract, the SVF
//! filter and the oscillator) is named through `tutti::graph` and `tutti::nodes`.

#![allow(
    unreachable_pub,
    reason = "a node declared with `#[derive(Params)]` is the `Node` of its pub config, so it is pub"
)]

use tutti::graph::{Cx, Io, Node, Params, Prepare, Shape, Status};
use tutti::modulation::Lfo;
use tutti::nodes::{OscillatorConfig, OscillatorWave, SvfFilterConfig, SvfType};
use tutti::types::Ballistics;
use tutti::{
    Bipolar, ChannelLayout, Declarations, Error, Hz, InterleavedMut, MainOutput, MaxBlock, Mention,
    ModulatorDecl, NodeDecl, Q, RangeDecl, SampleRate, Samples, Seconds, Session, SessionEvent,
    WireStart,
};
use tutti_units::LineRange;

const RATE: f64 = 48_000.0;

/// What `Session::update` found: faults and dropouts (a refused commit, a
/// plugin that died, a lost block). A host logs them; here they are printed.
fn report(events: Vec<SessionEvent>) {
    for event in events {
        eprintln!("session event: {event:?}");
    }
}
const BLOCK: usize = 512;

/// A kick on the executor's own clock: a burst decaying over 50 ms at the
/// top of every half second.
#[derive(Clone, Debug)]
pub struct Kick {
    cells: KickCells,
}

/// What a [`Kick`] is made from: nothing.
#[derive(Clone, Debug, Params)]
#[params(node = Kick, cells = KickCells)]
pub struct KickConfig {}

impl From<KickConfig> for Kick {
    fn from(config: KickConfig) -> Self {
        Self {
            cells: KickCells::from_config(&config),
        }
    }
}

impl Node for Kick {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        let base = cx.env.frame.get();
        for (i, x) in io.output(0).iter_mut().enumerate() {
            let t = (base + i as u64) % 24_000;
            *x = (1.0 - t as f32 / 2_400.0).max(0.0);
        }
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// `windows` 50 ms windows, printed as their RMS. The session updates
/// between blocks, as a host's frame loop would.
fn play(s: &mut Session, windows: usize) {
    let window = 2_400;
    let mut out = vec![0.0f32; BLOCK];
    let (mut sum, mut n) = (0.0f64, 0usize);
    let mut line = String::new();
    while n < windows * window {
        s.render(&mut InterleavedMut::new(&mut out, ChannelLayout::MONO).unwrap());
        report(s.update());
        for &x in &out {
            sum += f64::from(x) * f64::from(x);
            n += 1;
            if n % window == 0 {
                line.push_str(&format!("{:.3} ", (sum / window as f64).sqrt()));
                sum = 0.0;
            }
        }
    }
    println!("{line}");
}

/// The patch: the saw through the filter on the output, the LFO on the cutoff at
/// `depth` and the kick's follower on the resonance.
fn declare(s: &mut Session, depth: f64) -> Result<(), Error> {
    let saw = NodeDecl::new(
        "saw",
        OscillatorConfig::new(OscillatorWave::Saw).frequency(Hz::new(110.0)),
    );
    let filter = NodeDecl::new(
        "filter",
        SvfFilterConfig::new(ChannelLayout::MONO, SvfType::LowPass)
            .freq(Hz::new(1_000.0))
            .q(Q::new(0.7)),
    );
    let kick = NodeDecl::new("kick", KickConfig::new());
    let wobble = ModulatorDecl::lfo("wobble", Lfo::sine().rate(Hz::new(2.0)));
    let hits = ModulatorDecl::follower(
        "hits",
        Ballistics::new(Seconds::new(0.005), Seconds::new(0.1)).expect("valid times"),
        &kick,
    );
    let mut d = Declarations::default();
    d.extend([RangeDecl::new(
        filter.ends().cutoff(),
        LineRange::new(Hz::new(100.0), Hz::new(4_000.0)).unwrap(),
    )]);
    d.extend([RangeDecl::new(
        filter.ends().q(),
        LineRange::new(Q::new(0.5), Q::new(8.0)).unwrap(),
    )]);
    d.extend([wobble.modulate(filter.ends().cutoff(), Bipolar::of(depth))]);
    d.extend([hits.modulate(filter.ends().q(), Bipolar::of(0.5))]);
    d.extend([wobble]);
    d.extend([hits]);
    d.extend([Mention::new("saw").connect(Mention::new("filter"))]);
    d.extend([Mention::new("filter").connect(MainOutput)]);
    d.extend([saw]);
    d.extend([filter]);
    d.extend([kick]);
    s.patch(d)
        .expect("the patch is checked: every key it names is declared in it");
    Ok(())
}

fn main() -> Result<(), Error> {
    let mut s = Session::builder()
        .sample_rate(SampleRate::of(RATE))
        .outputs(ChannelLayout::MONO)
        .max_block(MaxBlock::of(Samples::new(BLOCK)))
        .build()
        .expect("builds");
    declare(&mut s, 0.2)?;

    // The first update's one plan carries the nodes and their lanes (a target
    // resolves as soon as its node is staged).
    report(s.update());
    assert_eq!(s.modulation_problems(), vec![], "the declarations apply");
    println!("LFO depth 0.2, kick on the resonance:");
    play(&mut s, 20);

    // A depth edit: the LFO's lane reads its depth from a cell, so the wave
    // goes on in phase. It edits no wiring, so the graph holds nothing for a
    // commit and no plan is sent.
    declare(&mut s, 0.45)?;
    let events = s.update();
    assert!(
        !events.iter().any(|e| matches!(e, SessionEvent::Committed)),
        "a depth edit sends no plan"
    );
    report(events);
    println!("LFO depth 0.45:");
    play(&mut s, 20);
    Ok(())
}
