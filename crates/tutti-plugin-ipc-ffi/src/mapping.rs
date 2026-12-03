//! The slab's shared memory: the file, the mapping, and the only copies in and
//! out of it.
//!
//! The mapping is a [`memmap2::MmapRaw`] and is reached only through
//! [`SharedMapping::header`] (a shared reference to the atomics at offset 0),
//! [`SharedMapping::read`] and [`MappingWriter::write`].
//!
//! While the peer runs, two kinds of memory are touched, and no byte is both:
//!
//! - *The header*, through typed atomics each at one size everywhere: the
//!   [`tutti_rt::BlockSeq`] and [`tutti_rt::OneShot`] words are `u64`, the version
//!   and the slot count `u32`.
//! - *The data region*, through [`tutti_rt::SampleWord`] cells: an `f32` sample is
//!   an `AtomicU32` and an `f64` sample an `AtomicU64`, loaded and stored
//!   `Relaxed`, and no other size ever touches a sample. Both processes access a
//!   sample whole and at its own size, so a copy that overlaps the peer's is no
//!   data race and each sample read is a value one side stored; the sequence word
//!   of the slot decides whether what was copied is one block. The data access
//!   takes samples, never a byte range, and refuses an offset off the sample grid.
//!
//! The blob copies ([`Blob`]) are of memory no peer touches while they run.
//!
//! A mapping exists only together with its one [`MappingWriter`] (not `Clone`,
//! `write` takes `&mut self`), so within this process every store into the data
//! region is ordered by the borrow checker. That, and the memory being made here
//! and never resized (sealed against it on Linux, a file in the temp directory's
//! ACL on Windows), is what lets every call in this module be safe.
//!
//! The other side writes the other direction's region (disjoint offsets, decided
//! by `tutti-plugin-ipc`'s layout), and a reader of a region the peer writes
//! copies only between two loads of the slot's sequence that both name the block
//! it wants. A copy that overlapped the peer's rewrite of the slot is discarded,
//! never used.
//!
//! The samples are `f32`/`f64` slices, not `tutti_buffers` views: a channel here
//! is a raw strided run in shared memory with no layout of its own, and the byte
//! offsets and counts are the ABI the two processes agree on.
//!
//! A slab is made with [`MappingWriter::create`], which returns the
//! [`SlabHandle`] the peer opens it with; no caller names, spells or builds
//! one. On unix the handle is a descriptor, sent over the control socket
//! ([`SlabHandle::send`], [`SlabHandle::receive`]) beside the frame that carries
//! its [`SlabWire`]; the memory has no name anywhere. On Windows the wire form is
//! the name of a temp file.
//!
//! The backing's platform is one module, chosen once below: what the memory is,
//! how it travels, and what keeps it from outliving its last mapping.

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
compile_error!("the audio slab is supported on Linux, macOS and Windows only");
#[cfg(target_os = "linux")]
#[path = "mapping/linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "mapping/macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "mapping/windows.rs"]
mod platform;

mod blob;

use crate::header::{SLAB_HEADER_BYTES, SlabHeader};
use crate::{SampleRangeError, SlabError};
pub use blob::{Blob, BlobWire, Lease, Received};
use memmap2::{MmapOptions, MmapRaw};
pub use platform::{Connection, SlabWire};
use std::fs::File;
use std::sync::Arc;
use tutti_rt::{SampleWord, load_samples, store_samples};

/// A mapped slab: a [`SlabHeader`] at offset 0, then the data region.
///
/// Shared (in an `Arc`) by everything that reads the slab; the one writer is
/// the [`MappingWriter`] it was made with.
#[derive(Debug)]
pub struct SharedMapping {
    /// The mapping, page-aligned and at least [`SLAB_HEADER_BYTES`] long;
    /// unmapped on drop.
    map: MmapRaw,
    /// What the platform keeps open beside the mapping.
    _backing: platform::Backing,
}

/// The one writer of a [`SharedMapping`]'s data region in this process.
///
/// Made only with its mapping ([`create`](Self::create), [`open`](Self::open)),
/// and not `Clone`:
///
/// ```compile_fail
/// fn second(w: &tutti_plugin_ipc_ffi::MappingWriter) -> tutti_plugin_ipc_ffi::MappingWriter {
///     w.clone()
/// }
/// ```
#[derive(Debug)]
pub struct MappingWriter {
    mapping: Arc<SharedMapping>,
}

