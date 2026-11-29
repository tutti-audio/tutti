//! What a patch's modulation holds and frees across updates, read from the
//! lanes' program cells: an owner's sweep frees a program a block held across
//! its replacement, and a play start republishes a program that carries a
//! rate anchor.

use std::sync::Arc;

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_modulation::{ControlProgram, Law, Lfo, Polarity};
use tutti_nodes::{SvfFilterConfig, SvfType};
use tutti_units::LineRange;
use tutti_units::{Bipolar, Hz};

use crate::{
    Declarations, Graph, MainOutput, Mention, ModulatorDecl, NodeDecl, RangeDecl, Session,
    WireStart,
};

/// A filter's cutoff on `0..=1000` Hz under a sine of `rate` at depth 0.5,
/// the filter on the main output.
fn patch(rate: Hz) -> Declarations<&'static str, Graph> {
    let filter = NodeDecl::new(
        "filter",
        SvfFilterConfig::new(ChannelLayout::MONO, SvfType::LowPass),
    );
    let lfo = ModulatorDecl::lfo("lfo", Lfo::sine().rate(rate));
    let mut d = Declarations::default();
    d.extend([RangeDecl::new(
        filter.ends().cutoff(),
        LineRange::new(Hz::new(0.0), Hz::new(1_000.0)).unwrap(),
    )]);
    d.extend([lfo.modulate(filter.ends().cutoff(), Bipolar::of(0.5))]);
    d.extend([lfo]);
    d.extend([Mention::new("filter").connect(MainOutput).unfaded()]);
    d.extend([filter]);
    d
}

/// Updates until nothing is left to resolve: nodes committed, then lanes.
fn settle(s: &mut Session<&'static str>) {
    for _ in 0..4 {
        let _ = s.update();
    }
    assert_eq!(s.modulation_problems(), vec![], "the declarations apply");
}

/// The program the one lane of the patch holds now.
fn program(s: &Session<&'static str>) -> Arc<ControlProgram> {
    lane(s).1
}

/// The lane's controls and program: the patch has one lane.
fn lane(s: &Session<&'static str>) -> (tutti_nodes::automation::LaneControls, Arc<ControlProgram>) {
    let derived = &s.mods.state.derived;
    assert_eq!(derived.lanes.len(), 1, "one lane");
    let controls = derived
        .lanes
        .values()
        .next()
        .expect("a lane")
        .controls
        .lane();
    (controls.clone(), controls.program())
}

fn session() -> Session<&'static str> {
    Session::builder().build().expect("builds")
}

/// **The update frees a lane's program a block held across its
/// replacement**: a route's polarity edited while a borrow on the lane's cell
/// (a block in progress) is held republishes the lane's program, and once the
/// borrow goes the next update's `Reclaim` phase frees the old one with
/// nothing published again. The lanes are inserted by the apply, not through
/// `Graph::add`, so the session sweeps them itself.
#[test]
fn an_update_frees_a_program_a_block_held_across_a_route_edit() {
    let mut s = session();
    s.patch(patch(Hz::new(2.0))).unwrap();
    settle(&mut s);
    let (lane, _) = lane(&s);
    assert_eq!(lane.retired_programs(), 0, "settled");

    let mut block = lane.probe_reader();
    {
        let _held = block.lend();
        let cutoff = Mention::new("filter").ends::<SvfFilterConfig>().cutoff();
        let polarity = s.polarity_of(&"lfo", &cutoff).unwrap();
        s.set(polarity.to(Polarity::Unipolar)).unwrap();
        let _ = s.update();
        assert_eq!(lane.retired_programs(), 1, "republished, the old held");
    }
    let _ = s.update();
    assert_eq!(lane.retired_programs(), 0, "the update freed it");
}

/// **A play start applies again.** An LFO's rate edit while stopped is dated
/// from an anchor that is only valid within the play epoch: after the edit
/// applies and settles, starting the transport moves the epoch, and the next
/// update republishes the lane's program without the anchor.
#[test]
fn a_play_start_republishes_an_anchored_program() {
    let mut s = session();
    s.patch(patch(Hz::new(2.0))).unwrap();
    settle(&mut s);
    s.patch(patch(Hz::new(3.0))).unwrap();
    let _ = s.update();
    let anchored = program(&s);
    let _ = s.update();
    assert!(Arc::ptr_eq(&anchored, &program(&s)), "steady");

    s.play().expect("room");
    let mut buf = vec![0.0f32; 256];
    s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
    let _ = s.update();
    assert!(
        !Arc::ptr_eq(&anchored, &program(&s)),
        "the play start dropped the anchor from the program"
    );
}

/// **Two writes before an update publish the second, and a pair that ends where
/// it began publishes nothing.**
#[test]
fn two_writes_before_an_update_publish_the_second_value_once() {
    let cutoff = Mention::new("filter").ends::<SvfFilterConfig>().cutoff();
    let mut s = session();
    s.patch(patch(Hz::new(2.0))).unwrap();
    settle(&mut s);
    let settled = program(&s);
    let polarity = s.polarity_of(&"lfo", &cutoff).unwrap();
    let curve = s.curve_of(&"lfo", &cutoff).unwrap();

    s.set(polarity.to(Polarity::Unipolar)).unwrap();
    s.set(polarity.to(Polarity::Bipolar)).unwrap();
    let _ = s.update();
    assert!(
        Arc::ptr_eq(&program(&s), &settled),
        "the first write never reached the lane, and the second changes nothing"
    );

    s.set(curve.to(Law::Hold)).unwrap();
    s.set(curve.to(Law::Smootherstep)).unwrap();
    let _ = s.update();
    assert_eq!(program(&s).layers()[0].amount.curve, Law::Smootherstep);
    let published = program(&s);
    let _ = s.update();
    assert!(
        Arc::ptr_eq(&program(&s), &published),
        "an update with nothing written republishes nothing"
    );
}
