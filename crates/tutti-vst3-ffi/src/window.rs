//! [`Window`]: the frames of a block one call to the plugin is handed.

use tutti_graph::Offset;
use tutti_units::Samples;

/// Frames `start..start + len` of a block: what one `process` call carries when
/// a transport change cuts the block into pieces.
///
/// An event or a parameter point belongs to the window that holds its frame, and
/// is staged at its frame counted from the window's start, so the plugin sees
/// each frame once and a window's first frame as 0. The default window holds
/// every frame, so a block that is not cut is one window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    start: Samples,
    len: Samples,
}

impl Default for Window {
    /// The window of every frame: a block that is not cut.
    fn default() -> Self {
        Self::new(Samples::ZERO, Samples::new(usize::MAX))
    }
}

impl Window {
    /// The `len` frames from the block's frame `start`.
    #[must_use]
    pub const fn new(start: Samples, len: Samples) -> Self {
        Self { start, len }
    }

    /// `at`, counted from the window's start, or `None` outside the window.
    #[must_use]
    pub fn offset(self, at: Offset) -> Option<Offset> {
        let rest = at.index().checked_sub(self.start.get())?;
        Offset::new(Samples::new(rest), self.len)
    }

    /// [`offset`](Self::offset) for the `i32` frame of an SDK `sampleOffset`; a
    /// negative frame is outside every window.
    #[must_use]
    pub fn sample_offset(self, at: i32) -> Option<i32> {
        let at = Offset::new(
            Samples::new(usize::try_from(at).ok()?),
            Samples::new(usize::MAX),
        )?;
        let rest = self.offset(at)?;
        Some(i32::try_from(rest.get()).unwrap_or(i32::MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> Window {
        Window::new(Samples::new(32), Samples::new(16))
    }

    #[test]
    fn a_frame_is_in_the_window_from_its_first_frame_up_to_its_end_excluded() {
        let at = |frame| Offset::of(Samples::new(frame), Samples::new(64));
        assert_eq!(window().offset(at(31)), None);
        assert_eq!(window().offset(at(32)), Some(at(0)));
        assert_eq!(window().offset(at(47)), Some(at(15)));
        assert_eq!(window().offset(at(48)), None);
    }

    #[test]
    fn an_sdk_offset_is_counted_from_the_start_and_a_negative_one_is_outside() {
        assert_eq!(window().sample_offset(40), Some(8));
        assert_eq!(window().sample_offset(48), None);
        assert_eq!(window().sample_offset(-1), None);
        assert_eq!(Window::default().sample_offset(i32::MAX), Some(i32::MAX));
    }
}
