//! Offline generators the repo runs by hand. The `hrir` feature builds the SOFA
//! converter (`hrir-convert`) and the `winmidi2` feature the Windows MIDI Services
//! binding generator (`winmidi2-bindings`); neither feature pulls the other's
//! dependencies.

#[cfg(feature = "hrir")]
mod hrir;

#[cfg(feature = "hrir")]
pub use hrir::{SofaError, convert};
