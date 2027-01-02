//! The CLAP and VST 3 test plugin of `tutti-plugin`, built here because cargo builds no library of
//! a git dependency by its name. The plugin tests of `tutti-session` load it:
//! `cargo build -p tutti-session-test-plugin` first.
#![forbid(unsafe_code)]

// The entry points the library exports are the ones of this crate.
#[cfg(not(target_family = "wasm"))]
pub use tutti_shared_plugin::*;
