//! `Cx::project`: the project's meter, tempo map and timecode, lent by the
//! host for a block, reach every node, on the one-participant executor and on every
//! participant of a pool.
//!
//! Each meter probe writes the beats per bar of the meter it reads at beat 9,
//! or -1 when the block has none. Under 4/4 then 7/8 from beat 8 that is 7.
//! Each tempo probe writes the map's tempo at beat 9 in BPM, or -1 when the
//! block has none. Each timecode probe writes the frame count of the timecode
//! (`SmpteTimecode::frame_count`), or -1 when the block has none.
//!
//! `render_graph` lends what the clock's `project` holds.

use tutti_graph::{
    Editor, Executor, OutputPort, PortSource, render_graph, testing as common,
    testing::WireDeclared,
};

use common::{WORKERS, test_pool};
use tutti_buffers::{ChannelLayout, MaxBlock, Planes, PlanesMut};
use tutti_graph_node::{
    Cx, Io, Node, NodeKey, Prepare, ProjectValues, RenderClock, Shape, Status, TransportChanges,
    TransportPosition, Unforkable,
};
use tutti_music::{
    Meter, MeterChange, MeterMap, SmpteFrameRate, SmpteTimecode, TimeSignature, TimecodeHours,
    TimecodeMinutes, TimecodeSeconds,
};
use tutti_tempo::{TempoMap, TempoPoint, Transition};
use tutti_units::{Beat, Bpm, SampleRate, Samples};

const MAX_BLOCK: usize = 64;
const PROBES: u64 = 24;

