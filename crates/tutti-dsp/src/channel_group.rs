//! The channel grouping a recursive filter renders in: [`CHANNEL_GROUP`], the most channels
//! one pass takes, [`group_size`], how a width splits into passes, and [`group_planes`], the
//! planes of one pass.

use tutti_buffers::{Planes, PlanesMut, Sample};

/// Channels a recursive filter renders together, sample-inner.
///
/// A recursive filter is latency-bound on one channel: each sample waits on the
/// one before. Running up to `CHANNEL_GROUP` channels' independent chains side by side
/// fills that latency, while each channel still reads and writes its own planar
/// slice.
pub const CHANNEL_GROUP: usize = 8;

/// How many of the `remaining` channels the next group takes: the groups are
/// spread evenly rather than filled greedily, so twelve channels run as 6 + 6
/// rather than 8 + 4 (a small trailing group leaves latency unfilled).
#[inline]
pub(crate) fn group_size(remaining: usize) -> usize {
    let groups = remaining.div_ceil(CHANNEL_GROUP);
    remaining.div_ceil(groups)
}

/// Channels `first..first + N` of `input` and of `output` over the first `frames` frames.
///
/// The group is within the width the caller took from both views, so every one of its `N`
/// channels has a plane.
pub(crate) fn group_planes<'a, S: Sample, const N: usize>(
    input: &Planes<'a, S>,
    output: &'a mut PlanesMut<'_, '_, S>,
    first: usize,
    frames: usize,
) -> ([&'a [S]; N], [&'a mut [S]; N]) {
    let xs = core::array::from_fn(|k| &input.plane(first + k).samples()[..frames]);
    let mut outs = output.iter_mut().skip(first);
    let ys = core::array::from_fn(|_| {
        let plane = outs
            .next()
            .expect("a group's channels are below the output's width");
        &mut plane.into_samples_mut()[..frames]
    });
    (xs, ys)
}
