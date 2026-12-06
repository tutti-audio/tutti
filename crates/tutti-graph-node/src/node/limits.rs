//! The bounds on what a node reports about itself.

use tutti_units::Seconds;

/// The upper bound on any single node's reported latency: ten seconds.
///
/// A duration, so the bound follows the graph's rate: `tutti_graph::delays` and
/// `tutti_graph::latency_plan` take the rate and convert it with
/// [`Seconds::to_samples_ceil`](tutti_units::Seconds::to_samples_ceil)
/// (480 000 frames at 48 kHz, 960 000 at 96 kHz), and
/// `Editor::set_latency` converts it at the
/// editor's prepared rate.
///
/// Reported latencies are clamped to this rather than trusted. A plugin that
/// returns garbage would otherwise size a multi-gigabyte compensation ring.
/// Clamping keeps a third-party bug from taking down the host.
pub const MAX_NODE_LATENCY: Seconds = Seconds::new(10.0);

/// The upper bound on any single node's reported tail: sixty seconds.
///
/// A finite tail past this is not trusted as a figure: `graph_tail` counts
/// it as [`Tail::Unbounded`](tutti_units::Tail::Unbounded), for the reason
/// [`MAX_NODE_LATENCY`] bounds a latency: a
/// node that declares garbage would otherwise size the render off it. A bad
/// tail is worse than a bad latency — a latency sizes a buffer, bounded by RAM,
/// while a tail sizes a file, bounded by the disk. It is counted unbounded, not
/// clamped: a clamp would cut a longer ring-out that someone meant and say
/// nothing, while unbounded makes the bounce's caller choose where to stop.
///
/// Six times the latency bound because the quantities differ in scale, not only
/// in kind. A latency past ~10 s is a bug by construction; a 30 s shimmer tail
/// is a patch someone chose, and clamping it at ten would truncate a decay
/// somebody meant. Sixty is past every measured unit (no Apple unit exceeds
/// ~21 s) while still bounding a garbage answer.
///
/// Like its sibling this is a duration, so the bound follows the graph's
/// rate: `graph_tail` takes the rate and converts it with
/// [`Seconds::to_samples_ceil`](tutti_units::Seconds::to_samples_ceil)
/// (2 880 000 frames at 48 kHz, 5 760 000 at 96 kHz), and
/// `Editor::set_tail` converts it at the editor's
/// prepared rate. A plugin host converts it at the plugin's own rate.
///
/// Applied per node, so a long chain can legitimately sum past it. That is the
/// same property the latency bound has: the bound rejects one bad answer, it
/// does not cap the graph.
///
/// **What it protects**: the length of a bounce. `graph_tail`'s `known` figure
/// sizes an export's tail, and a garbage finite figure would size a file by
/// it (bounded by the disk, not by an arithmetic overflow: sums saturate), so
/// `graph_tail` counts a node's finite tail past it as unbounded and
/// `Editor::set_tail` refuses one set by hand. It is not a way to declare a longer ring-out: a host that
/// has one declares `Tail::Unbounded` (the plugin hosts do, for any finite
/// figure past this), which claims nothing false.
pub const MAX_NODE_TAIL: Seconds = Seconds::new(60.0);
