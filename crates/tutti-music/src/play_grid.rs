//! [`PlayGrid`]: a stride of the play clock.

use core::num::NonZeroU32;

/// A stride of the play clock's grid, in play frames: a source on it sends a
/// piece on every frame whose play count is a multiple of the stride.
///
/// Its own type, so a play stride is never taken for an effect's stream
/// period (`tutti_dsp::COEFF_INTERVAL`): the play clock restarts at every play start,
/// the stream clock does not. Every `NonZeroU32` is a stride.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlayGrid(NonZeroU32);

impl PlayGrid {
    /// A grid every `stride` play frames.
    #[must_use]
    pub const fn new(stride: NonZeroU32) -> Self {
        Self(stride)
    }

    /// The stride.
    #[must_use]
    pub const fn get(self) -> NonZeroU32 {
        self.0
    }

    /// Returns the stride in play frames, as a plain count.
    #[must_use]
    pub const fn stride(self) -> u32 {
        self.0.get()
    }
}

impl From<PlayGrid> for NonZeroU32 {
    fn from(grid: PlayGrid) -> Self {
        grid.0
    }
}

/// The control grid: 32 play frames, the step every control lane and the
/// envelope follower send on.
pub const CONTROL_GRID: PlayGrid = PlayGrid(NonZeroU32::new(32).expect("32 is not zero"));
