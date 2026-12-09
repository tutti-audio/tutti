//! One activation, both halves held together: [`Active`] is the shared
//! `tutti_fixtures::Active`, and [`Render`] is what a case drives it with.

use std::num::NonZeroUsize;

use tutti_buffers::FloatWidth;
use tutti_buffers::{Float, InputOutput};
use tutti_fixtures::Whole;
use tutti_plugin_types::{
    Loaded, MaxBlock, PluginIo, Prepare, ProcessContext, ProcessOutput, Processor, SampleRate,
    Samples,
};

/// The default rate.
pub const RATE: f64 = 48_000.0;
/// The default block size.
pub const BLOCK: usize = 64;
/// The largest block a case renders.
pub const MAX_BLOCK: usize = 128;
/// What an output holds before a plugin writes it, so a plugin or host that
/// leaves a channel unwritten shows.
const UNWRITTEN: f64 = 9.0;

/// A `Prepare` for realtime rendering.
///
/// # Panics
///
/// Panics when `block` is zero.
#[must_use]
pub fn prepare(rate: f64, block: usize, format: FloatWidth) -> Prepare {
    let block = MaxBlock::new(Samples::new(block)).expect("a case renders at least one frame");
    Prepare::new(SampleRate::of(rate), block).with_format(format)
}

/// A sample width a case can render at.
pub trait Width: Float + Into<f64> + From<f32> {}

impl Width for f32 {}

impl Width for f64 {}

/// One activation, both halves held together, and where in its Processor's
/// chunk the next frame falls.
///
/// It derefs to the shared `tutti_fixtures::Active` (and through it to the
/// Controller). What changes the Processor's chunk count ([`reset`](Self::reset),
/// [`reconfigure`](Self::reconfigure)) is a method of its own, so the count a
/// render cuts blocks by follows it.
pub struct Active<L: Loaded> {
    halves: tutti_fixtures::Active<Whole<L>>,
    pipeline: Pipeline,
}

impl<L: Loaded> std::fmt::Debug for Active<L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Active")
            .field("pipeline", &self.pipeline)
            .finish_non_exhaustive()
    }
}

/// Where a Processor is in its chunk, and what its plugin has been given.
#[derive(Debug, Default)]
struct Pipeline {
    /// Frames into the Processor's chunk; always 0 for a Processor that renders
    /// whatever block it is handed.
    phase: usize,
    /// The frames of each call the plugin has been given since the activation or
    /// the last reset: a block, or for a chunked Processor one chunk.
    calls: Vec<usize>,
}

impl<L: Loaded> Active<L> {
    /// Activates `loaded` at `prepare`; a refusal hands the plugin back when the
    /// format can.
    ///
    /// # Errors
    ///
    /// The plugin's refusal.
    #[allow(clippy::result_large_err)]
    pub fn activate(
        loaded: L,
        prepare: Prepare,
    ) -> Result<Self, (Option<L>, tutti_plugin_types::PluginError)> {
        tutti_fixtures::Active::activate(loaded, prepare).map(|halves| Self {
            halves,
            pipeline: Pipeline::default(),
        })
    }

    /// Ends the activation: the plugin comes back deactivated.
    ///
    /// # Panics
    ///
    /// When the halves will not rejoin.
    #[must_use]
    pub fn deactivate(self) -> L {
        self.halves.deactivate()
    }

    /// Deactivates and activates again at `wanted`; the chunk count starts over.
    ///
    /// # Errors
    ///
    /// The plugin's refusal of `wanted`; the activation is as it was.
    ///
    /// # Panics
    ///
    /// As `tutti_fixtures::Active::reconfigure`.
    pub fn reconfigure(&mut self, wanted: Prepare) -> Result<(), tutti_plugin_types::PluginError> {
        self.halves.reconfigure(wanted)?;
        self.pipeline = Pipeline::default();
        Ok(())
    }

