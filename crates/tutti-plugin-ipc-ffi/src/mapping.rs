//! The slab's shared memory: the file, the mapping, and the only copies in and
//! out of it.
//!
//! The mapping is a [`memmap2::MmapRaw`] and is reached only through
//! [`SharedMapping::header`] (a shared reference to the atomics at offset 0) and
//! the [`SampleRegion`] and [`SampleWriter`] the mapping hands out.
//!
//! The mapping owns the sample width: [`MappingWriter::create`] and
//! [`open`](MappingWriter::open) take it, and every region is cut in it. A copy is
//! generic over the sample type and checks it against the mapping's width, once,
//! when its cells are taken ([`SampleRegion::cells`], [`SampleWriter::cells`]); the
//! copy itself is [`tutti_rt::load_samples`] or [`tutti_rt::store_samples`] over them.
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
//! count. There is no byte-range entry into the sample region, and no cell of
//! another width: every access to the data region is a whole cell of the
//! mapping's one width, so regions that overlap, and copies of different lengths
//! over the same cells, are accesses of one size to one location and are sound.
//! The mapping holds that width, and a copy of another sample type is refused
//! ([`SampleWidthMismatch`]).
//!
//! The blob copies ([`Blob`]) are of memory no peer touches while they run.
//!
//! A mapping exists only together with its one [`MappingWriter`] (not `Clone`);
//! the writer turns into the one [`SampleWriter`] ([`MappingWriter::write_region`]),
//! whose [`cells`](SampleWriter::cells) takes `&mut self`. The cells are atomics,
//! so no call here rests on that for memory safety: it names the side that stores
//! a direction's samples, which the slot's sequence protocol needs to be one. What
//! lets every call in this module be safe is the one width above, and the memory
//! being made here and never resized (sealed against it on Linux, a file in the
//! temp directory's ACL on Windows).
//!
//! The other side writes the other direction's region (disjoint offsets, decided
//! by `tutti-plugin-ipc`'s layout), and a reader of a region the peer writes
//! copies only between two loads of the slot's sequence that both name the block
//! it wants. A copy that overlapped the peer's rewrite of the slot is discarded,
//! never used.
//!
//! The samples are cells of raw `f32`/`f64` bits, not `tutti_buffers` views: a
//! channel here is a run of a region in shared memory with no layout of its own.
//! A region's byte start and sample count are the ABI the two processes agree on;
//! a copy addresses it by sample index.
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
use crate::{SampleWidthMismatch, SlabError};
pub use blob::{Blob, BlobWire, Lease, Received};
use memmap2::{MmapOptions, MmapRaw};
pub use platform::{Connection, SlabWire};
use std::fs::File;
use std::sync::Arc;
use tutti_buffers::FloatWidth;
use tutti_rt::RingFloat;

/// A mapped slab: a [`SlabHeader`] at offset 0, then the data region.
///
/// Shared (in an `Arc`) by everything that reads the slab; the one writer is
/// the [`MappingWriter`] it was made with.
#[derive(Debug)]
pub struct SharedMapping {
    /// The mapping, page-aligned and at least [`SLAB_HEADER_BYTES`] long;
    /// unmapped on drop.
    map: MmapRaw,
    /// The width of every sample cell in the data region, fixed when the
    /// mapping is created or opened.
    width: FloatWidth,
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
    /// Creates a slab `size` bytes long whose samples are of `width`, maps it and
    /// stamps its header, before any peer holds its [`SlabHandle`], which is
    /// returned beside the writer.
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
    pub fn create(size: usize, width: FloatWidth) -> Result<(Self, SlabHandle), SlabError> {
        let (file, backing, slab) = platform::create(size)?;
        let writer = Self::map(file, backing, size, width)?;
        // Stamp before anyone can open it: the peer gets the handle only
        // after this returns, and `initialize` releases the magic last so an
        // opener that sees the magic sees a fully written header.
        writer.mapping.header().initialize();
        Ok((writer, SlabHandle(slab)))
    }

