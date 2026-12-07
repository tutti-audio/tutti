//! Indexed param addresses through the session:
//! `Session::set` reaches a node's second param of a kind (`Threshold` at the
//! second index) without touching its first. A modulation route to an index is
//! pinned on the multiband compressor (`tests/nodes/multiband_params.rs`).

use crate::offline::offline_48k;
use tutti_session::Target;

use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_session::{MainOutput, Mention, NodeDecl, Session, ValueErrorKind, WireStart, Wires};
use tutti_units::Db;

use crate::common::bands::BandsConfig;

/// Renders `frames` frames from a rolling transport, in blocks of 128;
/// returns the two output channels.
fn render(s: &mut Session, frames: usize) -> [Vec<f32>; 2] {
    s.play().expect("room");
    let mut all = [Vec::new(), Vec::new()];
    let mut buf = vec![0.0f32; 128 * 2];
    for _ in 0..frames / 128 {
        s.render(&mut InterleavedMut::new(&mut buf, ChannelLayout::STEREO).unwrap());
        for frame in buf.as_chunks::<2>().0 {
            all[0].push(frame[0]);
            all[1].push(frame[1]);
        }
    }
    all
}

/// `Session::set` writes the cell of the index it names and no other,
/// and the node reads it: the render shows each band's own value.
#[test]
fn a_write_reaches_the_index_it_names() {
    let mut s = offline_48k();
    s.patch((
        NodeDecl::new(
            "bands",
            BandsConfig::new().bands([Db::new(100.0), Db::new(500.0)]),
        ),
        Mention::new("bands").connect(MainOutput).unfaded(),
    ))
    .expect("patches");
    let node = s.key::<BandsConfig>(&"bands").expect("declared");
    let _ = s.update();

    let [a, b] = render(&mut s, 256);
    assert!(a.iter().all(|&x| x == 100.0) && b.iter().all(|&x| x == 500.0));

    // A write ramps over the declick, then holds.
    s.set(node.threshold_at(1).to(Db::new(-6.0))).unwrap();
    let _ = render(&mut s, 512);
    let [a, b] = render(&mut s, 256);
    assert!(a.iter().all(|&x| x == 100.0), "band 0 did not move");
    assert!(b.iter().all(|&x| x == -6.0), "band 1 took the write");

    // A bare `UnitParam` is index 0.
    s.set(node.threshold().to(Db::new(-12.0))).unwrap();
    let _ = render(&mut s, 512);
    let [a, b] = render(&mut s, 256);
    assert!(a.iter().all(|&x| x == -12.0));
    assert!(b.iter().all(|&x| x == -6.0));

    // An index the node lacks takes nothing.
    assert_eq!(
        s.set(node.threshold_at(2).to(Db::new(99.0)))
            .unwrap_err()
            .kind,
        ValueErrorKind::NoSuchTarget
    );
    let [a, b] = render(&mut s, 256);
    assert!(a.iter().all(|&x| x == -12.0) && b.iter().all(|&x| x == -6.0));
}
