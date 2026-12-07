//! A swap seeds the incoming node's params from the outgoing node's: an address
//! both declare in one unit at one initial value keeps the value it was set to
//! and a changed declaration takes its new initial. The seeding is no write an
//! app made.

use tutti_buffers::{ChannelLayout, InterleavedMut};
use tutti_graph_node::{Cx, Io, Node, Prepare, Shape, Status};
use tutti_session::Target;
use tutti_session::{NodeDecl, Session, SessionEvent};
use tutti_units::{Hz, Q, SampleRate};

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(SampleRate::SR_48K)
        .block_dates(tutti_session::BlockDates::Frames)
        .build()
        .expect("builds")
}

/// A node with a `Hz` cutoff and a `Q`, declared by a config: its
/// `seed` is structure (a change swaps the node) and `events` its event
/// outputs (a change is another shape).
#[derive(Clone)]
pub struct Voice {
    events: u16,
    cells: VoiceCells,
}

#[derive(Clone, Debug, tutti_graph_node::Params)]
#[params(node = Voice, cells = VoiceCells)]
pub struct VoiceConfig {
    #[param(Cutoff, default = Hz::new(1_000.0))]
    cutoff: Hz,
    #[param(Q, default = Q::new(0.7))]
    q: Q,
    #[option(default = 0)]
    seed: u64,
    #[option(default = 0)]
    events: u16,
}

impl From<VoiceConfig> for Voice {
    fn from(config: VoiceConfig) -> Self {
        Self {
            events: config.events,
            cells: VoiceCells::from_config(&config),
        }
    }
}

impl Node for Voice {
    fn shape(&self) -> Shape {
        Shape::source_unassigned(ChannelLayout::MONO)
            .events(0, self.events)
            .param_ports(self.declared_ports())
    }
    fn prepare(&mut self, _: &Prepare) {}
    fn process(&mut self, _: &Cx<'_>, mut io: Io<'_>) -> Status {
        io.output(0).fill(0.0);
        Status::Modified
    }
    fn reset(&mut self) {}
    fn param_base(&self, port: usize) -> Option<f64> {
        self.declared_base(port)
    }
}

/// A session with `Voice` declared under "v" and its plan sent, set to
/// 800 Hz and (when `q`) a Q of 2, then put through a rate change: a swap
/// asked now is parked.
fn parked(q: Option<f64>) -> (Session, tutti_session::Key<Voice>) {
    let mut s = session();
    s.patch(NodeDecl::new("v", VoiceConfig::new()))
        .expect("patches");
    assert!(matches!(s.update().as_slice(), [SessionEvent::Committed]));
    let v = s.key::<VoiceConfig>(&"v").expect("declared");
    s.set(v.cutoff().to(Hz::new(800.0))).unwrap();
    if let Some(q) = q {
        s.set(v.q().to(Q::new(q))).unwrap();
    }
    s.set_sample_rate(SampleRate::SR_44K1).unwrap();
    (s, v)
}

/// **A replace keeps the value a param was set to when its declaration is
/// unchanged, and takes the new initial of one that changed**: 800 Hz set on
/// the outgoing cutoff reads 800 Hz on the incoming one, beside a Q whose
/// declaration did not change (it keeps its initial) and one that did (it takes
/// the new initial).
#[test]
fn a_replace_keeps_a_set_value_of_an_unchanged_declaration_and_takes_a_changed_initial() {
    let mut s = session();
    s.patch(NodeDecl::new("v", VoiceConfig::new())).unwrap();
    let v = s.key::<VoiceConfig>(&"v").expect("declared");
    s.set(v.cutoff().to(Hz::new(800.0))).unwrap();

    let patched = s
        .patch(NodeDecl::new("v", VoiceConfig::new().seed(1)))
        .unwrap();
    assert_eq!(patched.rebuilt, ["v"]);
    assert_eq!(s.get(v.cutoff()).unwrap(), Hz::new(800.0));
    assert_eq!(s.get(v.q()).unwrap(), Q::new(0.7), "the rest stays");

    s.set(v.q().to(Q::new(2.0))).unwrap();
    let patched = s
        .patch(NodeDecl::new(
            "v",
            VoiceConfig::new().q(Q::new(3.0)).seed(2),
        ))
        .unwrap();
    assert_eq!(patched.rebuilt, ["v"]);
    assert_eq!(s.get(v.cutoff()).unwrap(), Hz::new(800.0), "unchanged");
    assert_eq!(s.get(v.q()).unwrap(), Q::new(3.0), "changed");
}

