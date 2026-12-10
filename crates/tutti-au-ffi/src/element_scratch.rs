//! One input element's staged block and the answers its pulls are given.

#![cfg(target_os = "macos")]

use tutti_buffers::{Planes, Sample};
use tutti_plugin_types::ChannelLayout;

use crate::aligned::AlignedChannels;

/// Pulls per render, per element, that a null-`mData` answer is kept apart for;
/// a pull past it is refused, never answered over an earlier one's pointer.
pub(crate) const ANSWER_SLOTS: usize = 8;

/// What the host answers one input element's pulls with: the element's staged
/// channels and its own pool of answer slots, built once on the control side
/// and never grown.
pub(crate) struct ElementScratch {
    /// The index in the staged planes of this element's first channel: the
    /// widths of the elements before it, summed.
    first_plane: usize,
    /// The element's channel count; channels past it are staged as zeros.
    width: usize,
    /// The staged channels: the element's width, or the output's when that is
    /// wider, so an effect that pulls more than it reports reads zeros.
    pub(crate) inputs: AlignedChannels,
    /// The answers pulls with null buffers are pointed at when they start
    /// inside or before the staged block: leading zeros, then the staged frames,
    /// then zeros. [`ANSWER_SLOTS`] groups of `stride` channels, so a pointer is
    /// 16-byte aligned and a pull's answer is not rewritten by a later pull of
    /// the same render.
    answer: AlignedChannels,
    /// Channels per answer slot: `inputs`' channel count.
    pub(crate) stride: usize,
    /// Answer slots the render's pulls have taken; returns to zero each block.
    pulls: usize,
}

impl ElementScratch {
    /// The element whose channels are the staged planes from `first_plane`,
    /// `width` of them, for blocks of `frames` frames, with room for `out_ch`
    /// channels at least.
    pub(crate) fn new(
        first_plane: usize,
        width: ChannelLayout,
        out_ch: usize,
        frames: usize,
    ) -> Self {
        let width = width.count() as usize;
        let stride = width.max(out_ch);
        Self {
            first_plane,
            width,
            inputs: AlignedChannels::new(stride, frames),
            answer: AlignedChannels::new(stride * ANSWER_SLOTS, frames),
            stride,
            pulls: 0,
        }
    }

    /// Converts this element's planes of `input` into its staged channels, and
    /// zeroes every frame the caller did not supply (the rest of a short plane,
    /// and a channel with no plane), so a pull past the staged frames reads
    /// silence and never an earlier block.
    pub(crate) fn stage<S: Sample>(&mut self, input: Planes<'_, S>) {
        let (first, width) = (self.first_plane, self.width);
        for (ch, dst) in self.inputs.iter_mut().enumerate() {
            let plane = (ch < width).then(|| input.get_plane(first + ch)).flatten();
            let supplied = plane.map_or(&[][..], |plane| plane.samples());
            let n = supplied.len().min(dst.len());
            for (d, &s) in dst.iter_mut().zip(supplied) {
                *d = s.convert_to();
            }
            dst[n..].fill(f32::SILENCE);
        }
    }

    /// Starts a render: every answer slot is free again.
    pub(crate) fn begin_block(&mut self) {
        self.pulls = 0;
    }

    /// The next free answer slot of this render, or `None` when they are taken.
    pub(crate) fn take_slot(&mut self) -> Option<usize> {
        let n = self.pulls;
        (n < ANSWER_SLOTS).then(|| {
            self.pulls += 1;
            n
        })
    }

    /// Channel `ch` of answer `slot`: the staged channel from frame `skip`,
    /// `lead` frames of zeros before it, `requested` frames in all. `None` for a
    /// channel past the slot's stride.
    pub(crate) fn answer(
        &mut self,
        slot: usize,
        ch: usize,
        skip: usize,
        requested: usize,
        lead: usize,
    ) -> Option<&mut [f32]> {
        if ch >= self.stride {
            return None;
        }
        let out = self.answer.get_mut(slot * self.stride + ch)?;
        let staged = self.inputs.get(ch).map_or(&[][..], |c| &c[skip..]);
        Some(answered(out, staged, requested, lead))
    }

    /// The answer slot `slot`'s channel `ch`, as it was last written.
    #[cfg(test)]
    pub(crate) fn answer_channel(&self, slot: usize, ch: usize) -> Option<&[f32]> {
        self.answer.get(slot * self.stride + ch)
    }
}

/// Writes a pull's answer into `out`: `lead` frames of silence, then the staged
/// frames, then silence, `requested` frames in all (fewer when `out` is shorter).
fn answered<'a>(
    out: &'a mut [f32],
    staged: &[f32],
    requested: usize,
    lead: usize,
) -> &'a mut [f32] {
    let end = requested.min(out.len());
    let lead = lead.min(end);
    let n = requested
        .saturating_sub(lead)
        .min(staged.len())
        .min(end - lead);
    out[..lead].fill(f32::SILENCE);
    out[lead..lead + n].copy_from_slice(&staged[..n]);
    out[lead + n..end].fill(f32::SILENCE);
    out
}