/// What a peer needs to open a slab made by [`MappingWriter::create`]: handed
/// out by `create`, sent to the peer ([`send`](Self::send), with its
/// [`wire`](Self::wire) in the frame) and taken by [`MappingWriter::open`].
///
/// Opaque: its contents are private to this module, so nothing outside can
/// read or construct one. On unix it is the memory's descriptor, which only a
/// received one or a made one can be; it does not serialize, so it cannot be
/// written into a frame in place of a send.
#[derive(Debug)]
pub struct SlabHandle(platform::Slab);

impl SlabHandle {
    /// What goes in the frame that announces this slab.
    #[must_use]
    pub fn wire(&self) -> SlabWire {
        platform::wire(&self.0)
    }

    /// Sends the slab to the peer over `conn`, immediately after the frame
    /// that carries its [`wire`](Self::wire) has been written.
    ///
    /// # Errors
    ///
    /// The OS error of the send, a send timeout included: the connection is
    /// then mid-message and cannot go on.
    pub fn send(&self, conn: Connection<'_>) -> std::io::Result<()> {
        platform::send(conn, &self.0)
    }

    /// Takes the slab the frame carrying `wire` announced, over `conn`, right
    /// after that frame was read.
    ///
    /// # Errors
    ///
    /// [`SlabError::NoDescriptor`], [`SlabError::ExtraDescriptors`] or
    /// [`SlabError::Transfer`] if what arrived is not exactly one descriptor.
    pub fn receive(conn: Connection<'_>, wire: SlabWire) -> Result<Self, SlabError> {
        platform::receive(conn, wire).map(Self)
    }
}

impl MappingWriter {
    /// Creates a slab `size` bytes long, maps it and stamps its header, before
    /// any peer holds its [`SlabHandle`], which is returned beside the writer.
    ///
    /// On Linux the memory is a sealed `memfd`: it has no name and neither end
    /// can shrink or grow it. On macOS it is a POSIX shared memory object,
    /// unlinked as soon as it is sized, and sealed by nothing. On Windows it is
    /// a file in the temp directory, created exclusively and opened
    /// delete-on-close; the creator keeps that handle, so it is deleted when
    /// the last handle and view of it close.
    ///
    /// # Errors
    ///
    /// [`SlabError::Name`] if the random source fails, and
    /// [`SlabError::File`] if the memory cannot be created, sized, sealed or
    /// mapped.
    ///
    /// # Panics
    ///
    /// If `size` is smaller than [`SLAB_HEADER_BYTES`]: the caller sizes the
    /// slab from a layout that always includes the header.
    pub fn create(size: usize) -> Result<(Self, SlabHandle), SlabError> {
        let (file, backing, slab) = platform::create(size)?;
        let writer = Self::map(file, backing, size)?;
        // Stamp before anyone can open it: the peer gets the handle only
        // after this returns, and `initialize` releases the magic last so an
        // opener that sees the magic sees a fully written header.
        writer.mapping.header().initialize();
        Ok((writer, SlabHandle(slab)))
    }

    /// Opens the peer's slab that `handle` is, checking that it is exactly
    /// `size` bytes (at least, on macOS and Windows), sealed against resizing
    /// where the platform has seals, and a tutti slab of this build's header.
    ///
    /// # Errors
    ///
    /// [`SlabError::File`] if it cannot be mapped, [`SlabError::NotSealed`] if
    /// the memory is not a memfd sealed as `create` seals it (Linux),
    /// [`SlabError::Short`] or [`SlabError::Long`] if its length is not
    /// `size`, and [`SlabError::BadMagic`], [`SlabError::BadVersion`] or
    /// [`SlabError::BadSlots`] if it is not a tutti slab of this header version
    /// and ring depth.
    ///
    /// # Panics
    ///
    /// As for [`create`](Self::create).
    pub fn open(handle: &SlabHandle, size: usize) -> Result<Self, SlabError> {
        let (file, backing) = platform::open(&handle.0)?;
        platform::verify(&file, size)?;
        let actual = file
            .metadata()
            .map_err(|source| SlabError::File {
                op: "read the size of",
                source,
            })?
            .len();
        // Length first: `header()` asserts on a short mapping, and an assert is
        // the wrong failure mode for "the peer created a slab of another shape".
        if actual < size as u64 {
            return Err(SlabError::Short {
                actual,
                expected: size,
            });
        }
        let writer = Self::map(file, backing, size)?;
        writer.mapping.header().validate()?;
        Ok(writer)
    }

