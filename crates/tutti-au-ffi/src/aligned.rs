//! Planar channel storage whose every channel starts on a 16-byte boundary.

#![cfg(target_os = "macos")]

/// Bytes every channel of an [`AlignedChannels`] starts on (`process.au#5`).
pub(crate) const CHANNEL_ALIGN: usize = 16;

/// Floats per [`CHANNEL_ALIGN`] bytes.
const ALIGN_LANES: usize = CHANNEL_ALIGN / std::mem::size_of::<f32>();

/// Planar `f32` channel storage whose every channel starts on a 16-byte
/// boundary, allocated once.
///
/// The one owner of the alignment guarantee the AU's buffer lists carry: each
/// channel is its own allocation, padded so its first frame is aligned, whatever
/// the block size.
pub(crate) struct AlignedChannels {
    channels: Box<[Channel]>,
    frames: usize,
}

/// One channel: the allocation and the floats before its first frame.
struct Channel {
    samples: Box<[f32]>,
    lead: usize,
}

impl Channel {
    fn new(frames: usize) -> Self {
        let samples = vec![0.0f32; frames + ALIGN_LANES - 1].into_boxed_slice();
        // A `Box<[f32]>` is 4-aligned, so the lead-in is below `ALIGN_LANES`.
        let lead = samples.as_ptr().align_offset(CHANNEL_ALIGN);
        assert!(
            lead < ALIGN_LANES,
            "a heap slice of f32 aligns within 3 floats"
        );
        Self { samples, lead }
    }
}

impl AlignedChannels {
    /// `channels` channels of `frames` zeroed frames each.
    pub(crate) fn new(channels: usize, frames: usize) -> Self {
        Self {
            channels: (0..channels).map(|_| Channel::new(frames)).collect(),
            frames,
        }
    }

    /// Frames in every channel.
    pub(crate) fn frames(&self) -> usize {
        self.frames
    }

    /// Channel `ch`, or `None` past the last.
    pub(crate) fn get(&self, ch: usize) -> Option<&[f32]> {
        let channel = self.channels.get(ch)?;
        channel
            .samples
            .get(channel.lead..channel.lead + self.frames)
    }

    /// Channel `ch` mutably, or `None` past the last.
    pub(crate) fn get_mut(&mut self, ch: usize) -> Option<&mut [f32]> {
        let channel = self.channels.get_mut(ch)?;
        channel
            .samples
            .get_mut(channel.lead..channel.lead + self.frames)
    }

    /// Every channel, in order.
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut [f32]> {
        let frames = self.frames;
        self.channels
            .iter_mut()
            .map(move |channel| &mut channel.samples[channel.lead..channel.lead + frames])
    }
}
