//! Per-OS [`MidiEndpoints`](crate::MidiEndpoints) implementations, and the one place that picks one.
//!
//! # The platform choice is the `platform` module
//!
//! Every backend yields the same types, so which messages survive does not
//! depend on where you built. `build.rs` names the backend in the
//! `midi_backend` cfg, and the `cfg` below chooses one `platform` module from
//! it: each provides the same surface (`active` and
//! `open_virtual_endpoint`). Nothing else in the crate branches on the platform. Adding a
//! backend is one `platform` file and one line here.
//!
//! # The platforms, and why they differ
//!
//! - **macOS** — CoreMIDI, native UMP. `MIDIInputPortCreateWithProtocol` /
//!   `MIDISendEventList` carry UMP words end to end.
//! - **Linux** — ALSA seq-UMP (`snd_seq_ump_event_*`), needing alsa-lib ≥ 1.2.10.
//!   Chosen only when `build.rs` finds that version through `pkg-config`, so a
//!   distro with an older alsa-lib still *builds* — it reports no endpoints and
//!   says why, rather than failing to compile.
//! - **Windows** — Windows MIDI Services, native UMP (`midi_services`), by default; a
//!   PC without the service fails to open with a named error. The app that
//!   wants Windows before 25H2 builds with the `winmm` feature instead, which
//!   replaces it: Windows Multimedia (winmm), MIDI 1.0 bytes. winmm has no UMP
//!   in its API, so a port is listed as MIDI 1.0 and its bytes are carried as
//!   MIDI 1.0 UMP, as a legacy ALSA port is: `legacy_port` holds that logic (it
//!   runs on every platform, and its tests with it) and `winmm` the calls.
//! - **The web** — Web MIDI on `wasm32-unknown-unknown` (`web`): MIDI 1.0 bytes through the
//!   page's `MIDIAccess`, which a permission prompt grants, so its [`Start`](crate::Start) is
//!   the request. A port is listed as MIDI 1.0 and its bytes are carried as MIDI 1.0 UMP, as a
//!   winmm port's are (`legacy_port`'s byte translation and arrival stamps): `web_port` holds
//!   the logic and `web` the calls. The browser holds a timestamped `send`, so an output has no
//!   sender thread.
//! - **Everything else** — [`stub`]: it enumerates nothing and returns
//!   [`MidiHardwareError::Unsupported`](crate::MidiHardwareError::Unsupported).

#[cfg(midi_backend = "coremidi")]
mod coremidi;

// Present only when `build.rs` found alsa-lib >= 1.2.10. Below that floor the
// backend is `none`, with a `cargo:warning` explaining why: see `build.rs`.
#[cfg(midi_backend = "alsa")]
mod alsa;

#[cfg(midi_backend = "winmm")]
mod winmm;

#[cfg(midi_backend = "midi_services")]
mod midi_services;

// The browser calls of the Web MIDI backend (`wasm32-unknown-unknown`): the one module that
// names the JavaScript bindings.
#[cfg(midi_backend = "web")]
mod web;

// What a backend with a thread of its own to start shares (where its start stands,
// the futures waiting on it, the registered watches): always compiled so its tests
// run everywhere; only `coremidi` and `web` use it as a backend.
#[cfg_attr(
    not(midi_backend = "coremidi"),
    allow(
        dead_code,
        reason = "the backend with a start to wait for is not this platform's, so only the tests use it"
    )
)]
mod hub;

// What a backend over a MIDI 1.0 byte API decides, with no OS call in it:
// always compiled so its tests run everywhere; only `winmm` and `web` use it as a
// backend (`web` uses its byte translation and arrival stamps).
#[cfg_attr(
    not(midi_backend = "winmm"),
    allow(
        dead_code,
        reason = "the byte-port backend is not this platform's, so only the tests use it"
    )
)]
mod legacy_port;

// What the Web MIDI backend decides, with no browser call in it: always compiled so its
// tests run everywhere; only `web` uses it as a backend.
#[cfg_attr(
    not(midi_backend = "web"),
    allow(
        dead_code,
        reason = "the web backend is not this platform's, so only the tests use its logic"
    )
)]
mod web_port;

// Which way a byte port goes: always compiled, as `legacy_port` and `web_port` (which use it)
// are.
mod side;

// The digest the Windows and web backends name a device by: always compiled, as
// `legacy_port` and `web_port` (which use it) are.
mod fnv1a;

// The loop of a backend that sends one message at a time: always compiled so
// its tests run everywhere; only `alsa`, `coremidi` and `midi_services` use it.
#[cfg_attr(
    not(any(
        midi_backend = "alsa",
        midi_backend = "coremidi",
        midi_backend = "midi_services"
    )),
    allow(
        dead_code,
        reason = "the backend that sends message by message is not this platform's, so only the tests use it"
    )
)]
mod by_message;

// Always compiled so its tests run everywhere; only the `none` platform uses
// it as the backend.
#[cfg_attr(
    not(midi_backend = "none"),
    allow(
        dead_code,
        reason = "a native backend is active, so only the tests use the stub"
    )
)]
mod stub;

#[cfg(midi_backend = "coremidi")]
#[path = "platform/coremidi.rs"]
mod platform;

#[cfg(midi_backend = "alsa")]
#[path = "platform/alsa.rs"]
mod platform;

#[cfg(midi_backend = "winmm")]
#[path = "platform/winmm.rs"]
mod platform;

#[cfg(midi_backend = "midi_services")]
#[path = "platform/midi_services.rs"]
mod platform;

#[cfg(midi_backend = "web")]
#[path = "platform/web.rs"]
mod platform;

#[cfg(midi_backend = "none")]
#[path = "platform/none.rs"]
mod platform;

// The platform's surface: `active` and the virtual-endpoint constructor.
// Each returns a boxed trait object rather than an `impl Trait` so the return
// type does not change per platform: a caller stores it in one field.
pub(crate) use platform::*;