    fn map(file: File, backing: platform::Backing, size: usize) -> Result<Self, SlabError> {
        // The memory is sized once, in `create`, before any peer holds it. On
        // Linux a received descriptor is checked sealed against shrinking
        // before it is mapped (`verify`), so no process can fault this mapping
        // by truncating the memory. Where the platform has no seals, shrinking
        // is a fault of the peer holding the descriptor, as is scribbling on it
        // (the module's argument).
        // Exactly the layout's `size`, not the object's length: where the platform
        // rounds an object up (macOS, to a page) the mapping still ends where the
        // layout does.
        let map = MmapOptions::new()
            .len(size)
            .map_raw(&file)
            .map_err(|source| SlabError::File { op: "map", source })?;
        Ok(Self {
            mapping: Arc::new(SharedMapping::new(map, backing)),
        })
    }

    /// The mapping, for the readers that do not write.
    #[must_use]
    pub fn mapping(&self) -> &Arc<SharedMapping> {
        &self.mapping
    }

    /// Copies `src` into the mapping from byte `offset`, one sample at a time.
    ///
    /// # Errors
    ///
    /// [`SampleRangeError`] if the range is off the sample grid, reaches into the
    /// header or ends past the mapping; nothing is written.
    #[inline]
    pub fn write<T: SampleWord>(
        &mut self,
        offset: usize,
        src: &[T],
    ) -> Result<(), SampleRangeError> {
        store_samples(self.mapping.cells::<T>(offset, src.len())?, src);
        Ok(())
    }
}

impl SharedMapping {
    /// Takes ownership of `map` and of what the platform keeps beside it.
    ///
    /// # Panics
    ///
    /// If the mapping is smaller than the header.
    fn new(map: MmapRaw, backing: platform::Backing) -> Self {
        assert!(
            map.len() >= SLAB_HEADER_BYTES,
            "slab mapping is smaller than its own header"
        );
        Self {
            map,
            _backing: backing,
        }
    }

