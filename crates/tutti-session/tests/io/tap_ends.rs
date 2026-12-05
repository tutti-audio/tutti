//! A tap, a meter and an analyzer opened on the ends of a patch: a key no
//! patch declares, a node removed by hand and a port its node lacks are each
//! refused at the call by name, and nothing is opened.
//!
//! The graph's own door (`Graph::taps`, `Graph::meters`) keeps its suites
//! (`tap_close.rs`, `analyzer.rs`, `wiring/engine.rs`) for nodes with no key.

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph::{ForkByClone, MissingSource, TapAlign, TapOptions};
use tutti_nodes::testing::Const;
use tutti_session::{KeyError, Mention, NodeDecl, Session, TapEndError};
use tutti_units::{SampleRate, Samples};

/// An offline mono session with one constant 0.25 declared as `"src"`.
fn session() -> Session<&'static str> {
    let mut s = Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(SampleRate::SR_48K)
        .build()
        .expect("builds");
    s.patch(NodeDecl::new("src", ForkByClone(Const::mono(0.25))))
        .expect("patches");
    let _ = s.update();
    s
}

/// The session with `"src"`'s node removed by hand.
fn session_without_node() -> Session<&'static str> {
    let mut s = session();
    let key = s
        .key::<ForkByClone<Const>>(&"src")
        .expect("declared as a constant");
    let _ = s.remove(key).unwrap();
    s
}

fn raw(capacity: usize) -> TapOptions {
    TapOptions::new(Samples::new(capacity)).align(TapAlign::Raw)
}

/// A tap on an end reads what its node writes, as a tap on its port does.
#[test]
fn a_tap_on_an_end_reads_its_nodes_output() {
    let mut s = session();
    let mut tap = s
        .open_tap(&[Mention::new("src").output(0)], raw(64))
        .expect("declared")
        .into_reader();
    let _ = s.update();
    let mut out = [0.0f32];
    for _ in 0..3 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
    }
    let mut got = [f32::NAN; 8];
    let layout = tap.layout();
    assert_eq!(
        tap.pop_into(InterleavedMut::new(&mut got, layout).unwrap())
            .unwrap(),
        Samples::new(3)
    );
    assert_eq!(got[..3], [0.25; 3]);
}

/// A key no patch declares is `Undeclared`, for a tap and for a meter.
#[test]
fn an_undeclared_key_is_refused_by_a_tap_and_a_meter() {
    let mut s = session();
    let ghost = [Mention::new("ghost").output(0)];
    assert_eq!(
        s.open_tap(&ghost, raw(64)).err(),
        Some(TapEndError::Key(KeyError::Undeclared("ghost")))
    );
    assert_eq!(
        s.open_meter(&ghost, TapAlign::Raw).err(),
        Some(TapEndError::Key(KeyError::Undeclared("ghost")))
    );
}

/// A node removed by hand is `Gone`, for a tap and for a meter.
#[test]
fn a_node_removed_by_hand_is_refused_by_a_tap_and_a_meter() {
    let mut s = session_without_node();
    let end = [Mention::new("src").output(0)];
    assert_eq!(
        s.open_tap(&end, raw(64)).err(),
        Some(TapEndError::Key(KeyError::Gone("src")))
    );
    assert_eq!(
        s.open_meter(&end, TapAlign::Raw).err(),
        Some(TapEndError::Key(KeyError::Gone("src")))
    );
}

/// An output past the node's width is `Missing`, for a tap and for a meter.
#[test]
fn a_port_the_node_lacks_is_refused_by_a_tap_and_a_meter() {
    let mut s = session();
    let node = s.node(&"src").expect("declared");
    assert_eq!(node.outputs(), 1);
    let past = [Mention::new("src").output(1)];
    assert!(matches!(
        s.open_tap(&past, raw(64)),
        Err(TapEndError::Missing(MissingSource::Port {
            port: 1,
            width: 1,
            ..
        }))
    ));
    assert!(matches!(
        s.open_meter(&past, TapAlign::Raw),
        Err(TapEndError::Missing(MissingSource::Port {
            port: 1,
            width: 1,
            ..
        }))
    ));
}

#[cfg(feature = "analyze")]
mod analyzer {
    use super::*;
    use tutti_measure::PeakConfig;
    use tutti_session::AnalyzerError;

    fn peak() -> PeakConfig {
        PeakConfig::new(Samples::new(64))
    }

    #[test]
    fn an_undeclared_key_is_refused_by_an_analyzer() {
        let mut s = session();
        let refused = s
            .open_analyzer(&[Mention::new("ghost").output(0)], peak(), raw(64))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                AnalyzerError::End(TapEndError::Key(KeyError::Undeclared("ghost")))
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn a_node_removed_by_hand_is_refused_by_an_analyzer() {
        let mut s = session_without_node();
        let refused = s
            .open_analyzer(&[Mention::new("src").output(0)], peak(), raw(64))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                AnalyzerError::End(TapEndError::Key(KeyError::Gone("src")))
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn a_port_the_node_lacks_is_refused_by_an_analyzer() {
        let mut s = session();
        let refused = s
            .open_analyzer(&[Mention::new("src").output(1)], peak(), raw(64))
            .unwrap_err();
        assert!(
            matches!(
                refused,
                AnalyzerError::End(TapEndError::Missing(MissingSource::Port { port: 1, .. }))
            ),
            "{refused:?}"
        );
    }
}
