//! [`Planes`] and [`PlanesMut`]: one equal-length run per channel.

use super::bounds;
use crate::ChannelLayout;
use crate::{BufferError, Mono, MonoMut, Sample};
use alloc::vec::Vec;
use core::fmt;
use core::iter::FusedIterator;
use core::ops::Range;
use tutti_units::Samples;

/// Checks the planes' width and that every plane is as long as the first,
/// returning the width and the common length.
fn check<S: Sample, P: AsRef<[S]>>(planes: &[P]) -> Result<(ChannelLayout, Samples), BufferError> {
    let Some(first) = planes.first() else {
        return Err(BufferError::ZeroWidth);
    };
    let layout = ChannelLayout::try_from(planes.len())?;
    let expected = Samples::new(first.as_ref().len());
    for (plane, p) in planes.iter().enumerate() {
        let found = Samples::new(p.as_ref().len());
        if found != expected {
            return Err(BufferError::RaggedPlane {
                plane,
                expected,
                found,
            });
        }
    }
    Ok((layout, expected))
}

/// Borrowed planar audio: one equal-length run per channel.
///
/// The width is the number of planes. Construction checks once that there is
/// at least one plane and that no plane is longer or shorter than the first;
/// nothing after it re-checks. The planes come from a table of slices
/// ([`new`](Self::new)) or from the `Vec`s a caller already holds
/// ([`from_vecs`](Self::from_vecs)).
///
/// [`default`](Default::default) is the view of no channels and no frames: the
/// one `Planes` that [`new`](Self::new) would refuse, there to stand where a
/// view is wanted and none is.
///
/// Two views are equal when they have the same width and every plane holds the
/// same samples over the frames the view covers.
///
/// ```
/// use tutti_buffers::Planes;
/// use tutti_units::Samples;
///
/// let (l, r) = ([1.0f32, 2.0, 3.0], [4.0, 5.0, 6.0]);
/// let slices = [&l[..], &r[..]];
/// let planes = Planes::new(&slices)?;
/// assert_eq!(planes.frames(), Samples::new(3));
/// assert_eq!(planes.plane(1).samples(), &[4.0, 5.0, 6.0]);
/// assert_eq!(planes.iter().len(), 2);
/// assert!(Planes::new(&[&l[..], &r[..2]]).is_err());
/// # Ok::<(), tutti_buffers::BufferError>(())
/// ```
#[derive(Clone, Copy)]
pub struct Planes<'data, S: Sample = f32> {
    planes: Table<'data, S>,
    layout: ChannelLayout,
    start: usize,
    frames: usize,
}

/// The channel slices a [`Planes`] reads: its own shared ones, a
/// [`PlanesMut`]'s read through a shared borrow of them, or a caller's `Vec`s.
enum Table<'data, S> {
    Shared(&'data [&'data [S]]),
    Unique(&'data [&'data mut [S]]),
    Vecs(&'data [Vec<S>]),
}

impl<S> Clone for Table<'_, S> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for Table<'_, S> {}

impl<'data, S> Table<'data, S> {
    /// Channel `c`, whole, or `None` past the last.
    #[inline]
    fn get(self, c: usize) -> Option<&'data [S]> {
        match self {
            Self::Shared(p) => p.get(c).copied(),
            Self::Unique(p) => p.get(c).map(|p| &**p),
            Self::Vecs(p) => p.get(c).map(Vec::as_slice),
        }
    }

    #[inline]
    fn len(self) -> usize {
        match self {
            Self::Shared(p) => p.len(),
            Self::Unique(p) => p.len(),
            Self::Vecs(p) => p.len(),
        }
    }
}

impl<'data, S: Sample> Planes<'data, S> {
    /// The whole of `planes`, whose layout and frame count [`check`] returned.
    fn whole(planes: Table<'data, S>, (layout, frames): (ChannelLayout, Samples)) -> Self {
        Self {
            planes,
            layout,
            start: 0,
            frames: frames.get(),
        }
    }