    /// The header at offset 0 of the mapping.
    ///
    /// A shared reference even though callers mutate through it: every field is
    /// an atomic. `write` refuses an offset inside the header, so no copy
    /// ever stores through these bytes while this reference lives.
    #[inline]
    #[must_use]
    pub fn header(&self) -> &SlabHeader {
        #[allow(
            clippy::cast_ptr_alignment,
            reason = "page-aligned mmap base; the alignment argument is below"
        )]
        let header = self.map.as_ptr().cast::<SlabHeader>();
        // SAFETY:
        // - *Alignment*: the header sits at offset 0 of a page-aligned mmap base,
        //   which exceeds `SlabHeader`'s alignment (`CachePadded`, so <= 128).
        // - *Size*: `new` asserts the mapping holds at least the header.
        // - *Validity*: `repr(C)` holding only atomic integers, with no invalid
        //   bit patterns and no niches, so any bytes of the right length are a
        //   valid instance, including a fresh mapping's zeros. `validate`
        //   decides whether the contents are *meaningful*; this cast only needs
        //   them well-formed.
        // - *Aliasing*: the header's bytes are only ever stored through its
        //   atomics (here or in the peer); `write` refuses them.
        // - *Lifetime*: tied to `&self`, and the mapping lives as long as `self`.
        unsafe { &*header }
    }

    /// Copies `dst.len()` samples out of the mapping from byte `offset`.
    ///
    /// The samples may be mid-rewrite by the peer: a caller decides whether they
    /// are a published block by the slot's sequence, before and after.
    ///
    /// # Errors
    ///
    /// As for [`MappingWriter::write`]; `dst` is left as it was.
    #[inline]
    pub fn read<T: SampleWord>(
        &self,
        offset: usize,
        dst: &mut [T],
    ) -> Result<(), SampleRangeError> {
        load_samples(self.cells::<T>(offset, dst.len())?, dst);
        Ok(())
    }

    /// `len` sample cells of the data region from byte `offset`.
    fn cells<T: SampleWord>(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<&[T::Word], SampleRangeError> {
        const {
            assert!(
                size_of::<T::Word>() == size_of::<T>() && align_of::<T::Word>() == size_of::<T>()
            );
        }
        if !offset.is_multiple_of(size_of::<T>()) {
            return Err(SampleRangeError::Misaligned);
        }
        len.checked_mul(size_of::<T>())
            .and_then(|bytes| offset.checked_add(bytes))
            .filter(|end| offset >= SLAB_HEADER_BYTES && *end <= self.map.len())
            .ok_or(SampleRangeError::OutsideData)?;
        #[allow(
            clippy::cast_ptr_alignment,
            reason = "page-aligned mmap base plus an offset that is a multiple of the sample size, which is the word's alignment (the const above)"
        )]
        let cells = self.map.as_ptr().wrapping_add(offset).cast::<T::Word>();
        // SAFETY:
        // - *Alignment*: the base is page-aligned and `offset` is a multiple of
        //   the word's alignment.
        // - *Bounds*: `offset..end` lies inside the mapping, past the header.
        // - *Validity*: the word has the sample's size and any bit pattern is a
        //   valid atomic integer.
        // - *Aliasing*: every access to these bytes, here and in the peer, is an
        //   atomic access to a whole sample at this size; the header's bytes
        //   (typed atomics of their own) are outside the range; the only
        //   references to them are shared references to atomics.
        // - *Lifetime*: the mapping lives as long as `self`.
        Ok(unsafe { std::slice::from_raw_parts(cells, len) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: usize = 16;

    /// The data region's samples as one run of `T`, from the first sample.
    fn samples<T: SampleWord>(len: usize, f: impl Fn(usize) -> T) -> Vec<T> {
        (0..len).map(f).collect()
    }

    /// A write then a read returns the samples at every sample-aligned start and
    /// every length, ending exactly at the mapping's end for the longest.
    fn round_trips_at_every_start_and_length<T: SampleWord>() {
        let size = SLAB_HEADER_BYTES + GRID * size_of::<T>();
        let (mut w, _handle) = MappingWriter::create(size).unwrap();
        for start in 0..GRID {
            for len in 0..=GRID - start {
                let offset = SLAB_HEADER_BYTES + start * size_of::<T>();
                let src = samples(len, |i| T::from_f32((i * 7 + start + 1) as f32));
                w.write(offset, &src).unwrap();
                let mut back = vec![T::default(); len];
                w.mapping().read(offset, &mut back).unwrap();
                assert_eq!(back, src, "start {start} len {len}");
                w.write(offset, &vec![T::default(); len]).unwrap();
            }
        }
    }

    #[test]
    fn an_f32_copy_round_trips_at_every_sample_start_and_length() {
        round_trips_at_every_start_and_length::<f32>();
    }

    #[test]
    fn an_f64_copy_round_trips_at_every_sample_start_and_length() {
        round_trips_at_every_start_and_length::<f64>();
    }

    /// A copy writes only its own samples: the neighbours at every start stay.
    fn leaves_its_neighbours_alone<T: SampleWord>() {
        let size = SLAB_HEADER_BYTES + GRID * size_of::<T>();
        let (mut w, _handle) = MappingWriter::create(size).unwrap();
        let (outer, inner) = (T::from_f32(2.0), T::from_f32(3.0));
        for start in 1..GRID - 4 {
            w.write(SLAB_HEADER_BYTES, &[outer; GRID]).unwrap();
            w.write(SLAB_HEADER_BYTES + start * size_of::<T>(), &[inner; 4])
                .unwrap();
            let mut all = [T::default(); GRID];
            w.mapping().read(SLAB_HEADER_BYTES, &mut all).unwrap();
            for (i, v) in all.iter().enumerate() {
                let want = if (start..start + 4).contains(&i) {
                    inner
                } else {
                    outer
                };
                assert_eq!(*v, want, "start {start} sample {i}");
            }
        }
    }

    #[test]
    fn an_f32_copy_leaves_its_neighbours_alone() {
        leaves_its_neighbours_alone::<f32>();
    }

    #[test]
    fn an_f64_copy_leaves_its_neighbours_alone() {
        leaves_its_neighbours_alone::<f64>();
    }

    /// An offset off the sample grid is refused, by a read and by a write, and
    /// nothing is copied.
    fn refuses_an_offset_off_the_sample_grid<T: SampleWord>() {
        let size = SLAB_HEADER_BYTES + GRID * size_of::<T>();
        let (mut w, _handle) = MappingWriter::create(size).unwrap();
        let offset = SLAB_HEADER_BYTES + 1;
        assert_eq!(
            w.write(offset, &[T::from_f32(1.0)]),
            Err(SampleRangeError::Misaligned)
        );
        let mut back = [T::from_f32(9.0)];
        assert_eq!(
            w.mapping().read(offset, &mut back),
            Err(SampleRangeError::Misaligned)
        );
        assert_eq!(back, [T::from_f32(9.0)]);
    }

    #[test]
    fn an_f32_offset_off_the_sample_grid_is_refused() {
        refuses_an_offset_off_the_sample_grid::<f32>();
    }

    #[test]
    fn an_f64_offset_off_the_sample_grid_is_refused() {
        refuses_an_offset_off_the_sample_grid::<f64>();
    }

    /// A range reaching into the header, past the mapping's end, or overflowing
    /// is refused, so the header is only ever stored through its atomics.
    fn refuses_a_range_outside_the_data_region<T: SampleWord>() {
        let size = SLAB_HEADER_BYTES + GRID * size_of::<T>();
        let (mut w, _handle) = MappingWriter::create(size).unwrap();
        let one = [T::from_f32(1.0)];
        let outside = Err(SampleRangeError::OutsideData);
        assert_eq!(w.write(0, &one), outside);
        assert_eq!(w.write(SLAB_HEADER_BYTES - size_of::<T>(), &one), outside);
        assert_eq!(w.write(size - size_of::<T>(), &[one[0]; 2]), outside);
        assert_eq!(w.write(size, &one), outside);
        assert_eq!(w.write(usize::MAX - (size_of::<T>() - 1), &one), outside);
        let mut back = [T::default(); 1];
        assert_eq!(
            w.mapping()
                .read(SLAB_HEADER_BYTES - size_of::<T>(), &mut back),
            outside
        );
        assert_eq!(w.mapping().read(size, &mut back), outside);
        assert_eq!(
            w.write(size - size_of::<T>(), &one),
            Ok(()),
            "the last sample is data"
        );
    }

    #[test]
    fn an_f32_range_outside_the_data_region_is_refused() {
        refuses_a_range_outside_the_data_region::<f32>();
    }

    #[test]
    fn an_f64_range_outside_the_data_region_is_refused() {
        refuses_a_range_outside_the_data_region::<f64>();
    }

    /// An opener reads back what the creator wrote, and refuses a slab shorter
    /// than the size it asked for.
    #[test]
    fn open_sees_the_creators_samples_and_refuses_a_short_slab() {
        let size = SLAB_HEADER_BYTES + 16;
        let (mut w, handle) = MappingWriter::create(size).unwrap();
        w.write(SLAB_HEADER_BYTES, &[7.0f32; 4]).unwrap();
        let peer = MappingWriter::open(&handle, size).unwrap();
        let mut back = [0.0f32; 4];
        peer.mapping().read(SLAB_HEADER_BYTES, &mut back).unwrap();
        assert_eq!(back, [7.0; 4]);
        // More than the slab holds by far: past a page the platform may round it up to.
        let err = MappingWriter::open(&handle, size + (1 << 20)).expect_err("a short slab");
        assert!(matches!(err, SlabError::Short { .. }), "got {err}");
    }

    /// Two slabs made by one process are two memories: a created slab never
    /// meets another's samples.
    #[test]
    fn two_creates_make_two_slabs() {
        let size = SLAB_HEADER_BYTES + 16;
        let (mut a, _ha) = MappingWriter::create(size).unwrap();
        let (_b, hb) = MappingWriter::create(size).unwrap();
        a.write(SLAB_HEADER_BYTES, &[1.0f32; 4]).unwrap();
        let peer = MappingWriter::open(&hb, size).unwrap();
        let mut back = [9.0f32; 4];
        peer.mapping().read(SLAB_HEADER_BYTES, &mut back).unwrap();
        assert_eq!(back, [0.0; 4], "the second slab holds the first's samples");
    }
}
