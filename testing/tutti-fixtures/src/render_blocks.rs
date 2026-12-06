//! A node rendered block by block, each block under the `Env` its caller's transport gives it.

use tutti_buffers::{Float, Planes};
use tutti_graph_node::{Env, Node};

use crate::fixed_blocks;

/// One block of `node` (no inputs) under `env`, planar: one `Vec` per output channel.
pub fn render_block<F: Float>(node: &mut dyn Node<F>, env: &Env) -> Vec<Vec<F>> {
    tutti_node_contract::drive_input(node, env, Planes::default(), &[], &[]).audio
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

#[cfg(test)]
mod tests {
    use tutti_buffers::ChannelLayout;
    use tutti_graph_node::{
        Cx, Io, PlayClock, Prepare, Shape, Status, TransportChanges, TransportPosition,
    };
    use tutti_units::{Frame, SampleRate, Samples};

    use super::*;

    /// Channel 0 counts the frames the node has produced since it was built; channel 1 holds
    /// the first frame of the block's `Env`, constant across the block.
    struct Counting(u64);

    impl<F: Float> Node<F> for Counting {
        fn shape(&self) -> Shape {
            Shape::source_unassigned(ChannelLayout::STEREO)
        }
        fn prepare(&mut self, _: &Prepare) {}
        fn process(&mut self, cx: &Cx<'_>, mut io: Io<'_, F>) -> Status {
            for slot in io.output(0) {
                *slot = F::from_f64(self.0 as f64);
                self.0 += 1;
            }
            io.output(1).fill(F::from_f64(cx.env.frame.get() as f64));
            Status::Modified
        }
        fn reset(&mut self) {}
    }

    fn env_at(frame: u64, len: usize) -> Env {
        Env {
            frame: Frame::new(frame),
            sample_rate: SampleRate::SR_48K,
            block_len: Samples::new(len),
            transport: TransportPosition::default(),
            changes: TransportChanges::NONE,
            play: PlayClock::ZERO,
        }
    }

    /// Ten frames in blocks of four are blocks of 4, 4 and 2: `env` is asked once per block, in
    /// order, with that block's length, the node sees the `Env` it returned, and the blocks join
    /// into one `Vec` per channel with no frame lost or repeated.
    #[test]
    fn a_ragged_last_block_is_asked_for_and_joined_in_order() {
        let (mut asked, mut at) = (Vec::new(), 0);
        let out: Vec<Vec<f32>> = render_blocks(&mut Counting(0), 10, 4, |n| {
            asked.push(n);
            let env = env_at(at, n);
            at += n as u64;
            env
        });
        assert_eq!(asked, [4, 4, 2]);
        assert_eq!(out.len(), 2, "one Vec per channel");
        let count: Vec<f32> = (0..10).map(|i| i as f32).collect();
        assert_eq!(out[0], count);
        let starts = [0.0, 0.0, 0.0, 0.0, 4.0, 4.0, 4.0, 4.0, 8.0, 8.0];
        assert_eq!(out[1], starts);
    }
}
