//! The sample types that a session can have.

use std::any::Any;

use tutti_buffers::AtomicSample;
use tutti_nodes_clip::ClipFloat;

// One trait for a reader to see. With `export` it also asks for what an export needs, which a
// feature can add because nothing outside this crate implements it.
macro_rules! session_sample {
    ($($also_needed:path),*) => {
        /// The type of the samples of a [`Session`](crate::Session): `f32` or `f64`.
        ///
        /// A function that is generic over it needs no other bound:
        ///
        /// ```
        /// use tutti_session::{Session, SessionSample};
        /// use tutti_session::tutti_graph::Samples;
        ///
        /// fn render_silence<F: SessionSample>() -> Result<(), Box<dyn std::error::Error>> {
        ///     let (_session, mut offline) =
        ///         Session::builder().sample_type::<F>().offline::<u32>()?;
        ///     offline.render(Samples::new(64), |block| assert_eq!(block.channels().count(), 2));
        ///     Ok(())
        /// }
        /// render_silence::<f32>()?;
        /// render_silence::<f64>()?;
        /// # Ok::<(), Box<dyn std::error::Error>>(())
        /// ```
        ///
        /// Several of the traits that it builds on have a method named `from_f32`, so a generic
        /// function says which one it means:
        ///
        /// ```
        /// use tutti_session::SessionSample;
        /// use tutti_session::tutti_graph::Float;
        ///
        /// fn half<F: SessionSample>() -> F {
        ///     <F as Float>::from_f32(0.5)
        /// }
        /// assert_eq!(half::<f64>(), 0.5);
        /// ```
        ///
        /// No other type can implement it.
        pub trait SessionSample:
            ClipFloat + AtomicSample $(+ $also_needed)* + Any + Send + Sync + sealed::Sealed
        {
        }
    };
}

#[cfg(feature = "export")]
session_sample!(tutti_export::RenderSample);
#[cfg(not(feature = "export"))]
session_sample!();

impl SessionSample for f32 {}
impl SessionSample for f64 {}

/// Returns the one of the two values that is for the sample type `F`: `for_f32` is for `f32`, and
/// `for_f64` for `f64`.
///
/// This is how the builder keeps something for both types until it knows which one it is for.
pub(crate) fn value_for_sample_type<'a, T: Any>(
    for_f32: &'a dyn Any,
    for_f64: &'a dyn Any,
) -> &'a T {
    for_f32
        .downcast_ref()
        .or_else(|| for_f64.downcast_ref())
        .expect("a session sample is f32 or f64")
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for f32 {}
    impl Sealed for f64 {}
}