    /// Wraps `planes`, one slice per channel.
    ///
    /// # Errors
    ///
    /// [`BufferError::ZeroWidth`] for no planes, [`BufferError::Layout`] for
    /// more than `u16::MAX`, and [`BufferError::RaggedPlane`] for a plane whose
    /// length differs from the first's. Nothing is truncated.
    pub fn new(planes: &'data [&'data [S]]) -> Result<Self, BufferError> {
        let dims = check(planes)?;
        Ok(Self::whole(Table::Shared(planes), dims))
    }

    /// Wraps `planes`, one `Vec` per channel, each read whole. Nothing is
    /// copied.
    ///
    /// # Errors
    ///
    /// The same as [`new`](Self::new).
    pub fn from_vecs(planes: &'data [Vec<S>]) -> Result<Self, BufferError> {
        let dims = check(planes)?;
        Ok(Self::whole(Table::Vecs(planes), dims))
    }

    /// Returns the width: the number of planes.
    #[inline]
    #[must_use]
    pub const fn layout(&self) -> ChannelLayout {
        self.layout
    }

    /// Returns the channel count.
    #[inline]
    #[must_use]
    pub const fn channels(&self) -> usize {
        self.layout.count() as usize
    }

    /// Returns the frame count of every plane.
    #[inline]
    #[must_use]
    pub const fn frames(&self) -> Samples {
        Samples::new(self.frames)
    }

    /// Returns whether there are no frames.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.frames == 0
    }

    /// Returns channel `c`.
    ///
    /// # Panics
    ///
    /// If `c` is not below the width ([`get_plane`](Self::get_plane) is the
    /// form that returns `None`).
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn plane(&self, c: usize) -> Mono<'data, S> {
        match self.get_plane(c) {
            Some(plane) => plane,
            None => panic!(
                "channel {c} is out of bounds for {} channels",
                self.channels()
            ),
        }
    }

    /// Returns channel `c`, or `None` past the last.
    #[inline]
    #[must_use]
    pub fn get_plane(&self, c: usize) -> Option<Mono<'data, S>> {
        let plane = self.planes.get(c)?;
        Some(Mono(&plane[self.start..self.start + self.frames]))
    }

    /// Iterates the channels in order.
    #[inline]
    #[must_use]
    pub fn iter(&self) -> PlaneIter<'data, S> {
        PlaneIter {
            table: self.planes,
            channels: 0..self.planes.len(),
            start: self.start,
            frames: self.frames,
        }
    }

    /// Returns the sub-run of every plane covering a frame range.
    ///
    /// # Panics
    ///
    /// If the range is out of bounds ([`get_slice`](Self::get_slice) is the
    /// form that returns `None`).
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn slice(&self, frames: Range<Samples>) -> Planes<'data, S> {
        self.run(&bounds::slice(&frames, self.frames))
    }

    /// Returns the sub-run of every plane covering a frame range, or `None` if
    /// the range is out of bounds.
    #[inline]
    #[must_use]
    pub fn get_slice(&self, frames: Range<Samples>) -> Option<Planes<'data, S>> {
        bounds::get(&frames, self.frames).map(|r| self.run(&r))
    }

    /// The sub-run of an in-bounds frame range.
    #[inline]
    fn run(&self, r: &Range<usize>) -> Planes<'data, S> {
        Planes {
            start: self.start + r.start,
            frames: r.end - r.start,
            ..*self
        }
    }

    /// Splits every plane into the first `at` frames and the rest.
    ///
    /// # Panics
    ///
    /// If `at` is past [`frames`](Self::frames).
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn split_at(&self, at: Samples) -> (Planes<'data, S>, Planes<'data, S>) {
        let at = bounds::split(at, self.frames);
        (self.run(&(0..at)), self.run(&(at..self.frames)))
    }
}

impl<S: Sample> Default for Planes<'_, S> {
    /// No planes, no frames: the empty view. It has no channel, so
    /// [`plane(0)`](Planes::plane) panics on it; [`get_plane`](Planes::get_plane)
    /// is the checked form.
    fn default() -> Self {
        Self {
            planes: Table::Shared(&[]),
            layout: ChannelLayout::EMPTY,
            start: 0,
            frames: 0,
        }
    }
}

impl<S: Sample> PartialEq for Planes<'_, S> {
    fn eq(&self, other: &Self) -> bool {
        self.layout == other.layout
            && self.frames == other.frames
            && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl<S: Sample> fmt::Debug for Planes<'_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Planes")
            .field("frames", &self.frames())
            .field("layout", &self.layout)
            .finish()
    }
}

impl<'data, S: Sample> IntoIterator for Planes<'data, S> {
    type Item = Mono<'data, S>;
    type IntoIter = PlaneIter<'data, S>;

    #[inline]
    fn into_iter(self) -> PlaneIter<'data, S> {
        self.iter()
    }
}