    /// Resets the Processor; its chunk count starts over.
    pub fn reset(&mut self) {
        self.halves.processor().reset();
        self.pipeline = Pipeline::default();
    }

    /// The frames of each call the plugin has been given since the activation or
    /// the last reset: what its own record of blocks holds. A block for a
    /// Processor that renders what it is handed, a chunk for a chunked one.
    ///
    /// # Panics
    ///
    /// Never: a call's frames fit a `u32`.
    #[must_use]
    pub fn blocks_given(&self) -> Vec<u32> {
        self.pipeline.blocks_given()
    }
}

impl<L: Loaded> std::ops::Deref for Active<L> {
    type Target = tutti_fixtures::Active<Whole<L>>;

    fn deref(&self) -> &Self::Target {
        &self.halves
    }
}

impl<L: Loaded> std::ops::DerefMut for Active<L> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.halves
    }
}

/// Renders blocks through an [`Active`]'s Processor.
///
/// A Processor that renders in chunks ([`Processor::chunk`]) is cut at the
/// chunk edges, and one that reports latency ([`Processor::latency`]) plays a
/// block's audio that many frames late: a render hands the Processor that many
/// silent frames after the blocks, and returns the frames that are the blocks'
/// own, so a case compares them with the figures of a plugin that renders in
/// place.
pub trait Render {
    /// Blocks of `sizes` frames each, back to back, taken from the front of
    /// `inputs`; returns the two output channels of their frames and what the
    /// Processor put in its `ProcessOutput` over the blocks and the silent
    /// frames after them. `ctx` is the first block's: it lies inside one chunk,
    /// at the chunk's start.
    ///
    /// # Panics
    ///
    /// When a block does not render, or `ctx` carries anything and its block is
    /// cut at a chunk edge or starts inside a chunk.
    fn render_blocks<S: Width>(
        &mut self,
        inputs: &[Vec<S>],
        sizes: &[usize],
        ctx: &ProcessContext<'_>,
    ) -> (Vec<Vec<S>>, ProcessOutput);

    /// Blocks as [`render_blocks`](Self::render_blocks) takes them, given to the
    /// Processor and not read: what a plugin holds of them stays in it, as in a
    /// stream whose output the case does not look at.
    ///
    /// # Panics
    ///
    /// As [`render_blocks`](Self::render_blocks).
    fn feed_blocks<S: Width>(
        &mut self,
        inputs: &[Vec<S>],
        sizes: &[usize],
        ctx: &ProcessContext<'_>,
    );

    /// One block; returns the two output channels and what the Processor put in
    /// its `ProcessOutput`.
    ///
    /// # Panics
    ///
    /// When the block does not render.
    fn render_out<S: Width>(
        &mut self,
        inputs: &[Vec<S>],
        frames: usize,
        ctx: &ProcessContext<'_>,
    ) -> (Vec<Vec<S>>, ProcessOutput) {
        self.render_blocks(inputs, &[frames], ctx)
    }

    /// One block; returns the two output channels.
    ///
    /// # Panics
    ///
    /// When the block does not render.
    fn render<S: Width>(
        &mut self,
        inputs: &[Vec<S>],
        frames: usize,
        ctx: &ProcessContext<'_>,
    ) -> Vec<Vec<S>> {
        self.render_out(inputs, frames, ctx).0
    }

    /// A block of silence in, the outputs back.
    fn silent(&mut self, frames: usize) -> Vec<Vec<f32>> {
        self.render(
            &[vec![0.0; frames], vec![0.0; frames]],
            frames,
            &ProcessContext::new(),
        )
    }
}

impl<L: Loaded> Render for Active<L> {
    fn render_blocks<S: Width>(
        &mut self,
        inputs: &[Vec<S>],
        sizes: &[usize],
        ctx: &ProcessContext<'_>,
    ) -> (Vec<Vec<S>>, ProcessOutput) {
        self.pipeline
            .render_blocks(self.halves.processor(), inputs, sizes, ctx)
    }

