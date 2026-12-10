//! A block cut at its transport changes: [`Pieces`].
//!
//! A format with no inter-block transport event (VST2, VST3, AU) reads one transport per
//! process call, so a block with a change inside it is rendered as several
//! calls, one per stretch the transport holds over. [`Pieces`] is that cut,
//! shared by every such format, so the frame a change lands on is cut in one
//! place.

use tutti_graph_node::Offset;
use tutti_units::Samples;

use crate::{TransportChange, TransportInfo};

/// Frames `start..start + len` of a block: what one `process` call carries when
/// a transport change cuts the block into pieces.
///
/// An event or a parameter point belongs to the window that holds its frame, and
/// is staged at its frame counted from the window's start, so the plugin sees
/// each frame once and a window's first frame as 0. The default window holds
/// every frame, so a block that is not cut is one window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// The block frame the window starts at.
    pub start: Samples,
    /// The window's frames.
    pub len: Samples,
}

impl Default for Window {
    /// The window of every frame: a block that is not cut.
    fn default() -> Self {
        Self {
            start: Samples::ZERO,
            len: Samples::new(usize::MAX),
        }
    }
}

impl Window {
    /// `at`, counted from the window's start, or `None` outside the window.
    #[must_use]
    pub fn offset(self, at: Offset) -> Option<Offset> {
        let rest = at.index().checked_sub(self.start.get())?;
        Offset::new(Samples::new(rest), self.len)
    }

    /// [`offset`](Self::offset) for the `i32` block frame an SDK `sampleOffset`
    /// carries, answered as the window-relative `i32` the plugin is told: `None`
    /// for a negative frame, one before the window's start or one at or past
    /// its end. The window's end is judged here, against the window's own
    /// length; [`block_offset`](Self::block_offset) is the other direction,
    /// from the window-relative stamp back to a block offset.
    #[must_use]
    pub fn sample_offset(self, at: i32) -> Option<i32> {
        let at = Offset::new(
            Samples::new(usize::try_from(at).ok()?),
            Samples::new(usize::MAX),
        )?;
        let rest = self.offset(at)?;
        Some(i32::try_from(rest.get()).unwrap_or(i32::MAX))
    }

    /// The inverse of [`sample_offset`](Self::sample_offset): a window-relative
    /// `stamp` as a block [`Offset`], or `None` for a negative stamp or one at
    /// or past the window's length. The bound is checked once, by
    /// [`Offset::new`] against the window's end (`start + len`, at most the
    /// block's); [`sample_offset`](Self::sample_offset) is the other direction.
    #[must_use]
    pub fn block_offset(self, stamp: i32) -> Option<Offset> {
        let end = self.start.get().checked_add(self.len.get())?;
        let frame = self.start.get().checked_add(usize::try_from(stamp).ok()?)?;
        Offset::new(Samples::new(frame), Samples::new(end))
    }
}

/// One stretch of a block over which the transport is one reading: the
/// [`window`](Self::window) of frames it covers, told
/// [`transport`](Self::transport).
#[derive(Debug, Clone, Copy)]
pub struct Piece<'a> {
    /// The piece's frames: at least one.
    pub window: Window,
    /// The transport at the piece's first frame: the block's own for the
    /// first piece, the change's for each later one.
    pub transport: &'a TransportInfo,
}

/// The pieces of a block of `frames` frames, cut at its transport changes
/// ([`TransportChange`]), in order.
///
/// The first piece starts at frame 0 and carries the block's own transport;
/// each later piece starts at a change's frame and carries that change's
/// transport. The pieces tile the block: each starts where the one before it
/// ends, and none is empty. With `n` changes there are at most `n + 1`
/// pieces, so a block with the producer's bound
/// ([`MAX_TRANSPORT_CHANGES`](tutti_graph_node::MAX_TRANSPORT_CHANGES)) has at most
/// that bound plus one. Allocation-free: an iterator over the slice.
///
/// The producer gives changes at distinct, increasing frames inside the block
/// and none at frame 0. A change that is not so (at frame 0, at or past the
/// block's end, or not after the one before it) is skipped: its transport is
/// never told, and no empty piece is yielded.
///
/// # Examples
///
/// ```
/// use tutti_plugin_types::{Pieces, Samples, TransportChange, TransportInfo};
/// use tutti_units::{Bpm, SampleRate};
///
/// let head = TransportInfo::new(SampleRate::of(48_000.0));
/// let change = TransportChange {
///     offset: 32,
///     transport: head.tempo(Bpm::of(140.0)),
/// };
/// let lens: Vec<_> = Pieces::new(Samples::new(64), &head, &[change])
///     .map(|piece| (piece.window.start.get(), piece.window.len.get()))
///     .collect();
/// assert_eq!(lens, [(0, 32), (32, 32)]);
/// ```
#[derive(Debug, Clone)]
pub struct Pieces<'a> {
    frames: usize,
    start: usize,
    transport: &'a TransportInfo,
    rest: &'a [TransportChange],
}

