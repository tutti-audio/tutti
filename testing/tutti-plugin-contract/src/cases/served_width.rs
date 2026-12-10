//! The case a served plugin launched at 64-bit audio is served at it.

use super::BLOCK;
use crate::spec::Mode;
use crate::{Active, Format, Hosting, OutOfProcessRun, RATE, Render, prepare, set_mode};
use tutti_buffers::FloatWidth;
use tutti_plugin_types::{OutOfProcess, ProcessContext};

/// A served plugin that processes 64-bit audio, launched asking for it, is
/// served at it: the link carries 64-bit blocks (the server's negotiation
/// answers the request), and an activation at 64-bit renders what 64-bit arithmetic gives, which 32-bit blocks cannot (0.1 is not
/// exact in 32). Returns the width the link carries after the state that
/// selects the mode relaunched the plugin, which is the width asked again.
///
/// # Panics
///
/// Panics when an assertion of the case fails.
pub fn a_served_launch_at_f64_carries_f64_blocks<F: Format>() -> FloatWidth
where
    F::L: OutOfProcess,
{
    let (mut ipc, _) = OutOfProcessRun::load_hearing_at::<F>(FloatWidth::F64);
    assert_eq!(
        ipc.format(),
        FloatWidth::F64,
        "{}: the server answers the request for 64-bit blocks",
        F::NAME
    );
    // A state that selects the mode relaunches the plugin with it.
    set_mode::<F, _>(
        &mut <OutOfProcessRun as Hosting<F>>::loaded_shell(&mut ipc),
        Mode::Tag,
    );
    // What a relaunch negotiated: the caller states it is the width asked.
    let relaunched = ipc.format();
    // The offline wait: a chunk is answered before it is played, so a block
    // reads what the chunk before it rendered (a served plugin is one chunk late).
    let (_wait, switch) = ipc.watch();
    switch.arm(true);
    let mut active = Active::activate(ipc, prepare(RATE, BLOCK, FloatWidth::F64))
        .unwrap_or_else(|(_, why)| panic!("{}: activation at 64-bit refused: {why:?}", F::NAME));
    let inputs = [vec![0.1f64; BLOCK], vec![0.2f64; BLOCK]];
    let mut last = Vec::new();
    for _ in 0..CHUNKS_LATE + 1 {
        last = active.render(&inputs, BLOCK, &ProcessContext::new());
    }
    assert!(
        last[0].iter().all(|&v| v == 0.1 + 1.0),
        "ch0 {:?}",
        &last[0][..2]
    );
    assert!(
        last[1].iter().all(|&v| v == 0.2 + 2.0),
        "ch1 {:?}",
        &last[1][..2]
    );
    relaunched
}

/// The blocks before the first one that carries the plugin's output: the
/// pipeline's latency is one chunk, at most four blocks.
const CHUNKS_LATE: usize = 4;
