//! What a restart test of a manual device shares: the output spec, the left
//! channel of the blocks a stream renders with the session updated after each,
//! and the period of a sine.

#![allow(dead_code, reason = "each test binary uses the helpers it needs")]

use tutti_buffers::ChannelLayout;
use tutti_engine::{ManualStream, OutputSpec};
use tutti_units::{SampleRate, Samples};

pub(crate) fn spec_at(rate: f64) -> OutputSpec {
    spec_with(rate, 2)
}

pub(crate) fn spec_with(rate: f64, channels: usize) -> OutputSpec {
    OutputSpec::new(
        SampleRate::of(rate),
        ChannelLayout::try_from(channels).expect("a test width is small"),
        tutti_buffers::SampleFormat::F32,
    )
}

/// Render `blocks` device blocks of `frames` on `stream`, an update of the
/// session after each (as a host's frames interleave with its callbacks): the
/// left channel.
pub(crate) fn play<E>(
    mut update: impl FnMut() -> E,
    stream: &ManualStream,
    frames: usize,
    blocks: usize,
) -> Vec<f32> {
    let mut left = Vec::new();
    for _ in 0..blocks {
        let block = stream
            .render_block(Samples::new(frames))
            .expect("the stream is open");
        left.extend(block.iter().step_by(2));
        drop(update());
    }
    left
}

/// Mean period, in frames, of the rising zero crossings in `x` (interpolated
/// between the two frames that straddle each).
pub(crate) fn period(x: &[f32]) -> f64 {
    let at: Vec<f64> = x
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] < 0.0 && pair[1] >= 0.0)
        .map(|(i, pair)| i as f64 + f64::from(pair[0] / (pair[0] - pair[1])))
        .collect();
    assert!(at.len() > 10, "a tone to measure");
    (at[at.len() - 1] - at[0]) / (at.len() - 1) as f64
}
