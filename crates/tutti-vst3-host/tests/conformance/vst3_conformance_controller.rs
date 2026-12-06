//! VST3 host conformance: Controller-side surfaces (`IEditController` and its extensions rather than the audio path).
//!
//! The harness (HostCheck's C ABI, the plugin lock, discovery, `drive_block`) is
//! `support/conformance.rs`, which also carries the suite's overview.

#![cfg(feature = "conformance")]

use crate::conformance_support;

use tutti_fixtures::main_thread;
use tutti_vst3_host::PrefetchSupport;

use conformance_support::*;

// ── Controller-side surfaces ─────────────────────────────────────────────────
//
// The tests below drive `IEditController` and its extensions rather than the
// audio path. The twin's controller records the thread it was initialized on
// and aborts a main-thread call made from any other, so "the main thread" is
// whichever thread loaded the plugin, and doing load and every controller call
// on one thread, as a `#[test]` naturally does, satisfies it.

/// `IPrefetchableSupport` is read from the processor, and its answer reaches the
/// caller as the exact state the plugin reports.
///
/// The twin reports `kIsYetPrefetchable`; `audio-probe` implements nothing, so a
/// host that returned a constant fails on one of the two.
#[test]
fn prefetchable_support_is_queryable() {
    let main = main_thread();
    assert_eq!(
        require_twin().prefetchable_support(main),
        Some(PrefetchSupport::Yes),
        "the twin reports kIsYetPrefetchable"
    );
    assert_eq!(
        require_probe().prefetchable_support(main),
        None,
        "audio-probe does not implement IPrefetchableSupport"
    );
}

/// Plugin state must survive a `getState` → `setState` → `getState` round trip.
///
/// This is the persistence path: a project save/reload runs exactly this, against every plugin the suite can load.
#[test]
fn plugin_state_round_trips() {
    require_harness();
    let mut failures = Vec::new();
    let mut exercised = 0usize;

    for (name, path) in sample_plugins() {
        let mut inst = match Active::<f32>::load(&path, 48_000.0, 512) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("  {name}: skipped (load failed {e:?})");
                continue;
            }
        };

        let Ok(first) = inst.get_state() else {
            // A plugin with no state at all is legal; nothing to round-trip.
            continue;
        };
        if first.is_empty() {
            continue;
        }
        exercised += 1;

        if let Err(e) = inst.set_state(&first) {
            failures.push(format!("{name}: set_state rejected its own state: {e:?}"));
            continue;
        }
        match inst.get_state() {
            Ok(second) => {
                if first != second {
                    failures.push(format!(
                        "{name}: state changed across round trip ({} bytes -> {} bytes)",
                        first.len(),
                        second.len()
                    ));
                }
            }
            Err(e) => failures.push(format!("{name}: second getState failed: {e:?}")),
        }
    }

    // Asserted, not printed. Every bundle `build.rs` produces exposes
    // component state, so zero here does not mean "no plugin has state" — it
    // means no plugin loaded, and the `failures.is_empty()` check below would
    // then pass having round-tripped nothing.
    assert!(
        exercised > 0,
        "no sample plugin exposed state, so no round trip was performed — with \
         the in-repo corpus that means nothing loaded rather than that nothing \
         has state"
    );
    {
        eprintln!("state round-trip: {exercised} plugins exercised");
    }
    assert!(
        failures.is_empty(),
        "plugin state did not round-trip:\n{}",
        failures.join("\n")
    );
}
