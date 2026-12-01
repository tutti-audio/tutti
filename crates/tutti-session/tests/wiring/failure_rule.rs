//! The one failure rule (doc 013, "The session graph's surface"): a call that
//! names a key or port that does not exist fails at the call with a named
//! error, never later at the commit and never as silence.

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph::{Cx, ForkByClone, Io, Node, Prepare, SampleRates, Shape, Status};
use tutti_nodes::testing::{Const, Through};
use tutti_session::{Committed, KeyError, Mention, NodeDecl, Session, SetRateError};
use tutti_units::SampleRate;

const RATE: SampleRate = SampleRate::SR_48K;

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(RATE)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// **Every query names the key that is not there.** A key no patch declares is
/// an error carrying that key, and so is a declared node removed by hand,
/// where a count of 0 or a latency of 0 would have read as an answer.
#[test]
fn a_query_of_a_node_that_is_not_there_names_it() {
    let mut s = session();
    assert_eq!(s.node(&"ghost").unwrap_err(), KeyError::Undeclared("ghost"));
    s.patch(NodeDecl::new("gone", ForkByClone(Const::mono(0.5))))
        .unwrap();
    let key = s.key::<ForkByClone<Const>>(&"gone").unwrap();
    s.remove(key).unwrap();
    assert_eq!(s.node(&"gone").unwrap_err(), KeyError::Gone("gone"));
}

/// **A node that is there answers.** The same query on a real node is `Ok`, so
/// the refusal above is the missing key and nothing else.
#[test]
fn a_query_of_a_node_that_is_there_answers() {
    let mut s = session();
    s.patch(NodeDecl::new(
        "through",
        ForkByClone(Through::new(ChannelLayout::STEREO)),
    ))
    .unwrap();
    let facts = s.node(&"through").unwrap();
    assert_eq!(facts.inputs(), 2);
    assert_eq!(facts.outputs(), 2);
    assert_eq!(facts.event_inputs(), 0);
}

/// **A tap or meter source whose port index no `u16` holds is named, not
/// dropped.** Dropped, `open` would have opened a tap with fewer lanes than
/// the caller asked for.
#[test]
fn a_tap_source_past_what_a_port_index_holds_is_refused() {
    use tutti_graph::{MissingSource, TapAlign, TapOptions};
    use tutti_session::TapEndError;
    use tutti_units::Samples;
    let mut s = session();
    s.patch(NodeDecl::new("a", ForkByClone(Const::frame(&[0.5]))))
        .unwrap();
    let a = s.key::<ForkByClone<Const>>(&"a").unwrap().erase();
    let a_end = Mention::new("a");
    let far = a_end.output(70_000);
    let refused = s
        .open_tap(
            &[a_end.output(0), far.clone()],
            TapOptions::new(Samples::new(64)).align(TapAlign::Raw),
        )
        .map(|_| ())
        .unwrap_err();
    assert!(matches!(
        refused,
        TapEndError::Missing(MissingSource::Port { node, .. }) if node == a
    ));
    let refused = s.open_meter(&[far], TapAlign::Raw).map(|_| ()).unwrap_err();
    assert!(matches!(
        refused,
        TapEndError::Missing(MissingSource::Port { .. })
    ));
}

/// A source of silence that runs at `rates` only.
#[derive(Clone, PartialEq)]
struct Rated(SampleRates);

impl Node for Rated {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO).with_rates(self.0)
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
}

/// **A graph re-rates only under nodes that run at the new rate, and a refusal
/// names the node and its rates and leaves the rate alone.** Both ends of a
/// node's range are accepted.
#[test]
fn set_sample_rate_refuses_a_rate_a_node_does_not_run_at_and_keeps_the_rate() {
    let mut s = session();
    let rates = SampleRates::of(SampleRate::SR_44K1, SampleRate::SR_48K);
    s.patch((
        NodeDecl::new("limited", ForkByClone(Rated(rates))),
        NodeDecl::new("through", ForkByClone(Through::new(ChannelLayout::STEREO))),
    ))
    .unwrap();
    let limited = s.key::<ForkByClone<Rated>>(&"limited").unwrap();

    let refused = s.set_sample_rate(SampleRate::SR_96K).unwrap_err();
    assert_eq!(
        refused,
        SetRateError::RateUnsupported {
            node: limited.erase(),
            supported: rates,
            rate: SampleRate::SR_96K,
        }
    );
    assert_eq!(s.sample_rate(), RATE, "unchanged");
    assert_eq!(
        s.commit(),
        Committed::Sent,
        "no re-prepare pends, so the adds commit"
    );

    // Below the range is refused the same way, and both ends are accepted.
    assert!(matches!(
        s.set_sample_rate(SampleRate::SR_22K05),
        Err(SetRateError::RateUnsupported { .. })
    ));
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    assert_eq!(s.sample_rate(), SampleRate::SR_44K1);
    // The second half of the re-prepare lands once a block has run.
    let mut out = [0.0f32];
    for _ in 0..16 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        let _ = s.update();
        if s.commit() != Committed::Retry {
            break;
        }
    }
    s.set_sample_rate(SampleRate::SR_48K).unwrap();
    assert_eq!(s.sample_rate(), SampleRate::SR_48K);
}
