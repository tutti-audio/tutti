//! The slab's shared memory: the file, the mapping, and the only copies in and
//! out of it.
//!
//! The mapping is a [`memmap2::MmapRaw`] and is reached only through
//! [`SharedMapping::header`] (a shared reference to the atomics at offset 0) and
//! the [`SampleRegion`] and [`SampleWriter`] the mapping hands out.
//!
//! # Soundness: the same cell, at the same size, on both sides
//!
//! Memory the peer writes while this side reads is accessed only through atomics,
//! and every byte is touched at one size by both processes. While the peer runs
//! it touches two kinds of mapping region, and they are disjoint:
//!
//! - *The header*, through typed atomics each at a fixed size: the
//!   [`tutti_rt::BlockSeq`] sequences and the [`tutti_rt::OneShot`] setup word are
//!   `u64`, the version and the slot count `u32`.
//! - *The sample regions*, through [`tutti_rt::RingFloat`] cells: an `f32` sample
//!   is an `AtomicU32` and an `f64` sample an `AtomicU64`, loaded and stored
//!   `Relaxed`. Each sample is accessed whole and at its own size by both
//!   processes, so a copy that overlaps the peer's is no data race and each
//!   sample read is a value one side stored; the sequence word of the slot
//!   decides whether what was copied is one block.
//!
//! A sample region is checked once, when it is made ([`SharedMapping::region`]):
//! its start is on the sample grid and inside the data region (past the header)
//! and its end is inside the mapping. A copy then addresses it by sample index and
//! count. There is no byte-range entry into the sample region: two copies of
//! different lengths over the same bytes would be accesses of different sizes to
//! one location, which is undefined, and the type leaves that unwritable.
//!
//! The blob copies ([`Blob`]) are of memory no peer touches while they run.
//!
//! A mapping exists only together with its one [`MappingWriter`] (not `Clone`);
//! the writer turns into the one [`SampleWriter`] ([`MappingWriter::write_region`]),
//! whose `write` takes `&mut self`, so within this process every store into the
//! sample regions is ordered by the borrow checker. That, and the memory being made
//! here and never resized (sealed against it on Linux, a file in the temp
//! directory's ACL on Windows), is what lets every call in this module be safe.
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

use crate::SlabError;
use crate::header::{SLAB_HEADER_BYTES, SlabHeader};
pub use blob::{Blob, BlobWire, Lease, Received};
use memmap2::{MmapOptions, MmapRaw};
pub use platform::{Connection, SlabWire};
use std::fs::File;
use std::sync::Arc;
use tutti_rt::{RingFloat, load_samples, store_samples};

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

    /// Turns the writer into the one [`SampleWriter`] of `len` samples of `T`
    /// from byte `start`, checking the region once.
    ///
    /// # Errors
    ///
    /// As for [`SharedMapping::region`].
    pub fn write_region<T: RingFloat>(
        self,
        start: usize,
        len: usize,
    ) -> Result<SampleWriter, SlabError> {
        let region = Box::new(self.mapping.region::<T>(start, len)?);
        Ok(SampleWriter { region })
    }
}

/// The one writer of a sample region in this process, made by
/// [`MappingWriter::write_region`]: not `Clone`, and it stores through `&mut self`.
#[derive(Debug)]
pub struct SampleWriter {
    /// Boxed so the writer is one pointer: the slab's writer sits inline in a
    /// loaded plugin, whose refusal is returned by value.
    region: Box<SampleRegion>,
}

impl SampleWriter {
    /// Copies `src` into the region from sample `at`, one sample at a time.
    ///
    /// # Panics
    ///
    /// If `T` is not the sample type the region was made for, or `at` plus
    /// `src.len()` is past the region's end: the caller's layout bounds both.
    #[inline]
    pub fn write<T: RingFloat>(&mut self, at: usize, src: &[T]) {
        store_samples(&self.region.cells::<T>()[at..][..src.len()], src);
    }
}

/// A run of samples of one width inside a mapping's data region, checked when it
/// was made by [`SharedMapping::region`].
#[derive(Debug)]
pub struct SampleRegion {
    mapping: Arc<SharedMapping>,
    /// The byte offset of the first sample.
    first: usize,
    /// The number of samples.
    len: usize,
    /// The bytes of one sample: the width the region was checked at.
    sample_bytes: usize,
}

impl SampleRegion {
    /// Copies `dst.len()` samples out of the region from sample `at`.
    ///
    /// The samples may be mid-rewrite by the peer: a caller decides whether they
    /// are a published block by the slot's sequence, before and after.
    ///
    /// # Panics
    ///
    /// As for [`SampleWriter::write`].
    #[inline]
    pub fn read<T: RingFloat>(&self, at: usize, dst: &mut [T]) {
        load_samples(&self.cells::<T>()[at..][..dst.len()], dst);
    }

