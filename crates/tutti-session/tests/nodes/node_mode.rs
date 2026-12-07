//! The session's node modes: the mode target, `key.mode()`, over the executor's
//! `NodeMode` (M1, `tutti-graph/tests/mixing/mode.rs`, pins the fades, the bypass
//! line and the parking; this suite pins what the session adds: the write
//! reaches the running unit, is a control and not an edit, reads back through
//! `get`, and is refused for a node that is not there).
//!
//! Every figure is analytic: a constant `A` through a node that halves it, so
//! the active output is `A / 2`, the bypassed output is `A` (the node has no
//! latency, so its aligned input is its input) and the muted output is `+0.0`,
//! each exact in `f32`.

use crate::committed::committed;
use crate::halve_rig::{A, all_are, rig};
use std::collections::hash_map::DefaultHasher;
use std::hash::{BuildHasher, BuildHasherDefault};
use tutti_graph_node::NodeKey;
use tutti_session::{ModeKind, NodeMode, SlotTarget, Target, ValueErrorKind};

/// Each mode's steady output, through the session: active `A / 2`, bypassed
/// `A`, muted `+0.0`, and active again `A / 2`.
#[test]
fn each_mode_reaches_the_running_node() {
    let mut r = rig();
    assert!(all_are(&r.settled(), A * 0.5), "active halves");

    r.s.set(r.halve.mode().to(NodeMode::Bypassed)).unwrap();
    assert!(all_are(&r.settled(), A), "bypassed passes the input");

    r.s.set(r.halve.mode().to(NodeMode::Muted)).unwrap();
    assert!(all_are(&r.settled(), 0.0), "muted is +0.0");

    r.s.set(r.halve.mode().to(NodeMode::Active)).unwrap();
    assert!(all_are(&r.settled(), A * 0.5), "active again");
}

/// A mode reads back through `get` the moment it is written, before any
/// update, and is `Active` for a node never given one.
#[test]
fn mode_reads_back_what_was_set() {
    let mut r = rig();
    assert_eq!(r.s.get(r.halve.mode()).unwrap(), NodeMode::Active);
    r.s.set(r.halve.mode().to(NodeMode::Bypassed)).unwrap();
    assert_eq!(r.s.get(r.halve.mode()).unwrap(), NodeMode::Bypassed);
    r.s.set(r.halve.mode().modify(|_| NodeMode::Muted)).unwrap();
    assert_eq!(r.s.get(r.halve.mode()).unwrap(), NodeMode::Muted);
    let _ = r.settled();
    assert_eq!(r.s.get(r.halve.mode()).unwrap(), NodeMode::Muted);
}

/// A mode is a control: setting one marks nothing edited.
#[test]
fn a_mode_is_not_an_edit() {
    let mut r = rig();
    r.s.set(r.halve.mode().to(NodeMode::Bypassed)).unwrap();
    assert_eq!(
        committed(&r.s.update()),
        0,
        "a mode marks nothing edited, so no plan is sent"
    );
    let _ = r.settled();
}

/// A node that is no longer in the graph is refused at the call, naming the
/// mode target, whatever the value, and its mode is no longer readable.
#[test]
fn a_removed_node_is_refused() {
    let mut r = rig();
    r.s.set(r.halve.mode().to(NodeMode::Muted)).unwrap();
    r.s.remove(r.halve).unwrap();
    let refused = r.s.set(r.halve.mode().to(NodeMode::Bypassed)).unwrap_err();
    assert_eq!(refused.kind, ValueErrorKind::NoSuchTarget);
    assert!(refused.target.is_some_and(|t| t.is(r.halve.mode())));
    assert_eq!(
        r.s.get(r.halve.mode()).unwrap_err().kind,
        ValueErrorKind::NoSuchTarget
    );
}

/// A slot target is its kind at its key: `of` a node is the key's own mode
/// target, equal and hashing alike, and it names the node.
#[test]
fn a_mode_target_of_a_node_is_the_keys_target() {
    let r = rig();
    let by_key = r.halve.mode();
    let by_node = SlotTarget::<ModeKind>::of(r.halve);
    assert_eq!(by_key, by_node);
    assert_eq!(by_node.node(), NodeKey::from(r.halve));
    let hash = |target: SlotTarget<ModeKind>| {
        BuildHasherDefault::<DefaultHasher>::default().hash_one(target)
    };
    assert_eq!(hash(by_key), hash(by_node));
}
