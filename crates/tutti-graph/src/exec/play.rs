//! What an executor keeps of the play clock between blocks, and publishes
//! for the control side. The clock a node reads is `PlayClock` and
//! [`Env::play_at`]; epochs come from one process-wide counter, so no fork's
//! epoch equals a live one's.

use std::sync::atomic::{AtomicU32, Ordering};

use tutti_graph_node::{Env, Offset, PlayClock};
use tutti_rt::{GaugeWord, GaugeWriter};
use tutti_units::{Frame, PlayReading, Samples};

/// The process-wide epoch counter. Starts at 1, so the [`PlayClock::ZERO`]
/// of a hand-built [`Env`] (epoch 0) is no executor's until it wraps.
static EPOCHS: AtomicU32 = AtomicU32::new(1);

/// `n` fresh epochs, consecutive modulo [`PlayReading::EPOCHS`]: the first.
/// Wait-free; called on the audio thread at a play start.
pub(crate) fn fresh_epochs(n: u32) -> u32 {
    EPOCHS.fetch_add(n, Ordering::Relaxed) & (PlayReading::EPOCHS - 1)
}

/// What an executor keeps of the clock between blocks, and publishes for
/// the control side.
#[derive(Debug)]
pub(crate) struct PlayState {
    /// The reading at the next block's first frame (before a start there).
    next: PlayReading,
    /// Whether the transport was playing on the last block's last frame.
    playing: bool,
    /// The last block's end reading, for
    /// [`Editor::play_reading`](crate::Editor::play_reading).
    published: GaugeWriter<Played>,
}

impl PlayState {
    /// A fresh clock: play 0, in a fresh epoch, stopped.
    pub(crate) fn new(mut published: GaugeWriter<Played>) -> Self {
        let next = PlayReading {
            epoch: fresh_epochs(1),
            play: Frame::ZERO,
        };
        published.set(Played(next));
        Self {
            next,
            playing: false,
            published,
        }
    }

    /// The clock for a block starting with `playing`, with `starts` play
    /// starts inside it: a start at its first frame (stopped before, playing
    /// now) restarts the clock in a fresh epoch here. Wait-free.
    pub(crate) fn begin(&self, playing: bool, starts: u32) -> PlayClock {
        let start = if playing && !self.playing {
            PlayReading {
                epoch: fresh_epochs(1),
                play: Frame::ZERO,
            }
        } else {
            self.next
        };
        PlayClock {
            start,
            next_epoch: if starts > 0 { fresh_epochs(starts) } else { 0 },
        }
    }

    /// Records the block `env` (whose clock [`begin`](Self::begin) made):
    /// the next block starts where it ends. Publishes that reading. A block
    /// of no frames advances nothing: the next block starts at its reading.
    pub(crate) fn end(&mut self, env: &Env) {
        let len = env.block_len.get();
        self.next = match len.checked_sub(1) {
            Some(_) => env
                .play_at(Offset::last(env.block_len))
                .after(Samples::new(1)),
            None => env.play.start,
        };
        self.playing = env.playing_at_end();
        self.published.set(Played(self.next));
    }

    /// The reading at the next block's first frame.
    pub(crate) fn reading(&self) -> PlayReading {
        self.next
    }

    /// Rescales the count to the same wall-clock time at a new rate (a
    /// re-prepare's rate change, as the executor's frame is).
    pub(crate) fn rescale(&mut self, ratio: f64) {
        self.next.play = self.next.play.scaled(ratio);
    }
}

/// The play clock as a gauge reads it: packed in one word
/// ([`PlayReading::pack`]), so the epoch and the count are read together.
/// The gauge's store releases and its load acquires, as the clock's
/// publication needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Played(pub(crate) PlayReading);

impl GaugeWord for Played {
    fn to_bits(self) -> u64 {
        self.0.pack()
    }
    fn from_bits(bits: u64) -> Self {
        Self(PlayReading::unpack(bits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_graph_node::{TransportChanges, TransportPosition};
    use tutti_rt::gauge;
    use tutti_units::{Beat, Bpm, SampleRate};

    fn env(playing: bool, play: PlayClock) -> Env {
        Env {
            frame: Frame::new(1_000),
            sample_rate: SampleRate::SR_48K,
            block_len: Samples::new(64),
            transport: TransportPosition::new(playing, Bpm::of(120.0), Beat::new(0.0), None),
            changes: TransportChanges::NONE,
            play,
        }
    }

    /// The executor's state across blocks: the clock continues from block
    /// to block, a start between blocks restarts it at the next block's
    /// first frame in a fresh epoch, and the published reading is the next
    /// block's start.
    #[test]
    fn a_start_between_blocks_restarts_the_next_block() {
        let (writer, reader) = gauge(Played(PlayReading::default()));
        let mut s = PlayState::new(writer);
        let e1 = env(false, s.begin(false, 0));
        assert_eq!(e1.play.start.play, Frame::new(0));
        s.end(&e1);
        assert_eq!(reader.get().0.play, Frame::new(64));
        let e2 = env(true, s.begin(true, 0));
        assert_eq!(e2.play.start.play, Frame::new(0), "a start restarts it");
        assert_ne!(e2.play.start.epoch, e1.play.start.epoch, "in a new epoch");
        s.end(&e2);
        let e3 = env(true, s.begin(true, 0));
        assert_eq!(e3.play.start, e2.play.start.after(Samples::new(64)));
        s.end(&e3);
        assert_eq!(reader.get().0, e3.play.start.after(Samples::new(64)));
    }

    /// A block of no frames advances the clock by nothing.
    #[test]
    fn an_empty_block_advances_nothing() {
        let (writer, reader) = gauge(Played(PlayReading::default()));
        let mut s = PlayState::new(writer);
        let e1 = env(false, s.begin(false, 0));
        s.end(&e1);
        let before = s.reading();
        for k in 0..2 {
            let mut empty = env(false, s.begin(false, 0));
            empty.block_len = Samples::new(0);
            s.end(&empty);
            assert_eq!(s.reading(), before, "empty block {k}");
            assert_eq!(reader.get().0, before);
        }
    }
}