impl<'list, 'data, S: Sample> From<PlanesMut<'list, 'data, S>> for Planes<'list, S> {
    #[inline]
    fn from(view: PlanesMut<'list, 'data, S>) -> Self {
        Self {
            planes: match view.planes {
                MutTable::Slices(p) => Table::Unique(&*p),
                MutTable::Vecs(p) => Table::Vecs(&*p),
            },
            layout: view.layout,
            start: view.start,
            frames: view.frames,
        }
    }
}

/// The channels of a [`Planes`], in order: each item is one channel's
/// [`Mono`] over the frames the view covers.
///
/// A named type so a struct can hold one; it knows its remaining length and
/// runs from either end.
#[derive(Clone)]
pub struct PlaneIter<'data, S: Sample = f32> {
    table: Table<'data, S>,
    channels: Range<usize>,
    start: usize,
    frames: usize,
}

impl<'data, S: Sample> PlaneIter<'data, S> {
    /// Channel `c` over the covered frames. `c` is within the table.
    #[inline]
    fn plane(&self, c: usize) -> Option<Mono<'data, S>> {
        let plane = self.table.get(c)?;
        Some(Mono(&plane[self.start..self.start + self.frames]))
    }
}

impl<S: Sample> fmt::Debug for PlaneIter<'_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlaneIter")
            .field("remaining", &self.channels.len())
            .finish()
    }
}

impl<'data, S: Sample> Iterator for PlaneIter<'data, S> {
    type Item = Mono<'data, S>;

    #[inline]
    fn next(&mut self) -> Option<Mono<'data, S>> {
        let c = self.channels.next()?;
        self.plane(c)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.channels.size_hint()
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Mono<'data, S>> {
        let c = self.channels.nth(n)?;
        self.plane(c)
    }
}

impl<S: Sample> DoubleEndedIterator for PlaneIter<'_, S> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        let c = self.channels.next_back()?;
        self.plane(c)
    }
}

impl<S: Sample> ExactSizeIterator for PlaneIter<'_, S> {}

impl<S: Sample> FusedIterator for PlaneIter<'_, S> {}

/// The channel slices a [`PlanesMut`] writes: a table of slices, or the `Vec`s
/// a caller already holds.
enum MutTable<'list, 'data, S> {
    Slices(&'list mut [&'data mut [S]]),
    Vecs(&'list mut [Vec<S>]),
}

impl<'data, S> MutTable<'_, 'data, S> {
    #[inline]
    fn shared(&self) -> Table<'_, S> {
        match self {
            Self::Slices(p) => Table::Unique(p),
            Self::Vecs(p) => Table::Vecs(p),
        }
    }

    #[inline]
    fn reborrow(&mut self) -> MutTable<'_, 'data, S> {
        match self {
            Self::Slices(p) => MutTable::Slices(p),
            Self::Vecs(p) => MutTable::Vecs(p),
        }
    }

    #[inline]
    fn get_mut(&mut self, c: usize) -> Option<&mut [S]> {
        match self {
            Self::Slices(p) => p.get_mut(c).map(|p| &mut **p),
            Self::Vecs(p) => p.get_mut(c).map(Vec::as_mut_slice),
        }
    }
}

/// The write side of [`Planes`].
///
/// [`iter_mut`](Self::iter_mut) yields one [`MonoMut`] per channel, and the
/// borrow checker keeps them disjoint. [`slice_mut`](Self::slice_mut) narrows
/// every plane to a frame range, and [`as_planes`](Self::as_planes) reads the
/// current contents of every channel, for a kernel that writes in place.
///
/// `default` is the view of no channels and no frames.
///
/// Two lifetimes: `'list` borrows the table of channel slices and `'data` is the
/// slices' own, so a sub-view can borrow the table for less time than the
/// audio. There is no `split_at_mut`: two disjoint views of one table of
/// slices need a second table, which allocates.
///
/// ```
/// use tutti_buffers::PlanesMut;
/// use tutti_units::Samples;
///
/// let (mut l, mut r) = ([0.0f32; 4], [0.0f32; 4]);
/// let mut planes = [&mut l[..], &mut r[..]];
/// let mut out = PlanesMut::new(&mut planes)?;
/// for (c, mut plane) in out.slice_mut(Samples::new(2)..Samples::new(4)).iter_mut().enumerate() {
///     plane.samples_mut().fill(c as f32 + 1.0);
/// }
/// assert_eq!(out.as_planes().plane(1).samples(), &[0.0, 0.0, 2.0, 2.0]);
/// assert_eq!((l, r), ([0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 2.0, 2.0]));
/// # Ok::<(), tutti_buffers::BufferError>(())
/// ```
pub struct PlanesMut<'list, 'data, S: Sample = f32> {
    planes: MutTable<'list, 'data, S>,
    layout: ChannelLayout,
    start: usize,
    frames: usize,
}

