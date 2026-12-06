//! A node rendered block by block, each block under the `Env` its caller's transport gives it.

use tutti_buffers::{Float, Planes};
use tutti_graph::{Env, Node, contract};

use crate::fixed_blocks;

/// One block of `node` (no inputs) under `env`, planar: one `Vec` per output channel.
pub fn render_block<F: Float>(node: &mut dyn Node<F>, env: &Env) -> Vec<Vec<F>> {
    contract::drive_input(node, env, Planes::default(), &[], &[]).audio
}

/// `frames` of `node` (no inputs) in blocks of `block_len`, planar: one `Vec` per output
/// channel. `env` is asked for each block's `Env` in turn, given the block's length, so the
/// caller moves its transport there, as a host does between blocks.
///
/// # Panics
///
/// If `block_len` is zero.
pub fn render_blocks<F: Float>(
    node: &mut dyn Node<F>,
    frames: usize,
    block_len: usize,
    mut env: impl FnMut(usize) -> Env,
) -> Vec<Vec<F>> {
    let mut out: Vec<Vec<F>> = Vec::new();
    for n in fixed_blocks(block_len, frames) {
        let block = render_block(node, &env(n));
        if out.is_empty() {
            out = vec![Vec::with_capacity(frames); block.len()];
        }
        for (all, channel) in out.iter_mut().zip(block) {
            all.extend(channel);
        }
    }
    out
}
