#![doc = include_str!("../README.md")]
//! The unsafe half of the VST3 host. Every `unsafe` the host needs to talk to a
//! VST3 plugin lives here, behind safe handles over the [`vst3`] crate's COM
//! bindings; the host crate above it is
//! `#![forbid(unsafe_code)]` and holds the logic (the lifecycle, the shell, the
//! MIDI mapping, the edit ring).
//!
//! This crate names nothing of tutti's except the value and plumbing crates
//! `tutti-units`, `tutti-music`, `tutti-buffers`, `tutti-plugin-types`, `tutti-ump` and `tutti-rt`, and, on
//! Linux, `tutti-plugin-ipc-ffi` for the run loop's descriptors.
//!
//! ## What is here
//!
//! | | |
//! |---|---|
//! | `Module` | opens a library, runs its entry once per image, lists the factory's classes (`classes()`), creates a `Plugin` |
//! | `Plugin` | the **main-thread half** of an instance: component, processor, edit controller and its optional interfaces, the editor. Every `[UI-thread]` entry is a method; `Drop` runs the SDK's teardown order |
//! | `AudioSide` | the **audio-thread half**, taken once: `process` and `set_processing`, each under the instance's claim |
//! | `BusBuffers`, `BoundBuses`, `ProcessIo` | the per-bus `AudioBusBuffers` scratch, bound to one block's channel slices for exactly one `process` call; `SampleWidth` is the only width-specific type |
//! | `EventList`, `ParameterChangesImpl`, `OutputParameterChangesImpl` | `IEventList` and `IParameterChanges` (the host's input list, and the list a plugin fills), preallocated: nothing allocates on the audio thread, and staging past capacity is refused and counted |
//! | `Event`, `Payload`, `EventKind` | the SDK's event union as an enum: plain-data payloads wrap the SDK struct, pointer-carrying ones index the list's storage. MIDI translation is `tutti-vst3-host`'s |
//! | `ComponentHandler` | `IComponentHandler` (and 2, 3, bus activation, `IProgress`, `IUnitHandler`) onto an atomic set of request flags and a bounded notification queue |
//! | `Vst3Error` | `tresult` by name (`False`, `InvalidArgument`, `NotImplemented`, ...) |
//!
//! Not public: the `IBStream`, `IAttributeList`/`IMessage`, `IPlugFrame`,
//! `IHostApplication` and `IRunLoop` objects, which a `Plugin` builds for itself.
//! Every host callback runs under a panic guard (`cargo xtask check-guards`) and
//! answers an error code instead of unwinding into the plugin.
//!
//! ## How the thread rules are in the types
//!
//! A `[UI-thread]` entry is a method of `Plugin`, which is `Send` but not `Sync`;
//! `process` is a method of `AudioSide`, which names no main-thread entry.
//!
//! `Plugin::audio_side` hands the audio half out once, and only for a plugin that is
//! set up (`setup_processing`) and active (`set_active`). While it exists, the
//! plugin's state changes (`set_active`, `set_processing`, `setup_processing`,
//! `set_bus_arrangements`, `activate_bus`) answer `Vst3Error::Busy`, so the
//! transitions the SDK reserves for the non-processing states cannot run beside a
//! block. `process` refuses a block whose width is not the setup's
//! `symbolicSampleSize`, that is longer than its `maxSamplesPerBlock`, a bound
//! channel or the aux block, or whose buses are not the plugin's arrangement (read
//! when it was activated).
//!
//! The audio half reaches the processor only under the instance's claim, which owns
//! it and which the audio thread only ever `try_claim`s. The plugin's
//! `Drop` takes the claim's data first, so a later block answers `NotInitialized`
//! without waiting, and the plugin and its module are destroyed on the thread that
//! drops the `Plugin`, never on the audio thread that drops an `AudioSide`.
//!
//! A `BoundBuses` borrows both the scratch and the channel slices its pointers came
//! from, so a `process` call without a fresh binding cannot be written.
//!
//! ## What the embedder owes
//!
//! Nothing unsafe. `WindowHandle` (from `tutti-plugin-types`) is where "this is a
//! valid parent window" is claimed.
//!
//! ## Testing
//!
//! The unit tests sit beside the code (wrapper arithmetic, the host-implemented
//! objects through their raw vtables, the allocation-free gates). The host crate's
//! suites drive a real plugin, the in-repo `audio-probe`, through this crate.
//!
//! [`vst3`]: https://docs.rs/vst3
#![cfg_attr(docsrs, feature(doc_cfg))]
// Every `unsafe` block says why it is sound, and every `unsafe fn` what it
// asks of its caller.
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![warn(unsafe_op_in_unsafe_fn)]
// The `conformance` feature re-exports items the host crate does not use; without it they
// are `pub` and reach no one. The build with the feature on holds the lint for the crate.
#![cfg_attr(not(feature = "conformance"), allow(unreachable_pub))]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "a test starts the threads it races"
    )
)]

mod audio;
mod bus_buffers;
mod com;
#[cfg(feature = "conformance")]
mod conformance;
mod error;
mod guard;
mod module;
mod module_entry;
mod plugin;
mod sdk;
mod types;
mod view;

pub use audio::{AudioSide, FlushIo, ProcessIo};
pub use bus_buffers::{BoundBuses, BusBuffers};
#[cfg(feature = "conformance")]
#[doc(hidden)]
pub use com::RunLoopActivity;
#[cfg(feature = "conformance")]
#[doc(hidden)]
pub use com::SYSEX_OUT_ROOM;
pub use com::{
    Busy, ComponentHandler, EVENT_CAPACITY, EventList, MIN_POINT_ROOM, NOTE_EXPRESSION_ROOM,
    NOTIFICATION_CAPACITY, OutputParameterChangesImpl, OutputRead, PROGRESS_DESCRIPTION_CAPACITY,
    ParamStaging, ParameterChangesImpl, ParameterEditEvent, PluginNotification,
    ProgressDescription, ProgressEvent, ProgressKind, RestartFlags, Staged, Staging, UnitEvent,
};
#[cfg(feature = "conformance")]
#[doc(hidden)]
pub use conformance::{Observer, clear_observer, set_observer};
pub use error::Vst3Error;
pub use module::{ClassInfo, CreateError, FactoryFlags, FactoryInfo, LoadError, Module};
pub use plugin::{BusDirection, MediaType, MidiLearn, Plugin};
pub use sdk::{sdk_enum_i32, sdk_enum_u32};
pub use types::*;
pub use view::EditorError;
/// The view functions the host-conformance tests drive against a stub view.
#[cfg(feature = "conformance")]
#[doc(hidden)]
pub use view::{
    detach_view, platform_type_refused, send_key_down, send_key_up, send_wheel, set_view_focus,
};
// The VST3 ABI types the host calls take.
pub use vst3;

// Test-only global allocator for the allocation-free regression tests. Panics
// on any heap allocation inside `assert_no_alloc::assert_no_alloc(..)` scopes.
#[cfg(test)]
#[global_allocator]
static RT_NO_ALLOC_HARNESS: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;