impl<'list, 'data, S: Sample> PlanesMut<'list, 'data, S> {
    /// The whole of `planes`, whose layout and frame count [`check`] returned.
    fn whole(
        planes: MutTable<'list, 'data, S>,
        (layout, frames): (ChannelLayout, Samples),
    ) -> Self {
        Self {
            planes,
            layout,
            start: 0,
            frames: frames.get(),
        }
    }

    /// Wraps `planes`, one writable slice per channel.
    ///
    /// # Errors
    ///
    /// The same as [`Planes::new`].
    pub fn new(planes: &'list mut [&'data mut [S]]) -> Result<Self, BufferError> {
        let dims = check(planes)?;
        Ok(Self::whole(MutTable::Slices(planes), dims))
    }

    /// Wraps `planes`, one `Vec` per channel, each written whole. Nothing is
    /// copied and no `Vec` grows.
    ///
    /// # Errors
    ///
    /// The same as [`Planes::new`].
    pub fn from_vecs(planes: &'list mut [Vec<S>]) -> Result<Self, BufferError> {
        let dims = check(planes)?;
        Ok(Self::whole(MutTable::Vecs(planes), dims))
    }

    /// Returns the width: the number of planes.
    #[inline]
    #[must_use]
    pub fn layout(&self) -> ChannelLayout {
        self.as_planes().layout()
    }

    /// Returns the channel count.
    #[inline]
    #[must_use]
    pub fn channels(&self) -> usize {
        self.as_planes().channels()
    }

    /// Returns the frame count of every plane.
    #[inline]
    #[must_use]
    pub fn frames(&self) -> Samples {
        self.as_planes().frames()
    }

    /// Returns whether there are no frames.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.as_planes().is_empty()
    }

    /// Reads every channel as it is now.
    #[inline]
    #[must_use]
    pub fn as_planes(&self) -> Planes<'_, S> {
        Planes {
            planes: self.planes.shared(),
            layout: self.layout,
            start: self.start,
            frames: self.frames,
        }
    }

    /// Reborrows for a shorter lifetime, so the view can be passed on and used
    /// again.
    #[inline]
    #[must_use]
    pub fn reborrow(&mut self) -> PlanesMut<'_, 'data, S> {
        PlanesMut {
            planes: self.planes.reborrow(),
            layout: self.layout,
            start: self.start,
            frames: self.frames,
        }
    }

    /// Returns channel `c` read-only.
    ///
    /// # Panics
    ///
    /// If `c` is not below the width.
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn plane(&self, c: usize) -> Mono<'_, S> {
        self.as_planes().plane(c)
    }

    /// Returns channel `c` read-only, or `None` past the last.
    #[inline]
    #[must_use]
    pub fn get_plane(&self, c: usize) -> Option<Mono<'_, S>> {
        self.as_planes().get_plane(c)
    }

    /// Returns channel `c` writable.
    ///
    /// # Panics
    ///
    /// If `c` is not below the width.
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn plane_mut(&mut self, c: usize) -> MonoMut<'_, S> {
        let channels = self.channels();
        match self.get_plane_mut(c) {
            Some(plane) => plane,
            None => panic!("channel {c} is out of bounds for {channels} channels"),
        }
    }

    /// Returns channel `c` writable, or `None` past the last.
    #[inline]
    #[must_use]
    pub fn get_plane_mut(&mut self, c: usize) -> Option<MonoMut<'_, S>> {
        let (start, end) = (self.start, self.start + self.frames);
        let plane = self.planes.get_mut(c)?;
        Some(MonoMut(&mut plane[start..end]))
    }

    /// Iterates the channels in order, read-only.
    #[inline]
    #[must_use]
    pub fn iter(&self) -> PlaneIter<'_, S> {
        self.as_planes().iter()
    }

    /// Iterates the channels in order, each a writable view disjoint from the
    /// others.
    #[inline]
    #[must_use]
    pub fn iter_mut(&mut self) -> PlaneIterMut<'_, 'data, S> {
        let (start, end) = (self.start, self.start + self.frames);
        let inner = match &mut self.planes {
            MutTable::Slices(p) => Inner::Slices(p.iter_mut()),
            MutTable::Vecs(p) => Inner::Vecs(p.iter_mut()),
        };
        PlaneIterMut { inner, start, end }
    }

    /// Writes silence ([`Sample::SILENCE`]) over every frame of every plane.
    #[inline]
    pub fn silence(&mut self) {
        for mut plane in self.iter_mut() {
            plane.samples_mut().fill(S::SILENCE);
        }
    }

    /// Returns every plane narrowed to a frame range, read-only.
    ///
    /// # Panics
    ///
    /// If the range is out of bounds.
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn slice(&self, frames: Range<Samples>) -> Planes<'_, S> {
        self.as_planes().slice(frames)
    }

    /// Returns every plane narrowed to a frame range, read-only, or `None` if
    /// the range is out of bounds.
    #[inline]
    #[must_use]
    pub fn get_slice(&self, frames: Range<Samples>) -> Option<Planes<'_, S>> {
        self.as_planes().get_slice(frames)
    }

    /// Returns every plane narrowed to a frame range.
    ///
    /// # Panics
    ///
    /// If the range is out of bounds.
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn slice_mut(&mut self, frames: Range<Samples>) -> PlanesMut<'_, 'data, S> {
        let r = bounds::slice(&frames, self.frames);
        self.run_mut(&r)
    }

    /// Returns every plane narrowed to a frame range, or `None` if the range is
    /// out of bounds.
    #[inline]
    #[must_use]
    pub fn get_slice_mut(&mut self, frames: Range<Samples>) -> Option<PlanesMut<'_, 'data, S>> {
        bounds::get(&frames, self.frames).map(|r| self.run_mut(&r))
    }

    /// The sub-view of an in-bounds frame range.
    #[inline]
    fn run_mut(&mut self, r: &Range<usize>) -> PlanesMut<'_, 'data, S> {
        PlanesMut {
            planes: self.planes.reborrow(),
            layout: self.layout,
            start: self.start + r.start,
            frames: r.end - r.start,
        }
    }
}

