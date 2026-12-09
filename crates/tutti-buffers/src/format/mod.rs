//! The sample storage formats and the floats arithmetic runs in.

mod i24;
mod reads_as;
mod sample;

pub use i24::{I24, I24OutOfRange};
pub use reads_as::ReadsAs;
pub use sample::{ByWidth, Float, FloatWidth, NotAFloat, OverFloat, Sample, SampleFormat};