    /// The region's sample cells.
    fn cells<T: RingFloat>(&self) -> &[T::Atom] {
        const {
            assert!(
                size_of::<T::Atom>() == size_of::<T>() && align_of::<T::Atom>() == size_of::<T>()
            );
        }
        assert_eq!(
            size_of::<T>(),
            self.sample_bytes,
            "the sample type is not the region's width"
        );
        #[allow(
            clippy::cast_ptr_alignment,
            reason = "page-aligned mmap base plus a start that `region` checked is a multiple of the sample size, which is the word's alignment (the const above)"
        )]
        let cells = self
            .mapping
            .map
            .as_ptr()
            .wrapping_add(self.first)
            .cast::<T::Atom>();
        // SAFETY:
        // - *Alignment*: the base is page-aligned and `first` is a multiple of
        //   the word's alignment.
        // - *Bounds*: `region` checked that `first + len * sample_bytes` is inside
        //   the mapping and `first` is past the header.
        // - *Validity*: the word has the sample's size and any bit pattern is a
        //   valid atomic integer.
        // - *Aliasing*: every access to these bytes, here and in the peer, is an
        //   atomic access to a whole sample at this size; the header's bytes
        //   (typed atomics of their own) are outside the range; the only
        //   references to them are shared references to atomics.
        // - *Lifetime*: the region holds the mapping.
        unsafe { std::slice::from_raw_parts(cells, self.len) }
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
    /// an atomic. A sample region starts past the header, so no copy ever stores
    /// through these bytes while this reference lives.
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
        //   atomics (here or in the peer); no sample region contains them.
        // - *Lifetime*: tied to `&self`, and the mapping lives as long as `self`.
        unsafe { &*header }
    }

    /// The `len` samples of `T` from byte `start` of the mapping, checked once.
    ///
    /// # Errors
    ///
    /// [`SlabError::RegionOffGrid`] if `start` is not a multiple of the sample's
    /// size, and [`SlabError::RegionOutsideData`] if the region starts inside the
    /// header or ends past the mapping.
    pub fn region<T: RingFloat>(
        self: &Arc<Self>,
        start: usize,
        len: usize,
    ) -> Result<SampleRegion, SlabError> {
        let sample_bytes = size_of::<T>();
        if !start.is_multiple_of(sample_bytes) {
            return Err(SlabError::RegionOffGrid {
                start,
                sample_bytes,
            });
        }
        let mapping_len = self.map.len();
        len.checked_mul(sample_bytes)
            .and_then(|bytes| start.checked_add(bytes))
            .filter(|end| start >= SLAB_HEADER_BYTES && *end <= mapping_len)
            .ok_or(SlabError::RegionOutsideData {
                start,
                len,
                mapping_len,
            })?;
        Ok(SampleRegion {
            mapping: Arc::clone(self),
            first: start,
            len,
            sample_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: usize = 16;

    /// A slab of the header and `GRID` samples of `T`, its one writer over every
    /// sample, and a reader of the same region.
    fn rig<T: RingFloat>() -> (SampleWriter, SampleRegion, SlabHandle) {
        let size = SLAB_HEADER_BYTES + GRID * size_of::<T>();
        let (w, handle) = MappingWriter::create(size).unwrap();
        let reader = w.mapping().region::<T>(SLAB_HEADER_BYTES, GRID).unwrap();
        let writer = w.write_region::<T>(SLAB_HEADER_BYTES, GRID).unwrap();
        (writer, reader, handle)
    }

    /// A write then a read returns the samples bit for bit at every sample start
    /// and every length, ending exactly at the region's end for the longest.
    fn round_trips_at_every_start_and_length<T: RingFloat>(nan: T) {
        let (mut w, r, _handle) = rig::<T>();
        for start in 0..GRID {
            for len in 0..=GRID - start {
                let src: Vec<T> = (0..len)
                    .map(|i| match i % 3 {
                        0 => T::from_f32((i * 7 + start + 1) as f32),
                        1 => nan,
                        _ => -T::default(),
                    })
                    .collect();
                w.write(start, &src);
                let mut back = vec![T::default(); len];
                r.read(start, &mut back);
                for (a, b) in src.iter().zip(&back) {
                    assert_eq!(
                        a.to_f64().to_bits(),
                        b.to_f64().to_bits(),
                        "start {start} len {len}"
                    );
                }
                w.write(start, &vec![T::default(); len]);
            }
        }
    }

    #[test]
    fn an_f32_copy_round_trips_at_every_sample_start_and_length() {
        round_trips_at_every_start_and_length::<f32>(f32::from_bits(0x7fc0_1234));
    }

    #[test]
    fn an_f64_copy_round_trips_at_every_sample_start_and_length() {
        round_trips_at_every_start_and_length::<f64>(f64::from_bits(0x7ff8_0000_dead_beef));
    }

    /// A copy writes only its own samples: the neighbours at every start stay.
    fn leaves_its_neighbours_alone<T: RingFloat>() {
        let (mut w, r, _handle) = rig::<T>();
        let (outer, inner) = (T::from_f32(2.0), T::from_f32(3.0));
        for start in 1..GRID - 4 {
            w.write(0, &[outer; GRID]);
            w.write(start, &[inner; 4]);
            let mut all = [T::default(); GRID];
            r.read(0, &mut all);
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

    /// A region starting off the sample grid is refused when it is made.
    fn refuses_a_start_off_the_sample_grid<T: RingFloat>() {
        let size = SLAB_HEADER_BYTES + GRID * size_of::<T>();
        let (w, _handle) = MappingWriter::create(size).unwrap();
        let start = SLAB_HEADER_BYTES + 1;
        let off_grid = SlabError::RegionOffGrid {
            start,
            sample_bytes: size_of::<T>(),
        };
        let err = w.mapping().region::<T>(start, 1).expect_err("off the grid");
        assert_eq!(err.to_string(), off_grid.to_string());
        assert!(matches!(err, SlabError::RegionOffGrid { .. }), "got {err}");
        let err = w.write_region::<T>(start, 1).expect_err("off the grid");
        assert!(matches!(err, SlabError::RegionOffGrid { .. }), "got {err}");
    }

    #[test]
    fn an_f32_region_off_the_sample_grid_is_refused() {
        refuses_a_start_off_the_sample_grid::<f32>();
    }

    #[test]
    fn an_f64_region_off_the_sample_grid_is_refused() {
        refuses_a_start_off_the_sample_grid::<f64>();
    }

    /// A region starting in the header, ending past the mapping, or overflowing is
    /// refused when it is made, so the header is only ever stored through its
    /// atomics; the region ending exactly at the mapping's end is data.
    fn refuses_a_region_outside_the_data_region<T: RingFloat>() {
        let n = size_of::<T>();
        let size = SLAB_HEADER_BYTES + GRID * n;
        let (w, _handle) = MappingWriter::create(size).unwrap();
        let map = w.mapping();
        let outside = |start: usize, len: usize| {
            let err = map.region::<T>(start, len).expect_err("outside the data");
            assert!(
                matches!(err, SlabError::RegionOutsideData { .. }),
                "got {err}"
            );
        };
        outside(0, 1);
        outside(SLAB_HEADER_BYTES - n, 1);
        outside(SLAB_HEADER_BYTES, GRID + 1);
        outside(size, 1);
        outside(SLAB_HEADER_BYTES, usize::MAX);
        outside(usize::MAX - (n - 1), 1);
        assert!(map.region::<T>(SLAB_HEADER_BYTES, GRID).is_ok());
        assert!(
            map.region::<T>(size, 0).is_ok(),
            "an empty region at the end"
        );
    }

    #[test]
    fn an_f32_region_outside_the_data_region_is_refused() {
        refuses_a_region_outside_the_data_region::<f32>();
    }

    #[test]
    fn an_f64_region_outside_the_data_region_is_refused() {
        refuses_a_region_outside_the_data_region::<f64>();
    }

    /// An opener reads back what the creator wrote, and refuses a slab shorter
    /// than the size it asked for.
    #[test]
    fn open_sees_the_creators_samples_and_refuses_a_short_slab() {
        let size = SLAB_HEADER_BYTES + 16;
        let (w, handle) = MappingWriter::create(size).unwrap();
        let mut w = w.write_region::<f32>(SLAB_HEADER_BYTES, 4).unwrap();
        w.write(0, &[7.0f32; 4]);
        let peer = MappingWriter::open(&handle, size).unwrap();
        let mut back = [0.0f32; 4];
        peer.mapping()
            .region::<f32>(SLAB_HEADER_BYTES, 4)
            .unwrap()
            .read(0, &mut back);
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
        let (a, _ha) = MappingWriter::create(size).unwrap();
        let (_b, hb) = MappingWriter::create(size).unwrap();
        a.write_region::<f32>(SLAB_HEADER_BYTES, 4)
            .unwrap()
            .write(0, &[1.0f32; 4]);
        let peer = MappingWriter::open(&hb, size).unwrap();
        let mut back = [9.0f32; 4];
        peer.mapping()
            .region::<f32>(SLAB_HEADER_BYTES, 4)
            .unwrap()
            .read(0, &mut back);
        assert_eq!(back, [0.0; 4], "the second slab holds the first's samples");
    }
}