/// A node writing what `read` makes of its `Cx`.
struct Probe(fn(&Cx<'_>) -> f32);

fn beats_per_bar(cx: &Cx<'_>) -> f32 {
    cx.project
        .meter
        .map_or(-1.0, |m| m.at(Beat::new(9.0)).beats_per_bar().get() as f32)
}

fn tempo_at_beat_9(cx: &Cx<'_>) -> f32 {
    cx.project
        .tempo
        .map_or(-1.0, |t| t.tempo_at(Beat::new(9.0)).get() as f32)
}

fn timecode_frames(cx: &Cx<'_>) -> f32 {
    cx.project.timecode.map_or(-1.0, |t| t.frame_count() as f32)
}

/// `01:00:00:00` at 25 fps: 90 000 frames from the start of the day.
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

impl Node for Probe {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill((self.0)(cx));
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// `PROBES` probes of `read` on `workers` participants (one-participant for
/// one), committed and applied.
fn rig(workers: usize, read: fn(&Cx<'_>) -> f32) -> Executor<f32> {
    let (mut ed, mut exec) = Editor::new(Prepare::new(
        SampleRate::SR_48K,
        MaxBlock::of(Samples::new(MAX_BLOCK)),
    ));
    if workers > 1 {
        exec.set_pool(Some(test_pool(workers)));
    }
    for k in 1..=PROBES {
        ed.insert(NodeKey(k), "probe", Unforkable(Probe(read)));
    }
    ed.wire_declared_outputs(
        (1..=PROBES).map(|k| PortSource::Node(OutputPort::new(NodeKey(k), 0))),
    )
    .unwrap();
    ed.commit().expect("commits");
    exec.apply_pending();
    assert_eq!(exec.is_parallel(), workers > 1, "{workers} workers");
    exec
}

/// One block of `PROBES` probes of `read` on `workers` participants, rendered
/// with `project`: each probe's output.
fn render(workers: usize, read: fn(&Cx<'_>) -> f32, project: ProjectValues<'_>) -> Vec<Vec<f32>> {
    let mut exec = rig(workers, read);
    let mut chans = vec![vec![0.0f32; MAX_BLOCK]; PROBES as usize];
    let mut outs: Vec<&mut [f32]> = chans.iter_mut().map(Vec::as_mut_slice).collect();
    exec.render_applied(
        MAX_BLOCK,
        &TransportPosition::default(),
        &TransportChanges::NONE,
        &[],
        &mut outs,
        project,
    );
    chans
}

/// 4/4, then 7/8 from beat 8.
fn four_four_then_seven_eight() -> MeterMap {
    MeterMap::new([
        MeterChange::new(Beat::new(0.0), TimeSignature::of(4, 4)),
        MeterChange::new(Beat::new(8.0), TimeSignature::of(7, 8)),
    ])
}

/// 120 BPM, then 90 from beat 8.
fn a_tempo_map() -> TempoMap {
    TempoMap::new([
        TempoPoint {
            beat: Beat::new(0.0),
            tempo: Bpm::of(120.0),
            transition: Transition::Step,
        },
        TempoPoint {
            beat: Beat::new(8.0),
            tempo: Bpm::of(90.0),
            transition: Transition::Step,
        },
    ])
    .expect("a map")
}

/// A clock that moves nowhere and lends `project` through the one entry, or
/// the default's none.
struct Lending(Option<(MeterMap, TempoMap, SmpteTimecode)>);

impl RenderClock for Lending {
    fn advance(&self, _: Samples) {}
    fn graph_block(&self) -> (TransportPosition, TransportChanges) {
        (TransportPosition::default(), TransportChanges::NONE)
    }
    fn project(&self) -> ProjectValues<'_> {
        self.0
            .as_ref()
            .map_or(ProjectValues::NONE, |(m, t, c)| ProjectValues {
                meter: Some(m),
                tempo: Some(t),
                timecode: Some(*c),
            })
    }
}

/// Renders one block of `read` probes through `render_graph` under `clock`.
fn render_through(clock: &Lending, read: fn(&Cx<'_>) -> f32) -> Vec<Vec<f32>> {
    let mut exec = rig(1, read);
    let mut chans = vec![vec![0.0f32; MAX_BLOCK]; PROBES as usize];
    render_graph(
        clock,
        &mut exec,
        Planes::default(),
        PlanesMut::from_vecs(&mut chans).expect("planes"),
    );
    chans
}

/// **A node reads the meter the block was lent, with no pool or on a pool**, and
/// none when the host lends none.
#[test]
fn a_node_reads_the_meter_the_block_was_lent() {
    let map = four_four_then_seven_eight();
    for workers in std::iter::once(1).chain(WORKERS) {
        for (meter, want) in [(Some(&map), 7.0), (None, -1.0)] {
            for (p, chan) in render(
                workers,
                beats_per_bar,
                ProjectValues {
                    meter,
                    ..ProjectValues::NONE
                },
            )
            .iter()
            .enumerate()
            {
                assert!(
                    chan.iter().all(|&x| x == want),
                    "probe {p}, {workers} workers: wanted {want}, read {:?}",
                    &chan[..2]
                );
            }
        }
    }
}

/// **A node reads the tempo map the block was lent, with no pool or on a pool**, and
/// none when the host lends none. 120 BPM, then 90 from beat 8: 90 at beat 9.
#[test]
fn a_node_reads_the_tempo_map_the_block_was_lent() {
    let map = a_tempo_map();
    for workers in std::iter::once(1).chain(WORKERS) {
        for (tempo, want) in [(Some(&map), 90.0), (None, -1.0)] {
            for (p, chan) in render(
                workers,
                tempo_at_beat_9,
                ProjectValues {
                    tempo,
                    ..ProjectValues::NONE
                },
            )
            .iter()
            .enumerate()
            {
                assert!(
                    chan.iter().all(|&x| x == want),
                    "probe {p}, {workers} workers: wanted {want}, read {:?}",
                    &chan[..2]
                );
            }
        }
    }
}

/// **A node reads the timecode the block was lent, with no pool or on a pool,
/// bit for bit**: `01:00:00:00` at 25 fps is frame 90 000 of the day on every
/// probe of every participant count, and none when the host lends none.
#[test]
fn a_node_reads_the_timecode_the_block_was_lent_the_same_at_every_participant_count() {
    let lent = |timecode| ProjectValues {
        timecode,
        ..ProjectValues::NONE
    };
    let serial = render(1, timecode_frames, lent(Some(an_hour_in())));
    for workers in WORKERS {
        let pooled = render(workers, timecode_frames, lent(Some(an_hour_in())));
        for (p, (a, b)) in serial.iter().zip(&pooled).enumerate() {
            assert!(
                a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()),
                "probe {p}, {workers} workers"
            );
        }
    }
    for (timecode, want) in [(Some(an_hour_in()), 90_000.0), (None, -1.0)] {
        for (p, chan) in serial_block_lent(timecode).iter().enumerate() {
            assert!(
                chan.iter().all(|&x| x == want),
                "probe {p}: wanted {want}, read {:?}",
                &chan[..2]
            );
        }
    }
}

/// One serial block of timecode probes lent `timecode`.
fn serial_block_lent(timecode: Option<SmpteTimecode>) -> Vec<Vec<f32>> {
    render(
        1,
        timecode_frames,
        ProjectValues {
            timecode,
            ..ProjectValues::NONE
        },
    )
}

/// **`render_graph` lends the clock's `project` to every node**: a clock
/// holding the 7/8 meter, the 90 BPM map and `01:00:00:00` reads 7, 90 and
/// 90 000 at beat 9, and a clock with the default reads -1 for all three.
#[test]
fn render_graph_lends_the_clocks_project_values() {
    let lending = Lending(Some((
        four_four_then_seven_eight(),
        a_tempo_map(),
        an_hour_in(),
    )));
    let none = Lending(None);
    for (clock, read, want) in [
        (&lending, beats_per_bar as fn(&Cx<'_>) -> f32, 7.0),
        (&lending, tempo_at_beat_9, 90.0),
        (&lending, timecode_frames, 90_000.0),
        (&none, beats_per_bar, -1.0),
        (&none, tempo_at_beat_9, -1.0),
        (&none, timecode_frames, -1.0),
    ] {
        for (p, chan) in render_through(clock, read).iter().enumerate() {
            assert!(
                chan.iter().all(|&x| x == want),
                "probe {p}: wanted {want}, read {:?}",
                &chan[..2]
            );
        }
    }
}
