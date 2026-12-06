//! `InletDecl`: audio a thread of your own pushes into the graph, the mirror
//! of the tap. The session makes the ring at the graph's rate and lends the
//! writer.

use tutti_buffers::ChannelLayout;
use tutti_buffers::Interleaved;
use tutti_buffers::InterleavedMut;
use tutti_graph::ReaderGone;
use tutti_session::{
    InletDecl, InletLeaseError, KeyError, MainOutput, Mention, Session, WireStart, Wires,
};
use tutti_units::{SampleRate, Samples};

const RATE: SampleRate = SampleRate::SR_48K;

fn offline() -> Session {
    Session::builder()
        .sample_rate(RATE)
        .build()
        .expect("builds")
}

/// A patch of one stereo inlet under `"in"`, wired to the main output.
fn declare(s: &mut Session, layout: ChannelLayout, capacity: usize) {
    s.patch((
        InletDecl::new("in", layout, Samples::new(capacity)),
        Mention::new("in").connect(MainOutput).unfaded(),
    ))
    .expect("patches");
}

/// Frames pushed to an inlet come out of the graph's outputs in order, then
/// silence once the ring runs dry.
#[test]
fn pushed_frames_reach_the_outputs_in_order() {
    let mut s = offline();
    declare(&mut s, ChannelLayout::STEREO, 256);
    let mut producer = s.inlet_writer(&"in").expect("declared as an inlet");
    let mut tap = s
        .open_main_output_tap(Samples::new(1_024))
        .expect("the sources exist")
        .into_reader();
    let _ = s.update();

    producer
        .push_interleaved(
            Interleaved::new(&[1.0f32, -1.0, 2.0, -2.0, 3.0, -3.0], producer.layout()).unwrap(),
        )
        .expect("the ring is read");
    let mut block = vec![0.0f32; 8 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());

    let mut got = vec![f32::NAN; 8 * 2];
    let layout = tap.layout();
    assert_eq!(
        tap.pop_into(InterleavedMut::new(&mut got, layout).unwrap())
            .unwrap(),
        Samples::new(8)
    );
    assert_eq!(
        got,
        [
            1.0, -1.0, 2.0, -2.0, 3.0, -3.0, //
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0
        ],
        "the three pushed frames, then silence for the frames the ring lacked"
    );
}

/// **A writer takes a block in any sample format**: `i16` frames arrive as
/// the graph's float by the format's conversion rule (`16384` is `0.5`).
#[test]
fn a_writer_takes_a_block_in_another_sample_format() {
    let mut s = offline();
    declare(&mut s, ChannelLayout::STEREO, 64);
    let mut producer = s.inlet_writer(&"in").expect("declared as an inlet");
    let mut tap = s
        .open_main_output_tap(Samples::new(64))
        .expect("the sources exist")
        .into_reader();
    let _ = s.update();
    producer
        .push_interleaved(Interleaved::new(&[16384i16, -16384], producer.layout()).unwrap())
        .expect("the ring is read");
    let mut block = vec![0.0f32; 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    let mut got = vec![f32::NAN; 2];
    let layout = tap.layout();
    tap.pop_into(InterleavedMut::new(&mut got, layout).unwrap())
        .unwrap();
    assert_eq!(got, [0.5, -0.5]);
}

/// **A second lease opens a new ring and disconnects the first writer**: once
/// the old node has left the graph, a push through the first writer answers
/// `ReaderGone`, and the new writer's frames are what the node plays.
#[test]
fn a_second_lease_disconnects_the_first_writer() {
    let mut s = offline();
    declare(&mut s, ChannelLayout::STEREO, 64);
    let mut first = s.inlet_writer(&"in").expect("declared as an inlet");
    let _ = s.update();
    let frame = [0.5f32, 0.5];
    first
        .push_interleaved(Interleaved::new(&frame, first.layout()).unwrap())
        .expect("held while it is the only ring");

    let mut second = s.inlet_writer(&"in").expect("a second lease re-opens");
    // The swap is a crossfade over the declick, and the old node is freed after
    // the update that follows it: a bounded number of blocks past the fade.
    let span = 2 * tutti_graph_node::declick_frames(RATE).get();
    let mut block = vec![0.0f32; span * 2];
    let mut gone = false;
    for _ in 0..4 {
        let _ = s.update();
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
        gone = first.push_interleaved(Interleaved::new(&frame, first.layout()).unwrap())
            == Err(ReaderGone);
        if gone {
            break;
        }
    }
    assert!(gone, "the first writer still reaches a node of the graph");
    second
        .push_interleaved(Interleaved::new(&frame, second.layout()).unwrap())
        .expect("the new ring is read");
}

/// A key that is no inlet is refused by name.
#[test]
fn a_lease_of_another_kind_of_key_is_refused() {
    let mut s = offline();
    declare(&mut s, ChannelLayout::STEREO, 64);
    assert_eq!(
        s.event_inlet_writer(&"in").map(drop),
        Err(InletLeaseError::Key(KeyError::OtherKind("in"))),
        "an audio inlet has no event writer"
    );
    assert_eq!(
        s.inlet_writer(&"other").map(drop),
        Err(InletLeaseError::Key(KeyError::Undeclared("other")))
    );
}

/// **An inlet of an `f64` session carries `FINE` exactly**: the producer
/// pushes `f64` frames, the graph reads them as `f64`, and the render holds
/// the figure `f32` rounds away.
#[test]
fn an_f64_inlet_carries_a_figure_f32_rounds_away() {
    const FINE: f64 = 1.0 + 1.0 / 1_099_511_627_776.0;
    assert_ne!(f64::from(FINE as f32), FINE, "f32 would round FINE away");
    let mut s = Session::builder()
        .float::<f64>()
        .sample_rate(RATE)
        .build()
        .expect("an f64 session builds");
    s.patch((
        InletDecl::new("in", ChannelLayout::MONO, Samples::new(256)),
        Mention::new("in").connect(MainOutput).unfaded(),
    ))
    .expect("patches");
    let mut producer = s.inlet_writer(&"in").expect("declared as an inlet");
    let _ = s.update();

    producer
        .push_interleaved(Interleaved::new(&[FINE; 8], producer.layout()).unwrap())
        .expect("the ring is read");
    let mut block = vec![0.0f64; 8 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    assert!(
        block.chunks(2).all(|frame| frame[0] == FINE),
        "{:?}",
        &block[..4]
    );
}

/// **An inlet does not resample, so a re-prepare to another rate than its
/// ring's is refused**: the graph keeps its rate, as it does for any node that
/// does not run at the rate.
#[test]
fn a_re_prepare_to_another_rate_than_an_inlets_is_refused() {
    let mut s = offline();
    declare(&mut s, ChannelLayout::STEREO, 256);
    let _ = s.update();
    let refused = s.set_sample_rate(SampleRate::SR_44K1);
    assert!(
        refused.is_err(),
        "the graph re-prepared to 44.1 kHz under a 48 kHz inlet"
    );
}
