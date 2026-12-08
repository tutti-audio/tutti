//! The loop region as a value (`transport_handle().looping()`): a write is
//! staged, the update publishes it as one edit for the next block, and a
//! block that adopts the published tempo, meter, loop and timecode allocates
//! nothing. The project timecode is the same: a write is staged, the update
//! publishes it, and the next block's nodes read it.

use std::sync::Arc;
use tutti_session::Target;

use tutti_buffers::{ChannelLayout, InterleavedMut, MaxBlock};
use tutti_graph_node::{Cx, ForkByClone, Io, Node, Prepare, Shape, Status};
use tutti_music::{
    LoopRange, MeterChange, MeterMap, SmpteFrameRate, SmpteTimecode, TimeSignature, TimecodeHours,
    TimecodeMinutes, TimecodeSeconds,
};
use tutti_session::{MainOutput, Mention, NodeDecl, Session, WireStart as _, Wires as _};
use tutti_tempo::TempoMap;
use tutti_timeline::LoopRegion;
use tutti_units::{Beat, Bpm, Samples};

fn offline() -> Session {
    Session::builder()
        .max_block(MaxBlock::of(Samples::new(512)))
        .build()
        .expect("builds")
}

fn render(s: &mut Session, blocks: usize) {
    let mut block = vec![0.0f32; 512 * 2];
    for _ in 0..blocks {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    }
}

fn region(start: f64, end: f64, armed: bool) -> LoopRegion {
    LoopRegion::new(
        LoopRange::new(Beat::new(start), Beat::new(end)).unwrap(),
        armed,
    )
}

/// **A loop written and updated is the transport's loop region once a block
/// has applied it.**
#[test]
fn a_loop_set_and_updated_is_the_transports_region() {
    let mut s = offline();
    let looping = s.transport_handle().looping();
    s.set(looping.to(region(2.0, 6.0, true))).unwrap();
    let _ = s.update();
    render(&mut s, 1);
    assert_eq!(s.transport_handle().loop_region(), region(2.0, 6.0, true));
}

/// **A read before the update is the pending region, and the engine's is
/// untouched**: even a rendered block does not apply what the update has not
/// published.
#[test]
fn a_loop_read_before_the_update_is_the_pending_region() {
    let mut s = offline();
    let looping = s.transport_handle().looping();
    let default = s.get(looping).unwrap();
    assert!(!default.is_armed(), "the base is the transport's reading");

    s.set(looping.to(region(2.0, 6.0, true))).unwrap();
    assert_eq!(s.get(looping).unwrap(), region(2.0, 6.0, true));
    render(&mut s, 1);
    assert_eq!(s.transport_handle().loop_region(), default);
    let _ = s.update();
    render(&mut s, 1);
    assert_eq!(s.get(looping).unwrap(), region(2.0, 6.0, true));
}

/// **A loop read after the update and before any block is the region sent**,
/// not the engine's earlier one; once a block applies it the reading agrees.
#[test]
fn a_loop_read_after_the_update_and_before_a_block_is_the_region_sent() {
    let mut s = offline();
    let looping = s.transport_handle().looping();
    s.set(looping.to(region(2.0, 6.0, true))).unwrap();
    let _ = s.update();
    assert_eq!(s.get(looping).unwrap(), region(2.0, 6.0, true));
    assert!(
        !s.transport_handle().loop_region().is_armed(),
        "no block yet"
    );
    render(&mut s, 1);
    assert_eq!(s.get(looping).unwrap(), region(2.0, 6.0, true));
    assert_eq!(s.transport_handle().loop_region(), region(2.0, 6.0, true));
}

/// **Writing the region disarmed disarms the loop and keeps its bounds**, in
/// the one edit that carries both.
#[test]
fn a_loop_written_disarmed_disarms_and_keeps_the_bounds() {
    let mut s = offline();
    let looping = s.transport_handle().looping();
    s.set(looping.to(region(2.0, 6.0, true))).unwrap();
    let _ = s.update();
    render(&mut s, 1);
    s.set(looping.modify(|r| LoopRegion::new(r.bounds(), false)))
        .unwrap();
    let _ = s.update();
    render(&mut s, 1);
    let now = s.transport_handle().loop_region();
    assert!(!now.is_armed());
    assert_eq!(now.bounds(), region(2.0, 6.0, true).bounds());
}

/// A source writing the frame count of the project timecode it is lent, or -1.
#[derive(Clone, PartialEq)]
struct TimecodeProbe;

impl Node for TimecodeProbe {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(
            cx.project
                .timecode
                .map_or(-1.0, |timecode| timecode.frame_count() as f32),
        );
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// `01:00:00:00` at 25 fps: frame 90 000 of the day.
fn an_hour_in() -> SmpteTimecode {
    SmpteTimecode::new(
        TimecodeHours::of(1),
        TimecodeMinutes::of(0),
        TimecodeSeconds::of(0),
        0,
        SmpteFrameRate::Fps25,
    )
    .expect("a label")
}

/// What the probe in `s` read in the next block.
fn probed(s: &mut Session) -> f32 {
    let mut block = vec![0.0f32; 512 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    block[0]
}

/// **A project timecode set and updated is what a node reads in the next
/// block, and `None` clears it**: a write alone is read back (pending) and
/// reaches no block; the update publishes it; the engine's own reading is
/// still the old one until a block applies it.
#[test]
fn a_timecode_set_and_updated_is_read_by_a_node_at_the_next_block() {
    let mut s = offline();
    s.patch((
        NodeDecl::new("probe", ForkByClone(TimecodeProbe)),
        Mention::new("probe").connect(MainOutput).unfaded(),
    ))
    .unwrap();
    let _ = s.update();
    assert_eq!(probed(&mut s), -1.0, "no timecode until one is set");

    let timecode = s.transport_handle().timecode();
    assert_eq!(s.get(timecode).unwrap(), None);
    s.set(timecode.to(Some(an_hour_in()))).unwrap();
    assert_eq!(s.get(timecode).unwrap(), Some(an_hour_in()), "pending");
    assert_eq!(probed(&mut s), -1.0, "not published yet");
    let _ = s.update();
    assert_eq!(s.get(timecode).unwrap(), Some(an_hour_in()), "applied");
    assert_eq!(probed(&mut s), 90_000.0);

    s.set(timecode.to(None)).unwrap();
    assert_eq!(s.get(timecode).unwrap(), None, "pending clear");
    assert_eq!(probed(&mut s), 90_000.0, "still in force until updated");
    let _ = s.update();
    assert_eq!(probed(&mut s), -1.0);
}

/// **A block that adopts a published tempo, meter, loop and timecode
/// allocates nothing**: the writes and the update run outside the gate, and the audio
/// side only lends.
#[test]
fn blocks_adopting_published_tempo_meter_and_loop_do_not_allocate() {
    let mut s = offline();
    let handle = s.transport_handle();
    s.set((
        handle
            .tempo()
            .to(TempoMap::constant(Bpm::of(90.0)).unwrap()),
        handle.meter().to(Arc::new(MeterMap::new([MeterChange::new(
            Beat::new(0.0),
            TimeSignature::of(3, 4),
        )]))),
        handle.looping().to(region(0.0, 4.0, true)),
        handle.timecode().to(Some(an_hour_in())),
    ))
    .unwrap();
    let _ = s.update();
    handle.play().unwrap();
    let mut block = vec![0.0f32; 512 * 2];
    for _ in 0..4 {
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    }
    assert_eq!(handle.loop_region(), region(0.0, 4.0, true));
}