impl<S: Sample> Default for PlanesMut<'_, '_, S> {
    /// No planes, no frames: the empty view, the write side of
    /// [`Planes::default`]. [`new`](PlanesMut::new) would refuse it.
    fn default() -> Self {
        Self {
            planes: MutTable::Slices(&mut []),
            layout: ChannelLayout::EMPTY,
            start: 0,
            frames: 0,
        }
    }
}

impl<S: Sample> fmt::Debug for PlanesMut<'_, '_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlanesMut")
            .field("frames", &self.frames())
            .field("layout", &self.layout)
            .finish()
    }
}

/// The table's own iterator: slices of slices, or `Vec`s.
enum Inner<'list, 'data, S> {
    Slices(core::slice::IterMut<'list, &'data mut [S]>),
    Vecs(core::slice::IterMut<'list, Vec<S>>),
}

/// The channels of a [`PlanesMut`], in order: each item is one channel's
/// [`MonoMut`], disjoint from the others.
///
/// A named type so a struct can hold one; it knows its remaining length and
/// runs from either end.
pub struct PlaneIterMut<'list, 'data, S: Sample = f32> {
    inner: Inner<'list, 'data, S>,
    start: usize,
    end: usize,
}

impl<S: Sample> fmt::Debug for PlaneIterMut<'_, '_, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlaneIterMut")
            .field("remaining", &self.len())
            .finish()
    }
}

impl<'list, S: Sample> Iterator for PlaneIterMut<'list, '_, S> {
    type Item = MonoMut<'list, S>;

    #[inline]
    fn next(&mut self) -> Option<MonoMut<'list, S>> {
        let (start, end) = (self.start, self.end);
        match &mut self.inner {
            Inner::Slices(it) => it.next().map(|p| MonoMut(&mut p[start..end])),
            Inner::Vecs(it) => it.next().map(|p| MonoMut(&mut p[start..end])),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.inner {
            Inner::Slices(it) => it.size_hint(),
            Inner::Vecs(it) => it.size_hint(),
        }
    }
}

impl<S: Sample> DoubleEndedIterator for PlaneIterMut<'_, '_, S> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        let (start, end) = (self.start, self.end);
        match &mut self.inner {
            Inner::Slices(it) => it.next_back().map(|p| MonoMut(&mut p[start..end])),
            Inner::Vecs(it) => it.next_back().map(|p| MonoMut(&mut p[start..end])),
        }
    }
}

impl<S: Sample> ExactSizeIterator for PlaneIterMut<'_, '_, S> {}

impl<S: Sample> FusedIterator for PlaneIterMut<'_, '_, S> {}