    fn feed_blocks<S: Width>(
        &mut self,
        inputs: &[Vec<S>],
        sizes: &[usize],
        ctx: &ProcessContext<'_>,
    ) {
        self.pipeline.feed(
            self.halves.processor(),
            inputs,
            sizes,
            ctx,
            &mut ProcessOutput::default(),
        );
    }
}

impl Pipeline {
    /// [`Active::blocks_given`].
    fn blocks_given(&self) -> Vec<u32> {
        self.calls
            .iter()
            .map(|&n| u32::try_from(n).expect("a block's frames fit a u32"))
            .collect()
    }

    /// [`Render::render_blocks`] over `processor`.
    fn render_blocks<P: Processor, S: Width>(
        &mut self,
        processor: &mut P,
        inputs: &[Vec<S>],
        sizes: &[usize],
        ctx: &ProcessContext<'_>,
    ) -> (Vec<Vec<S>>, ProcessOutput) {
        let lag = processor.latency().get();
        let mut out = ProcessOutput::default();
        let mut heard = self.feed(processor, inputs, sizes, ctx, &mut out);
        let silent = vec![vec![S::SILENCE; lag]; 2];
        let tail = self.feed(processor, &silent, &[lag], &ProcessContext::new(), &mut out);
        for (channel, tail) in heard.iter_mut().zip(tail) {
            channel.extend(tail);
            channel.drain(..lag);
        }
        (heard, out)
    }

    /// `sizes` blocks back to back through `processor`, cut at its chunk edges;
    /// returns what it wrote for their frames.
    fn feed<P: Processor, S: Width>(
        &mut self,
        processor: &mut P,
        inputs: &[Vec<S>],
        sizes: &[usize],
        ctx: &ProcessContext<'_>,
        out: &mut ProcessOutput,
    ) -> Vec<Vec<S>> {
        let chunk = processor.chunk().map(NonZeroUsize::get);
        let carries = carries_anything(ctx);
        let frames: usize = sizes.iter().sum();
        let mut heard = vec![vec![S::from(UNWRITTEN as f32); frames]; 2];
        let mut start = 0;
        for (block, &size) in sizes.iter().enumerate() {
            let mut at = 0;
            while at < size {
                let n = chunk.map_or(size, |chunk| (chunk - self.phase).min(size - at));
                let piece_ctx = if block == 0 && carries {
                    assert!(
                        at == 0 && n == size && self.phase == 0,
                        "a block that carries events lies inside one chunk, at its start"
                    );
                    ctx
                } else {
                    &ProcessContext::new()
                };
                let from = start + at;
                let ins: Vec<&[S]> = inputs.iter().map(|c| &c[from..from + n]).collect();
                let mut outs: Vec<&mut [S]> =
                    heard.iter_mut().map(|c| &mut c[from..from + n]).collect();
                let mut io = PluginIo {
                    buffer: InputOutput::from_slices(Samples::new(n), &ins, &mut outs)
                        .expect("equal channels"),
                    ctx: piece_ctx,
                    out: &mut *out,
                };
                processor.process(&mut io).expect("the block renders");
                match chunk {
                    None => self.calls.push(n),
                    Some(chunk) => {
                        self.phase = (self.phase + n) % chunk;
                        if self.phase == 0 {
                            self.calls.push(chunk);
                        }
                    }
                }
                at += n;
            }
            start += size;
        }
        heard
    }
}

/// Whether `ctx` gives the Processor anything beyond audio.
fn carries_anything(ctx: &ProcessContext<'_>) -> bool {
    !ctx.midi_events.is_empty()
        || ctx.param_changes.is_some()
        || ctx.note_expression.is_some()
        || ctx.transport.is_some()
        || !ctx.transport_changes.is_empty()
        || ctx.expressive.is_some()
}