/// **A replace that waits for a re-prepare seeds the same way**: the key reads
/// the seeded values from the call on, and they are still there when the swap
/// lands.
#[test]
fn a_parked_replace_seeds_the_same_way() {
    let (mut s, v) = parked(Some(2.0));
    s.patch(NodeDecl::new(
        "v",
        VoiceConfig::new().q(Q::new(3.0)).seed(1),
    ))
    .expect("the node is declared");
    assert!(
        !s.update()
            .iter()
            .any(|e| matches!(e, SessionEvent::Replaced { .. })),
        "parked: nothing has landed yet"
    );
    assert_eq!(s.get(v.cutoff()).unwrap(), Hz::new(800.0));
    assert_eq!(s.get(v.q()).unwrap(), Q::new(3.0));

    let mut out = [0.0f32];
    let mut landed = false;
    for _ in 0..16 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        landed |= s
            .update()
            .iter()
            .any(|e| matches!(e, SessionEvent::Replaced { key: "v" }));
        if landed {
            break;
        }
    }
    assert!(landed, "the swap lands once the graph resumes");
    assert_eq!(s.get(v.cutoff()).unwrap(), Hz::new(800.0));
    assert_eq!(s.get(v.q()).unwrap(), Q::new(3.0));
}

/// **A second replace of a waiting node seeds from the first one's node**: a
/// value set while the first waited reaches the second.
#[test]
fn a_replace_behind_a_waiting_one_seeds_from_it() {
    let (mut s, v) = parked(None);
    s.patch(NodeDecl::new("v", VoiceConfig::new().seed(1)))
        .expect("the node is declared");
    s.set(v.cutoff().to(Hz::new(700.0))).unwrap();
    s.patch(NodeDecl::new("v", VoiceConfig::new().seed(2)))
        .expect("the node is declared");
    assert_eq!(s.get(v.cutoff()).unwrap(), Hz::new(700.0));

    let mut out = [0.0f32];
    let mut landed = 0;
    for _ in 0..16 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        landed += s
            .update()
            .iter()
            .filter(|e| matches!(e, SessionEvent::Replaced { key: "v" }))
            .count();
    }
    assert_eq!(landed, 2, "both replaces land");
    assert_eq!(s.get(v.cutoff()).unwrap(), Hz::new(700.0));
}

/// **The seeding is no write an app made**: a watcher on the seeded param sees
/// no change from the replace.
#[test]
fn seeding_is_no_change_a_watcher_sees() {
    let mut s = session();
    s.patch(NodeDecl::new("v", VoiceConfig::new())).unwrap();
    let v = s.key::<VoiceConfig>(&"v").expect("declared");
    let mut w = s.watch(v.cutoff()).unwrap();
    s.set(v.cutoff().to(Hz::new(800.0))).unwrap();
    assert!(w.changes().unwrap().is_some(), "the set is seen once");

    s.patch(NodeDecl::new("v", VoiceConfig::new().seed(1)))
        .unwrap();

    assert_eq!(s.get(v.cutoff()).unwrap(), Hz::new(800.0), "it seeded");
    assert!(w.changes().unwrap().is_none(), "and no change was seen");
}

/// **A refused parked swap leaves the outgoing node as it was, seeds
/// included**: after the failed landing, a replace by the same declaration
/// still keeps the value that was set, not the declaration's initial.
#[test]
fn a_refused_parked_swap_gives_the_outgoing_params_back_whole() {
    let (mut s, v) = parked(None);
    s.patch(NodeDecl::new("v", VoiceConfig::new().events(1)))
        .expect("accepted: the shapes are checked when it lands");
    let mut out = [0.0f32];
    let mut failed = false;
    for _ in 0..16 {
        s.render(&mut InterleavedMut::one_frame(&mut out).unwrap());
        failed |= s
            .update()
            .iter()
            .any(|e| matches!(e, SessionEvent::ReplaceFailed { key: "v", .. }));
        if failed {
            break;
        }
    }
    assert!(failed, "the landing is refused");
    assert_eq!(s.get(v.cutoff()).unwrap(), Hz::new(800.0));

    s.patch(NodeDecl::new("v", VoiceConfig::new().seed(1)))
        .expect("the node is declared");
    assert_eq!(s.get(v.cutoff()).unwrap(), Hz::new(800.0));
}
