//! The clock an offline render drives.

use tutti_music::{MeterMap, SmpteTimecode};
use tutti_tempo::TempoMap;
use tutti_units::Samples;

use crate::node::time::{TransportChanges, TransportPosition};

/// A clock an offline render drives, one block at a time.
///
/// `Timeline` is read-only — `beat`/`tempo_map`/`is_rolling` are what a reader
/// consults. Something has to move that position forward, and in a live session
/// it is the audio callback. Offline there is no callback, so the renderer does
/// it: after each block it reports how many frames it produced, and the clock
/// advances by exactly that much.
///
/// A renderer driving the graph (`Executor`) must also *hand*
/// each block a transport, since
/// the graph's clock is the executor's `Env`, not a node — that is
/// [`graph_block`](Self::graph_block), which `render_graph` reads through
/// [`graph_piece`](Self::graph_piece) and so is the one order they are called in. It is still not a supertrait of
/// `Timeline`: a clock that does not move (`FrozenClock`) has a transport to
/// report — stopped, at beat zero — without being a timeline anything reads.
///
/// **Advance AFTER processing, never before.** The engine's clock (whose
/// transport beat-driven nodes read from `Env`) is
/// emit-then-advance: sample 0 of a block carries the block's start beat, and
/// only then does the beat increment. A clock advanced ahead of the render
/// sits one `beats_per_sample` off the transport its nodes read for the
/// entire render — a desync that reads as "the samplers are
/// slightly late" and nothing else.
pub trait RenderClock: Send + Sync {
    /// Advances the playhead by `frames` — a **frame** count, not a sample
    /// count, so it is independent of the render's channel width.
    ///
    /// Call after the block has been processed, never before.
    fn advance(&self, frames: Samples);

    /// The block about to be rendered as the graph takes it: the
    /// transport at the block's first frame, and the changes inside it. Read
    /// **before** the block is processed, as `render_graph` does through
    /// [`graph_piece`](Self::graph_piece), whose default is this over the
    /// whole block.
    ///
    /// Required, not defaulted. The obvious default — stopped, at beat zero —
    /// is right for a clock that does not move and wrong for every clock that
    /// does: a moving clock that fell back on it would advance its clip readers
    /// while every `Env` reader held beat zero, a
    /// desync that renders without an error. A clock that moves must say where
    /// it is.
    fn graph_block(&self) -> (TransportPosition, TransportChanges);

    /// The first piece of a render of `frames`: the transport at its first
    /// frame, the changes inside it, and how many frames it covers. The
    /// default is [`graph_block`](Self::graph_block) over all `frames`; a
    /// clock whose block holds only so many changes covers fewer, and
    /// `render_graph` asks again for the rest after
    /// advancing.
    fn graph_piece(&self, frames: usize) -> (TransportPosition, TransportChanges, usize) {
        let (transport, changes) = self.graph_block();
        (transport, changes, frames)
    }

    /// The project values the graph's nodes read through `Cx::project` while
    /// it renders under this clock. [`ProjectValues::NONE`] (the default) lends
    /// neither.
    fn project(&self) -> ProjectValues<'_> {
        ProjectValues::NONE
    }
}

/// The project's values for one block, lent once per block by the host that
/// renders it and read at any beat the block visits, so a loop wrap and any
/// number of changes inside the block are exact. `Cx::project` carries it.
#[derive(Clone, Copy, Debug)]
pub struct ProjectValues<'a> {
    /// The project's meter, or `None` where the host has none (a hand-built
    /// `Cx`): a node counting bars then counts 4/4 from beat 0.
    pub meter: Option<&'a MeterMap>,
    /// The project's tempo map, or `None` where the host has none (a
    /// hand-built `Cx`): a node placing something by beat then takes the tempo
    /// of the block's transport (`Env::transport`) as it stands. How long a
    /// placed voice has played through a tempo step or ramp is the map's
    /// seconds.
    pub tempo: Option<&'a TempoMap>,
    /// The project's timecode: the SMPTE position of transport position zero
    /// and the frame rate time code is counted at, or `None` where the project
    /// has none: a node that states time code (MTC, MMC) then states none.
    pub timecode: Option<SmpteTimecode>,
}

impl ProjectValues<'_> {
    /// No meter, no tempo map and no timecode.
    pub const NONE: Self = Self {
        meter: None,
        tempo: None,
        timecode: None,
    };
}
