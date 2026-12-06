//! The declick fade: the law every one runs, its gains and the progress of one
//! fade across blocks. The lane arithmetic it uses is `tutti_graph_node`'s
//! [`fade_gains`] and [`fade_in`].

use tutti_buffers::Float;
use tutti_curve::FadeLaw;
use tutti_graph_node::{fade_gains, fade_in};
use tutti_units::Samples;

/// The law every declick fade runs: an edge's weight, a unit's mode weights
/// and a param port's source change all fade in phase.
const DECLICK_LAW: FadeLaw = FadeLaw::EqualAmplitude;

/// `(out, in)`: the gains of frame `j` of a declick of `len` frames.
#[inline]
pub(crate) fn declick_gains<F: Float>(j: Samples, len: Samples) -> (F, F) {
    fade_gains(DECLICK_LAW, j, len)
}

/// `start` moved to `goal` at frame `j` of a declick of `len` frames, and
/// exactly `goal` from `len` on.
#[inline]
pub(crate) fn declick_between<F: Float>(start: F, goal: F, j: Samples, len: Samples) -> F {
    fade_in(DECLICK_LAW, start, goal, j, len)
}

/// How far one declick fade has run: the frames of its length it has run, or
/// `None` when it does not. The length is [`Prepare::declick`] and is the
/// caller's: every method that needs it takes it, so a fade reads the length
/// of the plan it runs in and no copy of it goes stale.
///
/// A fade is *running* from [`restart`](Self::restart) until the block that
/// runs its last frame (or [`cut`](Self::cut)). A running fade's progress may
/// exceed the length it is read against (one carried to a shorter length): its
/// next block is its last, at the goal.
///
/// [`Prepare::declick`]: tutti_graph_node::Prepare
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Progress(Option<Samples>);

impl Progress {
    /// A fade about to run its first frame over `len` frames.
    pub(crate) fn started(len: Samples) -> Self {
        let mut p = Self::default();
        p.restart(len);
        p
    }

    /// Run again from the first frame. A fade of no frames has none to run,
    /// and stays idle.
    pub(crate) fn restart(&mut self, len: Samples) {
        self.0 = (len > Samples::ZERO).then_some(Samples::ZERO);
    }

    /// End the fade where it is: it no longer runs.
    pub(crate) fn cut(&mut self) {
        self.0 = None;
    }

    /// Whether the fade has a block left to run.
    pub(crate) fn running(self) -> bool {
        self.0.is_some()
    }

    /// The frames run so far: the fade's frame the next block starts at. The
    /// whole `len` when the fade does not run.
    pub(crate) fn done(self, len: Samples) -> Samples {
        self.0.unwrap_or(len)
    }

    /// The frames of `len` left to run.
    pub(crate) fn remaining(self, len: Samples) -> Samples {
        len.remaining_after(self.done(len))
    }

    /// `frames` more have run; the fade stops running once it has run `len`.
    pub(crate) fn advance(&mut self, frames: Samples, len: Samples) {
        if let Some(at) = &mut self.0 {
            *at += frames;
            if *at >= len {
                self.0 = None;
            }
        }
    }

    /// The last frame run: the one before [`done`](Self::done).
    pub(crate) fn last_frame(self, len: Samples) -> Samples {
        self.done(len).remaining_after(Samples::new(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A declick of no frames never runs: starting or restarting it leaves it
    /// idle, so no block reads a gain over a zero length.
    #[test]
    fn a_zero_length_declick_never_runs() {
        assert!(!Progress::started(Samples::ZERO).running());
        let mut p = Progress::default();
        p.restart(Samples::ZERO);
        assert!(!p.running());
        assert!(Progress::started(Samples::new(1)).running());
    }

    /// A fade read against a shorter length than it started under keeps its
    /// progress and runs one last block, then stops.
    #[test]
    fn a_fade_past_its_length_runs_one_more_block() {
        let mut p = Progress::started(Samples::new(240));
        p.advance(Samples::new(200), Samples::new(240));
        let len = Samples::new(120);
        assert_eq!((p.running(), p.done(len)), (true, Samples::new(200)));
        p.advance(Samples::new(64), len);
        assert!(!p.running());
        assert_eq!(p.done(len), len);
    }
}
