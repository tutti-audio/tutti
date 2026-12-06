//! The graph's **play clock**: a frame count that runs one per frame,
//! rolling or stopped, restarts at 0 on every play start, and ignores seeks,
//! loops and tempo. What a free-running (seconds-clocked) modulation layer
//! reads its phase from, so its phase is a function of time
//! since the play start, equal live and in an export from the same beat.
//!
//! - [`PlayReading`]: the clock at one frame, `(epoch, play)`.
//! - [`PlayClock`]: the clock as a block carries it ([`Env::play`]), from
//!   which [`Env::play_at`] answers at any frame of the block, through every
//!   play start inside it.
//! - [`Cx::play_at`](crate::Cx::play_at): the clock at a node's **input**
//!   time, through the executor's [`TransportHistory`](crate::TransportHistory)
//!   before the block's first frame.
//!
//! **The rules.** The executor keeps it: it starts at 0 in every executor
//! (a fork's included); it resets to 0 on the frame of every stopped→playing
//! transition (between blocks, or a start inside a block's
//! [changes](Env::changes)) and takes a new **epoch** there; nothing else
//! resets it. Epochs come from one process-wide counter, so no fork's
//! epoch equals a live one's, and a reading taken from one executor never
//! names a play start of another.

use tutti_units::{Frame, PlayReading, Samples};

use crate::node::time::Env;
use crate::node::time::Offset;

/// The epoch mask: epochs live below [`PlayReading::EPOCHS`].
const EPOCH_MASK: u32 = PlayReading::EPOCHS - 1;

/// The play clock as a block carries it ([`Env::play`]): the reading at the
/// block's first frame, and the epoch the block's first play start inside
/// it takes (each later start one more), reserved by the executor.
///
/// Read it through [`Env::play_at`], which applies the starts in
/// [`Env::changes`]; the fields are what the executor hands every node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PlayClock {
    /// The clock at the block's first frame.
    pub start: PlayReading,
    /// The epoch of the first play start *inside* the block (a change from
    /// stopped to playing); the `k`-th takes `next_epoch + k`, modulo
    /// [`PlayReading::EPOCHS`]. Unused in a block with none.
    pub next_epoch: u32,
}

impl PlayClock {
    /// Epoch 0, play 0: for an [`Env`] built by hand (a test, a node driven
    /// outside a graph). Executors take their epochs from the process-wide
    /// counter, which starts at 1.
    pub const ZERO: Self = Self {
        start: PlayReading {
            epoch: 0,
            play: Frame::ZERO,
        },
        next_epoch: 0,
    };
}

impl Env {
    /// The play clock at frame `offset` of this block: [`play`](Self::play)'s
    /// reading advanced one per frame, restarted at 0 in a new epoch on the
    /// frame of each stopped→playing change in [`changes`](Self::changes)
    /// at or before `offset`. A start at the block's first frame is already
    /// in `play`; the executor put it there. Allocation-free.
    pub fn play_at(&self, offset: Offset) -> PlayReading {
        let mut at = self.play.start;
        let mut from = 0usize;
        let mut playing = self.transport.playing;
        let mut k = 0u32;
        for c in self.changes.as_slice() {
            if c.at > offset {
                break;
            }
            if !playing && c.to.playing {
                at = PlayReading {
                    epoch: self.play.next_epoch.wrapping_add(k) & EPOCH_MASK,
                    play: Frame::ZERO,
                };
                from = c.at.index();
                k += 1;
            }
            playing = c.to.playing;
        }
        at.after(Samples::new(offset.index() - from))
    }

    /// How many play starts (stopped→playing changes) lie inside the block,
    /// after its first frame: the epochs the executor reserves for it.
    #[must_use]
    pub fn play_starts(&self) -> u32 {
        let mut playing = self.transport.playing;
        let mut n = 0;
        for c in self.changes.as_slice() {
            n += u32::from(!playing && c.to.playing);
            playing = c.to.playing;
        }
        n
    }

    /// Whether the transport is playing on the block's last frame.
    #[must_use]
    pub fn playing_at_end(&self) -> bool {
        self.changes
            .as_slice()
            .last()
            .map_or(self.transport.playing, |c| c.to.playing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::time::{TransportChanges, TransportPosition};
    use tutti_units::{Beat, Bpm, SampleRate};

    fn t(playing: bool) -> TransportPosition {
        TransportPosition::new(playing, Bpm::of(120.0), Beat::new(0.0), None)
    }

    fn env(first: bool, changes: &[(usize, bool)], play: PlayClock) -> Env {
        let mut ch = TransportChanges::NONE;
        for &(at, p) in changes {
            ch.push(Offset::raw(at as u32), t(p)).expect("fits");
        }
        Env {
            frame: Frame::new(1_000),
            sample_rate: SampleRate::SR_48K,
            block_len: Samples::new(64),
            transport: t(first),
            changes: ch,
            play,
        }
    }

    /// A reading round-trips through its word.
    #[test]
    fn a_reading_packs_into_one_word() {
        let r = PlayReading {
            epoch: PlayReading::EPOCHS - 1,
            play: Frame::new(123_456_789_012),
        };
        assert_eq!(PlayReading::unpack(r.pack()), r);
        let z = PlayReading::default();
        assert_eq!(PlayReading::unpack(z.pack()), z);
    }

    /// Inside a block the clock runs one per frame, and a start inside it
    /// restarts it at 0 on the start's frame, in the next reserved epoch; a
    /// stop or a seek while playing restarts nothing.
    #[test]
    fn a_start_inside_a_block_restarts_the_clock_on_its_frame() {
        let clock = PlayClock {
            start: PlayReading {
                epoch: 7,
                play: Frame::new(500),
            },
            next_epoch: 30,
        };
        // Stopped, starts at 20, a seek (playing → playing) at 40, stops at
        // 50, starts again at 60.
        let e = env(
            false,
            &[(20, true), (40, true), (50, false), (60, true)],
            clock,
        );
        let at = |i: usize| e.play_at(Offset::raw(i as u32));
        assert_eq!(
            at(0),
            PlayReading {
                epoch: 7,
                play: Frame::new(500)
            }
        );
        assert_eq!(
            at(19),
            PlayReading {
                epoch: 7,
                play: Frame::new(519)
            }
        );
        assert_eq!(
            at(20),
            PlayReading {
                epoch: 30,
                play: Frame::new(0)
            }
        );
        assert_eq!(
            at(45),
            PlayReading {
                epoch: 30,
                play: Frame::new(25)
            }
        );
        assert_eq!(
            at(55),
            PlayReading {
                epoch: 30,
                play: Frame::new(35)
            }
        );
        assert_eq!(
            at(60),
            PlayReading {
                epoch: 31,
                play: Frame::new(0)
            }
        );
        assert_eq!(
            at(63),
            PlayReading {
                epoch: 31,
                play: Frame::new(3)
            }
        );
        assert_eq!(e.play_starts(), 2);
        assert!(e.playing_at_end());
    }
}
