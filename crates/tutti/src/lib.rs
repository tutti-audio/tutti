#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

/// Views of audio in memory: samples, channels and blocks.
#[doc(inline)]
pub use tutti_buffers as buffers;
/// The graph: nodes, wires, and the renderer that runs them on the audio thread.
#[doc(inline)]
pub use tutti_graph as graph;
/// The session: an app says what should sound, and the running graph follows.
#[doc(inline)]
pub use tutti_session as session;
/// The transport: play, stop, seek and loop on exact frames.
#[doc(inline)]
pub use tutti_timeline as timeline;
/// Quantities with a type of their own: hertz, decibels, beats, frames.
#[doc(inline)]
pub use tutti_units as units;
