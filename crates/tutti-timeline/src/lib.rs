#![doc = include_str!("../README.md")]
//! Musical time: where the playhead is, how fast it moves, and what moves it.
//!
//! Split by *who decides*. [`TransportSettings`] holds the plain values (tempo,
//! meter) that anyone may store into; [`MotionFsm`] holds the
//! state machine that may reject or defer a play/stop/locate, and the loop
//! region and takes recording that the engine owns. [`Transport`] is
//! the two halves as one handle, and [`TransportAudio`] holds the engine's
//! playhead, which the graph reads from each block's `Env`.
//!
//! The traits below are the read side: [`Timeline`] is what a reader outside
//! the graph consults (a node reads its block's `Env`)
//! and `RenderClock` (`tutti-graph-node`'s) is what a renderer drives; [`OfflineTimeline`] and
//! [`FrozenClock`] are its clocks.
//!
//! `tutti-engine`'s `Engine` holds a [`TransportAudio`], the audio-thread side
//! of a [`Transport`] (taken once): the clock, the motion machine and the
//! timed commands behind one value that private fields keep in order.

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod audio;
#[cfg(test)]
mod beat_walk;
mod clock;
mod command;
mod fsm;
mod handle;
mod loop_region;
mod motion;
mod offline;
mod project_meter;
mod project_timecode;
mod settings;
mod state;
mod tempo_reader;
mod timed;
mod timeline;
mod walk;

pub use audio::{Applied, AudioTaken, TransportAudio};
pub use command::{AfterLocate, FadeOut, MotionCommand, Roll};
pub use handle::Transport;
pub use loop_region::{LoopEdit, LoopRegion};
pub use motion::{MotionFsm, MotionState};
pub use offline::{OfflineTimeline, OfflineTimelineConfig};
pub use project_meter::{
    ProjectMeter, TimeSignatureCell, TimeSignatureSlot, TimeSignatureSlotReader,
};
pub use project_timecode::ProjectTimecode;
pub use settings::TransportSettings;
pub use tempo_reader::TempoReader;
pub use timed::{
    IMMEDIATE_RESERVE, RECORDING_CAPACITY, Recording, SCHEDULE_CAPACITY, Scheduled, TakeId,
    TimedError, TransportCommand,
};

pub use timeline::{OfflineClock, OfflineTransport, Timeline};
pub use walk::UpcomingTempo;

/// A clock that does not move.
///
/// For rendering a graph with no time-dependent nodes — a synth patch, a test
/// tone, an impulse response. It exists so that "this graph has no transport"
/// is something a caller *states* rather than something they omit: a renderer
/// takes a clock, so forgetting one is a compile error instead of a silently
/// silent render.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrozenClock;

impl tutti_graph_node::RenderClock for FrozenClock {
    fn advance(&self, _frames: tutti_units::Samples) {}

    /// Stopped at beat zero, every block: "this graph has no transport".
    fn graph_block(
        &self,
    ) -> (
        tutti_graph_node::TransportPosition,
        tutti_graph_node::TransportChanges,
    ) {
        (
            tutti_graph_node::TransportPosition::default(),
            tutti_graph_node::TransportChanges::NONE,
        )
    }
}

#[cfg(test)]
mod error_bounds {
    //! Each error type this crate returns is an `Error` a caller can box and move
    //! (`?` into `Box<dyn Error + Send + Sync>`); the bound is checked where the
    //! function is written, so a non-`Send` field fails the build.

    fn err<T: std::error::Error + Send + Sync + 'static>() {}

    #[allow(dead_code)]
    fn the_errors_are_boxable() {
        err::<crate::AudioTaken>();
        err::<crate::TimedError<crate::TransportCommand>>();
    }
}