/// One block through `processor`, which renders what it is handed; returns the
/// two output channels and what the Processor put in its `ProcessOutput`.
///
/// # Panics
///
/// When the block does not render.
pub(crate) fn render_through<P: Processor, S: Width>(
    processor: &mut P,
    inputs: &[Vec<S>],
    frames: usize,
    ctx: &ProcessContext<'_>,
) -> (Vec<Vec<S>>, ProcessOutput) {
    let ins: Vec<&[S]> = inputs.iter().map(Vec::as_slice).collect();
    let mut outs = vec![vec![S::from(UNWRITTEN as f32); frames]; 2];
    let mut refs: Vec<&mut [S]> = outs.iter_mut().map(Vec::as_mut_slice).collect();
    let mut out = ProcessOutput::default();
    let mut io = PluginIo {
        buffer: InputOutput::from_slices(Samples::new(frames), &ins, &mut refs)
            .expect("equal channels"),
        ctx,
        out: &mut out,
    };
    processor.process(&mut io).expect("the block renders");
    (outs, out)
}

pub(crate) use tutti_fixtures::main_thread;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::num::NonZeroU32;
    use tutti_plugin_types::PluginResult;

    /// A Processor that renders in chunks and plays each one a chunk late, as the
    /// served pipeline does: a call that crosses a chunk edge is its caller's
    /// fault.
    struct OneChunkBehind {
        chunk: usize,
        phase: usize,
        held: [VecDeque<f64>; 2],
    }

    impl OneChunkBehind {
        fn new(chunk: usize) -> Self {
            Self {
                chunk,
                phase: 0,
                held: [vec![0.0; chunk].into(), vec![0.0; chunk].into()],
            }
        }
    }

    impl Processor for OneChunkBehind {
        fn process<S: Float>(&mut self, io: &mut PluginIo<'_, S>) -> PluginResult<()> {
            let (input, mut output) = io.buffer.split();
            let frames = input.frames().get();
            assert!(
                self.phase + frames <= self.chunk,
                "a call of {frames} frames crosses the chunk edge at {}",
                self.chunk - self.phase
            );
            self.phase = (self.phase + frames) % self.chunk;
            for ((held, heard), mut said) in self
                .held
                .iter_mut()
                .zip(input.iter())
                .zip(output.iter_mut())
            {
                for i in 0..frames {
                    let at = Samples::new(i);
                    held.push_back(heard.frame(at).to_f64());
                    *said.frame_mut(at) = S::from_f64(held.pop_front().expect("a chunk is held"));
                }
            }
            Ok(())
        }

        fn stop(&mut self) {}

        fn reset(&mut self) {}

        fn chunk(&self) -> Option<NonZeroUsize> {
            NonZeroUsize::new(self.chunk)
        }

        fn event_input(&self) -> NonZeroU32 {
            NonZeroU32::MIN
        }

        fn latency(&self) -> Samples {
            Samples::new(self.chunk)
        }
    }

    /// An impulse through a Processor one chunk behind, in blocks that are not
    /// multiples of its chunk, comes out where it went in: the render cuts the
    /// blocks at the chunk edges and returns the frames of the blocks' own audio,
    /// the chunk the Processor adds taken off.
    #[test]
    fn a_chunked_render_returns_the_blocks_own_frames() {
        let (chunk, sizes) = (8, [5, 7, 3]);
        let frames: usize = sizes.iter().sum();
        let mut impulse = vec![0.0f32; frames];
        impulse[2] = 1.0;
        let mut pipeline = Pipeline::default();
        let (heard, _) = pipeline.render_blocks(
            &mut OneChunkBehind::new(chunk),
            &[impulse.clone(), impulse.clone()],
            &sizes,
            &ProcessContext::new(),
        );
        assert_eq!(heard, [impulse.clone(), impulse]);
        assert_eq!(
            pipeline.blocks_given(),
            [8, 8],
            "the 15 frames and the 8 that flush them, in whole chunks"
        );
    }
}