impl<'a> Pieces<'a> {
    /// The pieces of a block of `frames` frames whose first frame is told
    /// `head`, cut at `changes`.
    #[must_use]
    pub fn new(frames: Samples, head: &'a TransportInfo, changes: &'a [TransportChange]) -> Self {
        Self {
            frames: frames.get(),
            start: 0,
            transport: head,
            rest: changes,
        }
    }
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;

    fn next(&mut self) -> Option<Piece<'a>> {
        if self.start >= self.frames {
            return None;
        }
        let (start, transport) = (self.start, self.transport);
        // The next change that is after this piece's start and inside the
        // block cuts it; one that is not is skipped.
        let mut end = self.frames;
        while let Some((change, rest)) = self.rest.split_first() {
            self.rest = rest;
            let at = usize::try_from(change.offset).unwrap_or(usize::MAX);
            if at > start && at < self.frames {
                end = at;
                self.transport = &change.transport;
                break;
            }
        }
        self.start = end;
        Some(Piece {
            window: Window {
                start: Samples::new(start),
                len: Samples::new(end - start),
            },
            transport,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_graph_node::MAX_TRANSPORT_CHANGES;
    use tutti_units::{Bpm, SampleRate};

    fn head() -> TransportInfo {
        TransportInfo::new(SampleRate::of(48_000.0))
    }

    /// A change at `offset` whose tempo is `100 + offset`, so a piece names the
    /// change it came from.
    fn change(offset: u32) -> TransportChange {
        TransportChange {
            offset,
            transport: head().tempo(Bpm::of(100.0 + f64::from(offset))),
        }
    }

    /// `(start, len, tempo)` of each piece.
    fn cut(frames: usize, changes: &[TransportChange]) -> Vec<(usize, usize, f64)> {
        let head = head();
        Pieces::new(Samples::new(frames), &head, changes)
            .map(|p| {
                (
                    p.window.start.get(),
                    p.window.len.get(),
                    p.transport.timing.tempo.get(),
                )
            })
            .collect()
    }

    fn base() -> f64 {
        head().timing.tempo.get()
    }

    #[test]
    fn no_change_is_one_piece_of_the_whole_block() {
        assert_eq!(cut(64, &[]), [(0, 64, base())]);
    }

    #[test]
    fn a_change_cuts_two_pieces_whose_lengths_sum_to_the_block() {
        assert_eq!(cut(64, &[change(32)]), [(0, 32, base()), (32, 32, 132.0)]);
    }

    #[test]
    fn adjacent_changes_make_pieces_of_one_frame() {
        assert_eq!(
            cut(8, &[change(1), change(2)]),
            [(0, 1, base()), (1, 1, 101.0), (2, 6, 102.0)]
        );
    }

    #[test]
    fn a_change_at_the_last_frame_leaves_a_final_piece_of_one_frame() {
        assert_eq!(cut(8, &[change(7)]), [(0, 7, base()), (7, 1, 107.0)]);
    }

    #[test]
    fn eight_changes_make_nine_pieces_that_tile_the_block() {
        let changes: Vec<_> = (1..=MAX_TRANSPORT_CHANGES as u32)
            .map(|i| change(i * 7))
            .collect();
        let pieces = cut(100, &changes);
        assert_eq!(pieces.len(), MAX_TRANSPORT_CHANGES + 1);
        let mut at = 0;
        for (start, len, _) in &pieces {
            assert_eq!(*start, at, "each piece starts where the one before ends");
            assert!(*len > 0);
            at += len;
        }
        assert_eq!(at, 100);
        assert_eq!(pieces[8].2, 156.0);
    }

    #[test]
    fn a_change_at_frame_zero_or_past_the_block_is_skipped() {
        assert_eq!(
            cut(8, &[change(0), change(8), change(99)]),
            [(0, 8, base())]
        );
    }

    #[test]
    fn an_unsorted_or_repeated_change_is_skipped_and_never_yields_an_empty_piece() {
        assert_eq!(
            cut(16, &[change(5), change(5), change(3), change(9)]),
            [(0, 5, base()), (5, 4, 105.0), (9, 7, 109.0)]
        );
    }

    fn window() -> Window {
        Window {
            start: Samples::new(32),
            len: Samples::new(16),
        }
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

    #[test]
    fn sample_offset_of_block_offset_is_the_stamp_inside_the_window_and_none_outside() {
        for stamp in [0, 1, 15] {
            let at = window().block_offset(stamp).expect("inside");
            assert_eq!(at.index(), 32 + stamp as usize);
            assert_eq!(
                window().sample_offset(i32::try_from(at.get()).unwrap()),
                Some(stamp)
            );
        }
        for stamp in [-1, 16, 17, i32::MAX] {
            assert_eq!(window().block_offset(stamp), None, "stamp {stamp}");
        }
    }
}
