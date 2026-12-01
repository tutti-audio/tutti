//! Declicked wiring (doc 030 section 4): a wire a patch declares fades in over
//! `DECLICK`, and a wire it leaves out and the edges of a removed node fade out
//! over the same span, leaving the plan when the fade has ended. A wire
//! declared `.unfaded()` opts out, in and out.
//!
//! Every figure is analytic: a constant of 1.0 through an edge whose weight is
//! the smootherstep `x³(6x² − 15x + 10)` at `x = (j + 1) / 241` at fade frame
//! `j` (240 frames, `DECLICK` at 48 kHz), one frame per render call, so the
//! position of every sample is exact.

use crate::committed::committed;
use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_graph::{ForkByClone, declick_frames};
use tutti_nodes::testing::Const;
use tutti_session::{
    Declarations, Graph, KeyError, MainOutput, Mention, NodeDecl, Session, WireStart as _,
};
use tutti_units::SampleRate;

/// `DECLICK` at the session's 48 kHz.
const SPAN: usize = 240;

/// The smootherstep of frame `j` of the fade.
fn smooth(j: usize) -> f64 {
    let x = (j + 1) as f64 / (SPAN + 1) as f64;
    x * x * x * (6.0 * x * x - 15.0 * x + 10.0)
}

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// `n` frames of output channel 0, one render call each.
fn frames(s: &mut Session, n: usize) -> Vec<f32> {
    (0..n)
        .map(|_| {
            let mut frame = [f32::NAN; 2];
            s.render(&mut InterleavedMut::one_frame(&mut frame).unwrap());
            frame[0]
        })
        .collect()
}

