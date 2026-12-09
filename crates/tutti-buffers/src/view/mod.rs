//! The borrowed views over sample slices, the edges that stream them and the
//! conversions between their formats and layouts.

pub(crate) mod bounds;
pub(crate) mod convert;
mod edge;
mod error;
mod input_output;
mod interleaved;
mod mono;
mod planes;
mod stereo;

pub use convert::{
    convert, convert_counting_clips, convert_mono, convert_planes, deinterleave, interleave,
};
pub use edge::{Pull, Sink, SinkFailed, Source, Stop};
pub use error::{BlockSide, BufferError};
pub use input_output::{BlockMut, InputOutput};
pub use interleaved::{Frames, FramesMut, Interleaved, InterleavedMut};
pub use mono::{Mono, MonoMut};
pub use planes::{PlaneIter, PlaneIterMut, Planes, PlanesMut};
pub use stereo::StereoPlanes;
