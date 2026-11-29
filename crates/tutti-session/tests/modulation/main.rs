//! Modulation through the session: lanes, routes onto params, edge gain and mix.

#![allow(
    unreachable_pub,
    reason = "a node declared with the cells form is the `Node` of its pub config, so it is pub"
)]

// The offline sessions the files share.
mod common;
#[path = "../support/echo_node.rs"]
mod echo_node;
#[path = "../support/offline.rs"]
mod offline;

/// Inert outside `assert_no_alloc`, so every test here may also gate a closure on
/// allocating nothing.
#[global_allocator]
static A: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

// A steady update, and the session's own declarations (`Session::mods`) applied by
// the modulation phase.
mod modulation;
// The value a lane drives a param or an edge's gain to, read beside the base.
mod effective;
// A route onto a param on an `f64` session.
mod f64_modulation;
// A route onto a declared wire's gain.
mod edge_modulation;
// A route onto the gain of an edge a narrower re-insert dropped (the session's own
// declarations).
mod unwired_route;
// A route onto a declared node's mix.
mod mix_modulation;
// Modulation on control lanes declared in a patch: renders, removals, swaps, takes
// and the node-side declarations (`export` and `synth` gate two cases inside the
// file).
mod mod_lanes;
// The tests of the session's own declarations (`Session::mods_mut`), until it is
// deleted, and their rigs.
mod mods;
// The insertion paths address a declared node's params, so a lane's knob is its cell.
mod params_at_insert;
// Indexed param addresses through the session: a graph write to a node's second
// param of one kind.
mod indexed_params;
// A range is a range of the end's unit; a backwards one is refused.
mod ranges;
// The session's own routes found again through a view (`Session::mods`).
mod routes;
// One place to ask why nothing modulates: the session's own declarations' problems.
mod problems;
// A node's automation outlives a swap of the node.
mod automation_replace;
// Modulation declared in a patch: sources, routes and ends by app keys.
mod declared;
// A route's polarity and curve are values staged at `set` and republished at the
// update; a depth lands at once.
mod program_targets;

// Starts a bounce, awaits its render and applies it.
#[cfg(feature = "export")]
#[path = "../support/bounced.rs"]
mod bounced;

// What an `update`'s events say it sent.
#[path = "../support/committed.rs"]
mod committed;
