//! [`BlockMismatch`]: a block that is not the shape a processor was built for.

use tutti_buffers::{BlockSide, InputOutput, MAX_CHANNELS, Planes, PlanesMut, Sample};
use tutti_units::Samples;

/// A block the processor does not take: refused before it touches a sample, so no block is
/// ever processed in part.
///
/// A processor built for a width takes blocks of exactly that many channels on the sides it
/// reads and writes. The frame counts of its input and output agree by the block's type
/// ([`InputOutput`]), so a mismatch is in the channels, or in a third view (a key) that is
/// not at the block's frame count.
///
/// ```
/// use tutti_buffers::{BlockSide, ChannelLayout, InputOutput, Planes, PlanesMut};
/// use tutti_dsp::{BlockMismatch, DcBlocker};
/// use tutti_units::{SampleRate, Samples};
///
/// let mut blocker = DcBlocker::<f32>::new(ChannelLayout::STEREO, SampleRate::SR_48K);
/// let input = [&[0.0f32; 4][..]];
/// let mut out = [&mut [0.0f32; 4][..]];
/// let mut block = InputOutput::new(
///     Samples::new(4),
///     Planes::new(&input).unwrap(),
///     PlanesMut::new(&mut out).unwrap(),
/// )
/// .unwrap();
/// assert_eq!(
///     blocker.process(&mut block),
///     Err(BlockMismatch::Width { side: BlockSide::Input, expected: 2, found: 1 }),
/// );
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BlockMismatch {
    /// A side of the block has other channels than the processor takes; the input is checked
    /// first.
    #[error("the block's {side} has {found} channels; the processor takes {expected}")]
    Width {
        /// The side of the block that differs.
        side: BlockSide,
        /// The channels the processor takes on that side.
        expected: usize,
        /// The channels the block has on it.
        found: usize,
    },
    /// The key view is not at the block's frame count.
    #[error("the key has {found} frames; the block has {block}")]
    KeyFrames {
        /// The block's frame count.
        block: Samples,
        /// The key's.
        found: Samples,
    },
    /// A swept delay is given fewer delay ramps than it has channels.
    #[error("{found} delay ramps for {expected} channels")]
    Ramps {
        /// The channels, one ramp each.
        expected: usize,
        /// The ramps given.
        found: usize,
    },
}

/// `block` has `input` channels in and `output` out.
pub(crate) fn expect_widths<S: Sample>(
    block: &mut InputOutput<'_, S>,
    input: usize,
    output: usize,
) -> Result<(), BlockMismatch> {
    let found = block.input().channels();
    if found != input {
        return Err(BlockMismatch::Width {
            side: BlockSide::Input,
            expected: input,
            found,
        });
    }
    let found = block.output().channels();
    if found != output {
        return Err(BlockMismatch::Width {
            side: BlockSide::Output,
            expected: output,
            found,
        });
    }
    Ok(())
}

/// A block of a processor from a stereo pair to a stereo pair: the input's planes over the
/// block's frames, and the output to take the pair from with [`stereo_planes`].
pub(crate) struct StereoBlock<'a, 'data, S: Sample> {
    /// The left input.
    pub(crate) l: &'data [S],
    /// The right input.
    pub(crate) r: &'data [S],
    /// The block's frames.
    pub(crate) frames: usize,
    /// The output, two channels wide.
    pub(crate) output: PlanesMut<'a, 'data, S>,
}

impl<'a, 'data, S: Sample> StereoBlock<'a, 'data, S> {
    /// The planes of `block`, which is two channels wide on both sides.
    pub(crate) fn new(block: &'a mut InputOutput<'data, S>) -> Result<Self, BlockMismatch> {
        expect_widths(block, 2, 2)?;
        let frames = block.frames().get();
        let (input, output) = block.split();
        let (l, r) = (input.plane(0), input.plane(1));
        Ok(Self {
            l: &l.samples()[..frames],
            r: &r.samples()[..frames],
            frames,
            output,
        })
    }
}