    /// Opens the peer's slab that `handle` is, whose samples are of `width`,
    /// checking that it is exactly `size` bytes (at least, on macOS and Windows),
    /// sealed against resizing where the platform has seals, and a tutti slab of
    /// this build's header.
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
    pub fn open(handle: &SlabHandle, size: usize, width: FloatWidth) -> Result<Self, SlabError> {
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
        let writer = Self::map(file, backing, size, width)?;
        writer.mapping.header().validate()?;
        Ok(writer)
    }

    fn map(
        file: File,
        backing: platform::Backing,
        size: usize,
        width: FloatWidth,
    ) -> Result<Self, SlabError> {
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
            mapping: Arc::new(SharedMapping::new(map, backing, width)),
        })
    }

    /// The mapping, for the readers that do not write.
    #[must_use]
    pub fn mapping(&self) -> &Arc<SharedMapping> {
        &self.mapping
    }

    /// Turns the writer into the one [`SampleWriter`] of `len` samples from byte
    /// `start`, checking the region once.
    ///
    /// # Errors
    ///
    /// As for [`SharedMapping::region`].
    pub fn write_region(self, start: usize, len: usize) -> Result<SampleWriter, SlabError> {
        Ok(SampleWriter {
            region: Box::new(self.mapping.region(start, len)?),
        })
    }
}

/// The one writer of a sample region in this process, made by
/// [`MappingWriter::write_region`]: not `Clone`, and it stores through `&mut self`.
#[derive(Debug)]
pub struct SampleWriter {
    /// Boxed so the writer is one pointer: the slab's writer sits inline in a
    /// loaded plugin, whose refusal is returned by value, and the plugin crosses
    /// the large-error threshold with the region inline.
    region: Box<SampleRegion>,
}

impl SampleWriter {
    /// The region's cells to store through, if `T` is the mapping's sample type.
    ///
    /// # Errors
    ///
    /// [`SampleWidthMismatch`] if `T` is not the mapping's sample type.
    #[inline]
    pub fn cells<T: RingFloat>(&mut self) -> Result<&[T::Atom], SampleWidthMismatch> {
        self.region.cells::<T>()
    }
}

/// A run of samples inside a mapping's data region, in the mapping's width,
/// checked when it was made by [`SharedMapping::region`]. It holds the mapping.
#[derive(Debug)]
pub struct SampleRegion {
    mapping: Arc<SharedMapping>,
    /// The byte offset of the first sample.
    first: usize,
    /// The number of samples.
    len: usize,
}

impl SampleRegion {
    /// The region's cells to load through, if `T` is the mapping's sample type.
    /// The samples may be mid-rewrite by the peer: a caller decides whether they
    /// are a published block by the slot's sequence, before and after.
    ///
    /// # Errors
    ///
    /// [`SampleWidthMismatch`] if `T` is not the mapping's sample type.
    #[inline]
    pub fn cells<T: RingFloat>(&self) -> Result<&[T::Atom], SampleWidthMismatch> {
        const {
            assert!(
                size_of::<T::Atom>() == size_of::<T>() && align_of::<T::Atom>() == size_of::<T>()
            );
        }
        if T::WIDTH != self.mapping.width {
            return Err(SampleWidthMismatch {
                mapping: self.mapping.width,
                sample: T::WIDTH,
            });
        }
        // The cast is of a generic word, so the alignment lint does not apply:
        // the base is page-aligned and `first` a multiple of the word's size.
        let cells = self
            .mapping
            .map
            .as_ptr()
            .wrapping_add(self.first)
            .cast::<T::Atom>();
        // SAFETY:
        // - *Alignment*: the base is page-aligned and `first` is a multiple of
        //   the mapping's sample size, which `T` has (the width check).
        // - *Bounds*: `region` checked that `first + len` samples of the
        //   mapping's width are inside the mapping and `first` is past the header.
        // - *Validity*: the word has the sample's size and any bit pattern is a
        //   valid atomic integer.
        // - *Aliasing*: every access to these bytes, here and in the peer, is an
        //   atomic access to a whole sample at this size; the header's bytes
        //   (typed atomics of their own) are outside the range; the only
        //   references to them are shared references to atomics.
        // - *Lifetime*: the region holds the mapping.
        Ok(unsafe { std::slice::from_raw_parts(cells, self.len) })
    }
}