/// The source `name` of `level`, wired to the main output: with no fade when
/// `wire` is `Some(true)`, over the declick when `Some(false)`, not wired when
/// `None`.
fn source(name: &'static str, level: f32, wire: Option<bool>) -> Declarations<&'static str, Graph> {
    let mut d = Declarations::default();
    d.extend([NodeDecl::new(name, ForkByClone(Const::mono(level)))]);
    d.extend(wire.map(|unfaded| {
        let wire = Mention::new(name).connect(MainOutput);
        if unfaded { wire.unfaded() } else { wire }
    }));
    d
}

/// **A wire rises along the smootherstep, and the edge is at its weight
/// from `DECLICK` on.** The weight is `s((j + 1) / 241)` at fade frame `j`; the
/// update that follows the fade drops the entry, and the edge is then the plain
/// sum.
#[test]
fn a_wire_fades_in_and_reaches_unity_at_declick() {
    assert_eq!(declick_frames(SampleRate::SR_48K).get(), SPAN);
    let mut s = session();
    s.patch(source("src", 1.0, Some(false))).unwrap();
    let _ = s.update();

    let got = frames(&mut s, SPAN + 64);
    for (j, &g) in got.iter().enumerate().take(SPAN) {
        assert!(
            (f64::from(g) - smooth(j)).abs() < 1e-6,
            "frame {j}: {g}, smootherstep {}",
            smooth(j)
        );
    }
    assert!(
        got[SPAN..].iter().all(|&x| x == 1.0),
        "unity from the 241st"
    );

    // The ended fade is reported: the next update commits the plain edge.
    assert_eq!(committed(&s.update()), 1, "the fade was settled");
    assert!(frames(&mut s, 8).iter().all(|&x| x == 1.0));
    assert_eq!(committed(&s.update()), 0, "and only once");
}

/// **`.unfaded()` is the old step**: full weight from the first frame, no entry,
/// no commit to settle.
#[test]
fn hard_wires_are_at_full_weight_at_once() {
    let mut s = session();
    s.patch(source("src", 1.0, Some(true))).unwrap();
    let _ = s.update();
    assert!(
        frames(&mut s, 8)
            .iter()
            .all(|&x| x.to_bits() == 1.0f32.to_bits())
    );
    assert_eq!(committed(&s.update()), 0, "nothing to settle");
}

/// **A wire left out fades out: its last nonzero frame is inside the span**,
/// and it leaves the plan after.
#[test]
fn a_wire_left_out_fades_out_inside_the_span_and_leaves_the_plan() {
    let mut s = session();
    s.patch(source("src", 1.0, Some(true))).unwrap();
    let _ = s.update();
    assert!(frames(&mut s, 4).iter().all(|&x| x == 1.0));

    // Declared again with the fade out it will leave by, then left out.
    s.patch(source("src", 1.0, Some(false))).unwrap();
    s.patch(source("src", 1.0, None)).unwrap();
    let _ = s.update();
    let got = frames(&mut s, SPAN + 64);
    for (j, &g) in got.iter().enumerate().take(SPAN) {
        let want = 1.0 - smooth(j);
        assert!(
            (f64::from(g) - want).abs() < 1e-6,
            "frame {j}: {g}, smootherstep {want}"
        );
    }
    let last = got.iter().rposition(|&x| x != 0.0).expect("it was heard");
    assert!(
        last < SPAN,
        "the last nonzero frame {last} is inside the span"
    );

    assert_eq!(committed(&s.update()), 1, "the edge left the plan");
    assert!(frames(&mut s, 4).iter().all(|&x| x == 0.0));
}

/// **A wire declared `.unfaded()` and left out cuts at once**, and a wire that
/// no plan has heard leaves no fade behind.
#[test]
fn a_hard_wire_left_out_cuts_and_an_unheard_wire_just_goes() {
    let mut s = session();
    s.patch(source("src", 1.0, Some(true))).unwrap();
    let _ = s.update();
    assert!(frames(&mut s, 4).iter().all(|&x| x == 1.0));
    s.patch(source("src", 1.0, None)).unwrap();
    let _ = s.update();
    assert!(frames(&mut s, 4).iter().all(|&x| x == 0.0), "no tail");

    // Declared and left out inside one edit: nothing was ever heard.
    s.patch(source("src", 1.0, Some(false))).unwrap();
    s.patch(source("src", 1.0, None)).unwrap();
    let _ = s.update();
    assert!(frames(&mut s, SPAN).iter().all(|&x| x == 0.0));
}

/// **A wire declared again while it fades out turns it round** from the weight
/// it had, without a step.
#[test]
fn a_redeclared_wire_during_a_fade_out_rises_from_where_it_was() {
    let mut s = session();
    s.patch(source("src", 1.0, Some(true))).unwrap();
    let _ = s.update();
    frames(&mut s, 2);
    s.patch(source("src", 1.0, Some(false))).unwrap();
    s.patch(source("src", 1.0, None)).unwrap();
    let _ = s.update();
    let down = frames(&mut s, 128);
    s.patch(source("src", 1.0, Some(false))).unwrap();
    let _ = s.update();
    let up = frames(&mut s, 8);
    assert!(
        (up[0] - *down.last().unwrap()).abs() < 1e-5,
        "no step at the turn: {} after {}",
        up[0],
        down.last().unwrap()
    );
    assert!(up[7] > up[0], "rising");
}

/// **Declaring another source fades what it removes and what it adds**, and a
/// removed node's output fades out before the node goes.
#[test]
fn another_source_fades_what_leaves_and_a_removed_node_fades_out() {
    let mut s = session();
    let patch = |a: Option<bool>, b: Option<bool>| {
        let mut d = source("a", 1.0, a);
        d.extend([source("b", 2.0, b)]);
        d
    };
    s.patch(patch(Some(true), None)).unwrap();
    let _ = s.update();
    frames(&mut s, 2);
    // `a` is declared again with the fade out it will leave by.
    s.patch(patch(Some(false), None)).unwrap();
    s.patch(patch(None, Some(false))).unwrap();
    let _ = s.update();
    let got = frames(&mut s, SPAN);
    // a falls as 1 - s while b rises as 2 s: their sum at frame j.
    for (j, &g) in got.iter().enumerate() {
        let want = (1.0 - smooth(j)) + 2.0 * smooth(j);
        assert!(
            (f64::from(g) - want).abs() < 1e-6,
            "frame {j}: {g}, smootherstep sum {want}"
        );
    }
    let b = s.key::<ForkByClone<Const>>(&"b").unwrap();
    s.remove(b).unwrap();
    assert_eq!(
        s.key::<ForkByClone<Const>>(&"b").unwrap_err(),
        KeyError::Gone("b"),
        "gone to its owner at once"
    );
    let _ = s.update();
    let tail = frames(&mut s, SPAN + 64);
    assert!(tail[0] > 1.9, "still heard while it fades: {}", tail[0]);
    assert!(tail[SPAN..].iter().all(|&x| x == 0.0));
    let _ = s.update();
    let _ = s.update();
    assert!(s.key::<ForkByClone<Const>>(&"a").is_ok(), "only a is left");
}
