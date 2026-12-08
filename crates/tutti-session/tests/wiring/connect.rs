//! A declared main-bus wire: every channel to its own, along a path, and the
//! refusal of a width change.
//!
//! Every figure is analytic: constants of exactly representable values.

use crate::committed::committed;
use crate::offline::offline;
use tutti_buffers::ChannelLayout;
use tutti_buffers::InterleavedMut;
use tutti_graph_node::ForkByClone;
use tutti_nodes::testing::{Const, Through};
use tutti_session::{
    ChannelEnds, Click, ConnectError, MainOutput, Mention, NodeDecl, Owner, PatchError, Session,
    SessionEnd, WireEnds, Wires,
};

/// The first frame of a committed 64-frame block, per channel.
fn first_frame(s: &mut Session) -> [f32; 2] {
    let _ = s.update();
    let mut block = vec![f32::NAN; 64 * 2];
    s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
    [block[0], block[1]]
}

fn stereo_through() -> ForkByClone<Through> {
    ForkByClone(Through::new(ChannelLayout::STEREO))
}

/// **A main-bus wire joins every channel to its own, along a path**: a stereo
/// constant of (0.25, 0.5) through two stereo pass-throughs is heard as
/// (0.25, 0.5), with one wire per hop and no per-channel wiring. An unfaded
/// wire is whole at the first block; a faded one is whole once its 256-frame
/// fade-in has passed (the fifth 64-frame block starts past it).
#[test]
fn a_main_bus_wire_joins_each_channel_to_its_own() {
    for faded in [false, true] {
        let mut s = offline();
        let hop = |wire: tutti_session::Chain<&'static str>| {
            if faded { wire } else { wire.unfaded() }
        };
        s.patch((
            NodeDecl::new("src", ForkByClone(Const::frame(&[0.25, 0.5]))),
            NodeDecl::new("a", stereo_through()),
            NodeDecl::new("b", stereo_through()),
            hop(Mention::new("src").connect(Mention::new("a"))),
            hop(Mention::new("a").connect(Mention::new("b"))),
            Mention::new("b").connect(MainOutput).unfaded(),
        ))
        .expect("all stereo");
        if faded {
            for _ in 0..4 {
                first_frame(&mut s);
            }
        }
        assert_eq!(first_frame(&mut s), [0.25, 0.5], "faded: {faded}");
    }
}

/// **Mismatched main-bus widths are refused, and nothing is stored**: a mono
/// source into a stereo input is `ConnectError::Width`, never a truncation or
/// a zero fill; the patch takes nothing, so no node it declared is added and
/// no plan is sent.
#[test]
fn a_width_mismatch_is_refused_and_stores_nothing() {
    let mut s = offline();
    let _ = s.update();
    for (from, from_width, to, to_width, source, sink) in [
        (
            "mono",
            1,
            "stereo",
            2,
            ForkByClone(Const::mono(0.5)),
            stereo_through(),
        ),
        (
            "more",
            2,
            "narrow",
            1,
            ForkByClone(Const::frame(&[0.5, 0.25])),
            ForkByClone(Through::mono()),
        ),
    ] {
        let refused = s.patch((
            NodeDecl::new(from, source),
            NodeDecl::new(to, sink),
            Mention::new(from).connect(Mention::new(to)),
        ));
        let Err(PatchError::Wire { ends, cause }) = refused else {
            panic!("a width refusal, got {refused:?}");
        };
        assert_eq!(ends, WireEnds::Main(Owner::App(from), Owner::App(to)));
        assert!(
            matches!(
                cause,
                ConnectError::Width { from_width: f, to_width: t, .. } if (f, t) == (from_width, to_width)
            ),
            "{cause:?}"
        );
        assert!(
            s.key::<ForkByClone<Const>>(&from).is_err(),
            "{from} was added"
        );
    }
    assert_eq!(committed(&s.update()), 0, "nothing was wired");
}

/// **A node cannot feed itself**: a wire from a node's main bus into its own is
/// refused and nothing is stored. (An undeclared node is named by
/// `patch_wires::an_undeclared_mention_is_refused_with_nothing_changed`.)
#[test]
fn a_node_that_feeds_itself_is_refused() {
    let mut s = offline();
    let _ = s.update();
    let refused = s.patch((
        NodeDecl::new("a", stereo_through()),
        Mention::new("a").connect(Mention::new("a")),
    ));
    let Err(PatchError::Wire { ends, cause }) = refused else {
        panic!("a refusal of the wire, got {refused:?}");
    };
    assert_eq!(ends, WireEnds::Main(Owner::App("a"), Owner::App("a")));
    assert!(matches!(cause, ConnectError::Itself(_)), "{cause:?}");
    assert_eq!(committed(&s.update()), 0, "nothing was stored");
}

/// The ends a refused patch names, once it is refused at a wire.
fn refused_ends<T: std::fmt::Debug>(
    refused: Result<T, PatchError<&'static str>>,
) -> WireEnds<&'static str> {
    match refused {
        Err(PatchError::Wire { ends, .. }) => ends,
        other => panic!("a refusal of the wire, got {other:?}"),
    }
}

/// **Every wire start leaves from its own owner**: a wire back into the node a
/// start names is refused with ends that leave from that node, whichever start
/// made it (a mention, a declaration, a channel output, a second hop), and the
/// session's metronome leaves from the session's click.
#[test]
fn every_wire_start_leaves_from_its_own_owner() {
    let decl = || NodeDecl::new("a", stereo_through());
    let own = Owner::App("a");
    let main = WireEnds::Main(own.clone(), own.clone());
    let mut s = offline();
    let _ = s.update();

    let ends = refused_ends(s.patch((decl(), Mention::new("a").connect(Mention::new("a")))));
    assert_eq!(ends, main, "a mention");

    let ends = refused_ends({
        let a = decl();
        let wire = a.connect(Mention::new("a"));
        s.patch((a, wire))
    });
    assert_eq!(ends, main, "a declaration");

    let ends = refused_ends(
        s.patch((
            decl(),
            Mention::new("a")
                .output(0)
                .connect(Mention::new("a").input(0)),
        )),
    );
    assert_eq!(
        ends,
        WireEnds::Channel(ChannelEnds {
            source: own.clone(),
            output: 0,
            sink: own.clone(),
            input: 0,
        }),
        "an output end"
    );

    let ends = refused_ends(
        s.patch((
            decl(),
            NodeDecl::new("b", stereo_through()),
            Mention::new("b")
                .connect(Mention::new("a"))
                .connect(Mention::new("a")),
        )),
    );
    assert_eq!(ends, main, "the second hop of a chain leaves from its tail");

    let ends = refused_ends(s.patch((
        NodeDecl::new("m", ForkByClone(Through::mono())),
        Click.connect(Mention::new("m")),
    )));
    assert_eq!(
        ends,
        WireEnds::Main(Owner::Session(SessionEnd::Click), Owner::App("m")),
        "the click"
    );
    assert_eq!(committed(&s.update()), 0, "nothing was stored");
}
