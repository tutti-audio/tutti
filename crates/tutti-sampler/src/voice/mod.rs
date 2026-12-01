//! Voice playback — the DSP units that turn a wave into audio, plus the shared
//! kernels they read through.
//!
//! - [`memory_source`] — in-memory playback ([`MemorySource`]).
//! - [`disk_voice`] — disk-streaming playback, fed by the streamer thread.
//! - `offline_read` — a forked disk voice's file, read on demand offline.
//! - [`types`] — the voice vocabulary: `Voice`, `VoiceSource`, `Playback`.
//! - [`slot`] — a voice plus its stretch vocoder, and the per-voice block read.
//! - [`command`] — the ECS → audio-thread protocol and its handle.
//! - [`pool`] — per-track multi-voice mixer over both tiers.
//! - [`node`] — one voice as a standalone graph node.
//! - [`interp`] — the interpolation kernel and the transport-placement gate.
//! - `build` — a [`Voice`] from a decoded wave ([`memory_voice`]), and the
//!   width a file's voice runs at ([`voice_width`]).

// A loop as the frames it plays: shared by every reader that indexes a file.
pub(crate) mod loop_span;
// The transport over one block, read from its `Env`: what a placed read
// places itself by.
pub(crate) mod clock;
// Shared zero-alloc interpolation kernel (one cubic Hermite for both units).
pub(crate) mod interp;
pub(crate) mod memory_source;
mod memory_wave;
// Disk streaming: the unit is fed by the streamer engine (`DiskStreamer`).
pub(crate) mod disk_voice;
// The first error an offline voice hit, for its fork's health probe.
mod fault;
// A live disk voice reads the streamer's ring by position here.
mod live_read;
// A forked disk voice reads its file here instead of the streamer's ring.
mod offline_read;
// The voice pool, one file per duty.
pub(crate) mod command;
mod home;
pub(crate) mod node;
mod node_config;
pub(crate) mod node_controls;
pub(crate) mod pool;
mod roster;
pub(crate) mod slot;
pub(crate) mod stretched;
mod table;
pub(crate) mod types;
// Tests only: they exercise the five modules above in combination and reach
// private state a sibling module could not see.
#[cfg(test)]
mod voice_pool;
// A voice from what a host has: a wave, a file's width.
mod build;
// Tests only: the block read is the same whatever the block length.
#[cfg(test)]
mod block_render;
// Tests only: a placed voice across a transport loop wrap.
#[cfg(test)]
mod wrap_fade;

/// A voice built from a decoded wave, and the width a file's voice runs at.
pub use build::{memory_voice, voice_width};
/// The pool's control-plane protocol and the handle that sends it. Documented
/// on `command`.
pub use command::{GainError, VoicePoolControls};
/// Disk-streaming playback: the reader, its source and its configuration.
///
/// See `disk_voice` for the full docs on each; they are re-exported flat so a
/// consumer writes `tutti_sampler::DiskVoice` rather than tracking which file a
/// type happens to live in.
pub use disk_voice::{DiskVoice, DiskVoiceControls};
/// The loop every tier takes, checked where it is made. Documented on `loop_span`.
pub use loop_span::{Loop, LoopError};
/// In-memory playback: the reader, its loop and window vocabulary, and its
/// configuration. Documented on `memory_source`.
pub use memory_source::{MemorySource, MemorySourceConfig, VoiceWindow};
pub use memory_wave::MemoryWave;
/// One voice as a standalone graph node. Documented on `node`.
pub use node::{DirectionKind, LoopingKind, SpeedKind, VoiceNode, VoiceNodeError, WindowKind};
/// The per-track multi-voice mixer. Documented on `pool`.
pub use node_config::{Free, Placed, Streamed, VoiceDrive, VoiceNodeConfig};
pub use node_controls::{FreeRunning, StreamHold, VoiceNodeControls};
pub use pool::{PoolDrops, VoicePool};
/// The voices a pool holds, as rows. Documented on `table`.
pub use table::{
    Row, TableError, VoiceCount, VoiceCountOutOfRange, VoicePoolConfig, VoiceTable, VoiceTableKind,
};
/// The voice vocabulary: what a voice is, which tier it reads from, and the
/// control intent recorded for it. Documented on `types`.
pub use types::{PlayDirection, Playback, SlotId, Voice, VoiceSource};
