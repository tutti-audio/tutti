//! The compensation figures a session publishes (the pre-roll table and the
//! total latency): a graph where nothing reports latency has none. The figures
//! of main output channels fed by hand are pinned by the unit tests of
//! `session::graph_tests` (a latent branch's total and table, published before
//! the first block) and `session::hand_wired_tests` (a re-rate republishes
//! them with the plan).

use tutti_buffers::ChannelLayout;
use tutti_graph::ForkByClone;
use tutti_nodes::testing::Const;
use tutti_session::{MainOutput, Mention, NodeDecl, Session, WireStart as _};
use tutti_units::{SampleRate, Samples};

const RATE: SampleRate = SampleRate::SR_44K1;

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .sample_rate(RATE)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// **A graph where nothing reports latency has no figure to display**: the
/// total is zero and the table has a zero per output.
#[test]
fn a_graph_with_no_latency_reports_none() {
    let mut s = session();
    s.patch((
        NodeDecl::new("a", ForkByClone(Const::mono(1.0))),
        Mention::new("a").connect(MainOutput),
    ))
    .unwrap();
    let _ = s.update();

    assert_eq!(s.latency(), Samples::new(0));
    assert!(
        s.compensation()
            .to_vec()
            .iter()
            .all(|c| *c == Samples::new(0)),
        "no channel pre-rolls"
    );
}