/// A block of a processor that mixes any input down to one wet signal on a stereo pair: the
/// input's planes as slices of the block's frame count, and the output to take the pair from
/// with [`stereo_planes`].
pub(crate) struct MixdownBlock<'a, 'data, S: Sample> {
    /// The input's channels; the first `width` slices are its planes, the rest are empty.
    pub(crate) xs: [&'data [S]; MAX_CHANNELS],
    /// The input's channels.
    pub(crate) width: usize,
    /// The block's frames.
    pub(crate) frames: usize,
    /// The output, two channels wide.
    pub(crate) output: PlanesMut<'a, 'data, S>,
}

impl<'a, 'data, S: Sample> MixdownBlock<'a, 'data, S> {
    /// The planes of `block`, which is two channels wide on its output.
    pub(crate) fn new(block: &'a mut InputOutput<'data, S>) -> Result<Self, BlockMismatch> {
        expect_output_width(block, 2)?;
        let frames = block.frames().get();
        let (input, output) = block.split();
        let width = input.channels();
        let xs = core::array::from_fn(|c| {
            if c < width {
                &input.plane(c).samples()[..frames]
            } else {
                &[]
            }
        });
        Ok(Self {
            xs,
            width,
            frames,
            output,
        })
    }
}

/// The first two planes of `output` over `frames` frames: left, then right.
pub(crate) fn stereo_planes<'a, S: Sample>(
    output: &'a mut PlanesMut<'_, '_, S>,
    frames: usize,
) -> (Option<&'a mut [S]>, Option<&'a mut [S]>) {
    let mut planes = output.iter_mut();
    let left = planes.next().map(|p| &mut p.into_samples_mut()[..frames]);
    let right = planes.next().map(|p| &mut p.into_samples_mut()[..frames]);
    (left, right)
}

/// `block` has `input` channels in and `output` out: its frames, input and output.
pub(crate) fn split_block<'a, 'data, S: Sample>(
    block: &'a mut InputOutput<'data, S>,
    input: usize,
    output: usize,
) -> Result<(usize, Planes<'data, S>, PlanesMut<'a, 'data, S>), BlockMismatch> {
    expect_widths(block, input, output)?;
    let frames = block.frames().get();
    let (input, output) = block.split();
    Ok((frames, input, output))
}

/// Channel `c` of `block` through `tick` with `states[c]`, one frame at a time; `block` is
/// `states.len()` channels wide on both sides.
pub(crate) fn tick_channels<S: Sample, T>(
    block: &mut InputOutput<'_, S>,
    states: &mut [T],
    mut tick: impl FnMut(&mut T, S) -> S,
) -> Result<(), BlockMismatch> {
    let width = states.len();
    let (frames, input, mut output) = split_block(block, width, width)?;
    for (c, state) in states.iter_mut().enumerate() {
        let x = &input.plane(c).samples()[..frames];
        let mut plane = output.plane_mut(c);
        for (y, &x) in plane.samples_mut()[..frames].iter_mut().zip(x) {
            *y = tick(state, x);
        }
    }
    Ok(())
}

/// `block` has `output` channels out, whatever its input: the width of a processor that mixes
/// any input down.
pub(crate) fn expect_output_width<S: Sample>(
    block: &mut InputOutput<'_, S>,
    output: usize,
) -> Result<(), BlockMismatch> {
    let found = block.output().channels();
    if found != output {
        return Err(BlockMismatch::Width {
            side: BlockSide::Output,
            expected: output,
            found,
        });
    }
    Ok(())
}

/// `block` has as many channels out as in, the width of a processor that takes any: that width.
pub(crate) fn expect_same_width<S: Sample>(
    block: &mut InputOutput<'_, S>,
) -> Result<usize, BlockMismatch> {
    let width = block.input().channels();
    expect_widths(block, width, width)?;
    Ok(width)
}

/// `key` holds the block's frames.
pub(crate) fn expect_key_frames<S: Sample>(
    block: &InputOutput<'_, S>,
    key: &Planes<'_, S>,
) -> Result<(), BlockMismatch> {
    if key.channels() > 0 && key.frames() != block.frames() {
        return Err(BlockMismatch::KeyFrames {
            block: block.frames(),
            found: key.frames(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
