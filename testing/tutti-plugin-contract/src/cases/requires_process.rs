//! The case a `REQUIRES_PROCESS` write is stated by, and its oracle.

use super::{BLOCK, Saved, active_in, read, restore, save, write};
use crate::spec::{self, Mode, Param};
use crate::{Active, Format, Hosting, Kind, Render, Transcript};
use tutti_plugin_types::{Wraps, Writes};
use tutti_units::Normalized;

/// What a host states of a write to a `REQUIRES_PROCESS` parameter (`aux`) of an
/// activated plugin, after `blocks` blocks (0 or 1) since the write: a read answers
/// the written value in both; a save holds the default and states the write
/// pending before the block, and holds the written value with nothing pending
/// after it; the plugin was handed the value in its block, not at a flush.
///
/// # Panics
///
/// Panics when an observation disagrees with the spec's figures.
pub fn assert_requires_process_write<F: Format>(
    wanted: Option<f64>,
    saved: &[u8],
    pending: &[(tutti_units::ParamId, Normalized)],
    blocks: u64,
) {
    let written = Normalized::new(spec::WRITE).expect("the spec's write is normalized");
    assert_eq!(wanted, Some(spec::WRITE), "a read answers the wanted value");
    let t = Transcript::parse(&F::extract_blob(saved)).complete();
    let arrived: Vec<_> = t
        .events
        .iter()
        .filter(|e| e.kind == Kind::Param && e.id == Param::Aux.id().get())
        .collect();
    assert_eq!(t.calls, blocks, "blocks the plugin processed");
    assert_eq!(
        t.of(Kind::Flush).count(),
        0,
        "the plugin was flushed a value it takes only in a block"
    );
    if blocks == 0 {
        assert_eq!(
            pending,
            [(Param::Aux.id(), written)],
            "the save states the write pending"
        );
        assert_eq!(
            t.aux,
            spec::AUX_DEFAULT,
            "the saved bytes hold the old value"
        );
        assert!(
            arrived.is_empty(),
            "the plugin was handed {arrived:?} outside a block"
        );
    } else {
        assert!(
            pending.is_empty(),
            "nothing is pending after the block: {pending:?}"
        );
        assert_eq!(t.aux, spec::WRITE, "the saved bytes hold the new value");
        assert_eq!(
            arrived.len(),
            1,
            "one value reached the plugin: {arrived:?}"
        );
        assert_eq!(
            arrived[0].value,
            spec::WRITE,
            "the value that reached the plugin"
        );
    }
}

/// A write of a `REQUIRES_PROCESS` parameter to an activated plugin no block has
/// run is stated pending by a read and a save, whose bytes hold the old value; a
/// load of that save replays it; one block applies it, in the block.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
///
/// Spec: clap.ext.params.flush, clap.ext.params.get_value, clap.event.param_value, clap.plugin.process
pub fn a_requires_process_write_is_stated_pending_until_a_block<
    F: Format,
    H: Hosting<F, L = F::L>,
>() {
    /// What the host states of `aux` from an active plugin's controller: the
    /// wanted value (the pending write, else the plugin's own) and the save.
    fn observed<F: Format>(a: &mut Active<F::L>) -> (Option<f64>, Saved) {
        let pending = Writes::pending(a.controller_mut());
        let wanted = pending
            .iter()
            .find(|(id, _)| *id == Param::Aux.id())
            .map(|&(_, value)| value.get())
            .or_else(|| read(a.controller().plugin(), Param::Aux));
        let bytes = save(a.controller_mut().plugin_mut()).0;
        (wanted, (bytes, pending))
    }
    let mut a = active_in::<F, H>(Mode::Level);
    write(a.controller_mut(), Param::Aux, spec::WRITE);
    let (wanted, saved) = observed::<F>(&mut a);
    assert_requires_process_write::<F>(wanted, &saved.0, &saved.1, 0);
    let mut other = H::load();
    restore(&mut other, &saved);
    assert_eq!(
        read(&other, Param::Aux),
        Some(spec::WRITE),
        "a load replays it"
    );
    a.silent(BLOCK);
    let (wanted, saved) = observed::<F>(&mut a);
    assert_requires_process_write::<F>(wanted, &saved.0, &saved.1, 1);
}