impl SharedMapping {
    /// Takes ownership of `map` and of what the platform keeps beside it.
    ///
    /// # Panics
    ///
    /// If the mapping is smaller than the header.
    fn new(map: MmapRaw, backing: platform::Backing, width: FloatWidth) -> Self {
        assert!(
            map.len() >= SLAB_HEADER_BYTES,
            "slab mapping is smaller than its own header"
        );
        Self {
            map,
            width,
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
        #[expect(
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

    /// The `len` samples, in the mapping's width, from byte `start`, checked once.
    ///
    /// # Errors
    ///
    /// [`SlabError::RegionOffGrid`] if `start` is not a multiple of the sample's
    /// size, and [`SlabError::RegionOutsideData`] if the region starts inside the
    /// header or ends past the mapping.
    pub fn region(self: &Arc<Self>, start: usize, len: usize) -> Result<SampleRegion, SlabError> {
        let sample_bytes = self.width.bytes();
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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_rt::{load_samples, store_samples};

    const GRID: usize = 16;

    fn put<T: RingFloat>(cells: &[T::Atom], at: usize, src: &[T]) {
        store_samples(&cells[at..][..src.len()], src);
    }

    fn get<T: RingFloat>(cells: &[T::Atom], at: usize, dst: &mut [T]) {
        load_samples(&cells[at..][..dst.len()], dst);
    }

    /// A slab of the header and `GRID` samples of `T`, its one writer over every
    /// sample, and a reader of the same region.
    fn rig<T: RingFloat>() -> (SampleWriter, SampleRegion, SlabHandle) {
        let size = SLAB_HEADER_BYTES + GRID * size_of::<T>();
        let (w, handle) = MappingWriter::create(size, T::WIDTH).unwrap();
        let reader = w.mapping().region(SLAB_HEADER_BYTES, GRID).unwrap();
        let writer = w.write_region(SLAB_HEADER_BYTES, GRID).unwrap();
        (writer, reader, handle)
    }

    /// A write then a read returns the samples bit for bit at every sample start
    /// and every length, ending exactly at the region's end for the longest.
    fn round_trips_at_every_start_and_length<T: RingFloat>(nan: T) {
        let (mut w, r, _handle) = rig::<T>();
        let (w, r) = (w.cells::<T>().unwrap(), r.cells::<T>().unwrap());
        for start in 0..GRID {
            for len in 0..=GRID - start {
                let src: Vec<T> = (0..len)
                    .map(|i| match i % 3 {
                        0 => T::from_f32((i * 7 + start + 1) as f32),
                        1 => nan,
                        _ => -T::default(),
                    })
                    .collect();
                put(w, start, &src);
                let mut back = vec![T::default(); len];
                get(r, start, &mut back);
                for (a, b) in src.iter().zip(&back) {
                    assert_eq!(
                        a.to_f64().to_bits(),
                        b.to_f64().to_bits(),
                        "start {start} len {len}"
                    );
                }
                put(w, start, &vec![T::default(); len]);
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
        let (w, r) = (w.cells::<T>().unwrap(), r.cells::<T>().unwrap());
        let (outer, inner) = (T::from_f32(2.0), T::from_f32(3.0));
        for start in 1..GRID - 4 {
            put(w, 0, &[outer; GRID]);
            put(w, start, &[inner; 4]);
            let mut all = [T::default(); GRID];
            get(r, 0, &mut all);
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

    /// A copy of the other sample type is refused on both sides, with the two
    /// widths, and the region keeps what it held.
    fn refuses_a_copy_of_another_width<T: RingFloat, U: RingFloat>() {
        let (mut w, r, _handle) = rig::<T>();
        put(w.cells::<T>().unwrap(), 0, &[T::from_f32(5.0); GRID]);
        let mismatch = SampleWidthMismatch {
            mapping: T::WIDTH,
            sample: U::WIDTH,
        };
        assert_eq!(r.cells::<U>().expect_err("read"), mismatch);
        assert_eq!(w.cells::<U>().expect_err("write"), mismatch);
        let mut back = [T::default(); GRID];
        get(r.cells::<T>().unwrap(), 0, &mut back);
        assert_eq!(back, [T::from_f32(5.0); GRID]);
    }

    #[test]
    fn an_f64_copy_of_an_f32_mapping_is_refused() {
        refuses_a_copy_of_another_width::<f32, f64>();
    }

    #[test]
    fn an_f32_copy_of_an_f64_mapping_is_refused() {
        refuses_a_copy_of_another_width::<f64, f32>();
    }

    /// A region starting off the sample grid is refused when it is made, with the
    /// start and the mapping's sample size.
    fn refuses_a_start_off_the_sample_grid<T: RingFloat>() {
        let size = SLAB_HEADER_BYTES + GRID * size_of::<T>();
        let (w, _handle) = MappingWriter::create(size, T::WIDTH).unwrap();
        let start = SLAB_HEADER_BYTES + 1;
        for err in [
            w.mapping().region(start, 1).expect_err("off the grid"),
            w.write_region(start, 1).expect_err("off the grid"),
        ] {
            let SlabError::RegionOffGrid {
                start: found,
                sample_bytes,
            } = err
            else {
                panic!("got {err}");
            };
            assert_eq!((found, sample_bytes), (start, size_of::<T>()));
        }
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
        let (w, _handle) = MappingWriter::create(size, T::WIDTH).unwrap();
        let map = w.mapping();
        let outside = |start: usize, len: usize| {
            let err = map.region(start, len).expect_err("outside the data");
            let SlabError::RegionOutsideData {
                start: found,
                len: found_len,
                mapping_len,
            } = err
            else {
                panic!("got {err}");
            };
            assert_eq!((found, found_len, mapping_len), (start, len, size));
        };
        outside(0, 1);
        outside(SLAB_HEADER_BYTES - n, 1);
        outside(SLAB_HEADER_BYTES, GRID + 1);
        outside(size, 1);
        outside(SLAB_HEADER_BYTES, usize::MAX);
        outside(usize::MAX - (n - 1), 1);
        assert!(map.region(SLAB_HEADER_BYTES, GRID).is_ok());
        assert!(map.region(size, 0).is_ok(), "an empty region at the end");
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
        let (w, handle) = MappingWriter::create(size, FloatWidth::F32).unwrap();
        let mut w = w.write_region(SLAB_HEADER_BYTES, 4).unwrap();
        store_samples(w.cells::<f32>().unwrap(), &[7.0f32; 4]);
        let peer = MappingWriter::open(&handle, size, FloatWidth::F32).unwrap();
        let mut back = [0.0f32; 4];
        load_samples(
            peer.mapping()
                .region(SLAB_HEADER_BYTES, 4)
                .unwrap()
                .cells::<f32>()
                .unwrap(),
            &mut back,
        );
        assert_eq!(back, [7.0; 4]);
        // More than the slab holds by far: past a page the platform may round it up to.
        let err = MappingWriter::open(&handle, size + (1 << 20), FloatWidth::F32)
            .expect_err("a short slab");
        assert!(matches!(err, SlabError::Short { .. }), "got {err}");
    }

    /// Two slabs made by one process are two memories: a created slab never
    /// meets another's samples.
    #[test]
    fn two_creates_make_two_slabs() {
        let size = SLAB_HEADER_BYTES + 16;
        let (a, _ha) = MappingWriter::create(size, FloatWidth::F32).unwrap();
        let (_b, hb) = MappingWriter::create(size, FloatWidth::F32).unwrap();
        store_samples(
            a.write_region(SLAB_HEADER_BYTES, 4)
                .unwrap()
                .cells::<f32>()
                .unwrap(),
            &[1.0f32; 4],
        );
        let peer = MappingWriter::open(&hb, size, FloatWidth::F32).unwrap();
        let mut back = [9.0f32; 4];
        load_samples(
            peer.mapping()
                .region(SLAB_HEADER_BYTES, 4)
                .unwrap()
                .cells::<f32>()
                .unwrap(),
            &mut back,
        );
        assert_eq!(back, [0.0; 4], "the second slab holds the first's samples");
    }
}
