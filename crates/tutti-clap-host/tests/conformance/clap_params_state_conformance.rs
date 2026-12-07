//! Host-conformance harness for **parameters and state** — `src/instance/params.rs`,
//! `src/instance/state.rs`, `src/host/streams.rs` and the `clap_host_params`
//! callbacks in `src/host/callbacks.rs`, driven by a real plugin across the real
//! CLAP FFI.
//!
//! Companion to `clap_conformance.rs` (buffer geometry + event delivery) and
//! `clap_threading_conformance.rs` (thread model + callbacks). What a real
//! plugin adds over `unit_tests.rs`'s primitive-level coverage is the wiring,
//! where the two big hazards live:
//!
//! - **index-vs-id.** CLAP params entry points take either a 0-based
//!   `param_index` (`get_info`) or an opaque `param_id` (`get_value`, `flush`,
//!   the event structs). The probe's ids are `101, 4242, 9` — non-contiguous,
//!   nonzero, and not in index order — so a confusion any `0..n` fixture would
//!   hide is a hard failure here.
//! - **stream fidelity.** The probe chunks its state I/O on purpose (7-byte
//!   writes, 5-byte reads), so a host that honours only the first `write` or
//!   restarts the read offset produces a payload the plugin rejects.
//!
//! Nothing here waits on a clock. The plugin's parameter table and capture are
//! process-globals, so every test holds [`PROBE_LOCK`] for its whole scenario
//! and resets the probe at the top.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, MutexGuard};
use tutti_rt::Mutex;

use crate::support;
use support::active::{Activate, Active, ActiveExt, drive_block};
use support::{ParamHole, main_thread};

use tutti_clap_host::types::StateContext;
use tutti_clap_host::{ClapLoaded, ClapProcessContext, LoadOptions, ParameterChanges};
use tutti_clap_test_plugin::params_state::{ProbeParam, probe_params};
use tutti_clap_test_plugin::{
    PARAM_CMD_REQUEST_FLUSH, PARAM_CMD_RESCAN_ALL, PARAM_CMD_RESCAN_VALUES, ParamStateCapture,
    ProcessCapture, STATE_MAGIC,
};
use tutti_plugin_types::fake::{at_frame, unit_value};
use tutti_plugin_types::{AutomationMode, Control, Driven, EditPasses, StateUse, Writes};
use tutti_plugin_types::{ParamEdit, ParamFlags, ParamSteps, Request, RescanScope};
use tutti_units::Normalized;
use tutti_units::ParamId;

/// CLAP event type constants, pinned here rather than imported: these are the
/// wire values the host puts on the FFI, so a failure names what the plugin
/// actually received.
const CLAP_EVENT_PARAM_VALUE: u16 = 5;
const CLAP_EVENT_PARAM_MOD: u16 = 6;
const CLAP_EVENT_PARAM_GESTURE_BEGIN: u16 = 7;
const CLAP_EVENT_PARAM_GESTURE_END: u16 = 8;

/// Kinds accepted by `tutti_test_plugin_queue_output`.
const OUT_GESTURE_BEGIN: u32 = 0;
const OUT_PARAM_VALUE: u32 = 1;
const OUT_GESTURE_END: u32 = 2;
const OUT_PARAM_MOD: u32 = 3;

/// The probe's capture, value table and command word are process-globals shared
/// by every test in this binary. Serialize whole scenarios — reset → drive →
/// read — so one test cannot observe another's writes.
static PROBE_LOCK: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// A held [`PROBE_LOCK`] plus a freshly-reset plugin. Acquiring one is the only
/// way to touch the probe globals, so the reset cannot race a concurrent test.
struct Probe {
    _lock: MutexGuard<'static, ()>,
}

impl Probe {
    /// Take the lock and clear the probe's capture, restoring every parameter to
    /// its declared default.
    fn acquire() -> Self {
        let lock = PROBE_LOCK.lock();
        param_reset();
        Probe { _lock: lock }
    }

    /// Load the reference plugin through the real host, without activating.
    ///
    /// CLAP's `params` and `state` extensions are usable on an inactive
    /// instance, and that is the state a host is in when it restores a saved
    /// project — so several tests here deliberately stay loaded-but-inactive.
    fn load(&self) -> ClapLoaded {
        let path = Path::new(tutti_fixtures::clap_probe());
        // Bare dylib: pass it as both bundle and library so the host dlopens it
        // directly, no `.clap` bundle structure needed.
        ClapLoaded::load(
            main_thread(),
            &tutti_fixtures::detached_work(),
            path,
            LoadOptions::new().library(path),
        )
        .expect("reference plugin should load")
    }

    /// Load + activate.
    fn activate(&self) -> Active<f32> {
        self.load()
            .activate_at::<f32>(48_000.0, 512)
            .map_err(|(_, e)| e)
            .expect("reference plugin should activate")
    }

    fn capture(&self) -> ParamStateCapture {
        read_param_capture()
    }

    /// Read a parameter's value straight out of the plugin, bypassing the host.
    ///
    /// What makes a set/load assertion non-vacuous: on its own
    /// `ClapLoaded::parameter` cannot distinguish "the host delivered the
    /// change" from "the host is echoing its own cache".
    fn peek(&self, id: u32) -> Option<f64> {
        peek_param(id)
    }

    fn queue_output(&self, kind: u32, param_id: u32, value: f64) {
        queue_output(kind, param_id, value);
    }

    fn command(&self, cmd: u32) {
        set_param_command(cmd);
    }
}

/// The probe parameter at `index`, for tests that assert against the fixture's
/// own table rather than a hand-copied second one.
fn param(index: usize) -> &'static ProbeParam {
    &probe_params()[index]
}

// --- exported C symbols, reached across the dlopen seam ---------------------
//
// Opening the same path a second time shares the already-loaded image, so these
// see (and drive) exactly the globals the host's calls touched.

fn read_param_capture() -> ParamStateCapture {
    type F = unsafe extern "C" fn(*mut ParamStateCapture) -> bool;
    let mut cap = ParamStateCapture::default();
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_param_capture\0")
            .expect("param capture symbol present");
        assert!(f(&mut cap), "param capture must succeed");
    }
    cap
}

fn param_reset() {
    type F = unsafe extern "C" fn();
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_param_reset\0")
            .expect("param reset symbol present");
        f();
    }
}

fn peek_param(id: u32) -> Option<f64> {
    type F = unsafe extern "C" fn(u32, *mut f64) -> bool;
    let mut v = 0.0f64;
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_param_peek\0")
            .expect("param peek symbol present");
        f(id, &mut v).then_some(v)
    }
}

fn queue_output(kind: u32, param_id: u32, value: f64) {
    type F = unsafe extern "C" fn(u32, u32, f64);
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_queue_output\0")
            .expect("queue output symbol present");
        f(kind, param_id, value);
    }
}

fn set_param_command(cmd: u32) {
    type F = unsafe extern "C" fn(u32) -> u32;
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_param_command\0")
            .expect("param command symbol present");
        f(cmd);
    }
}

/// The process-capture from `clap_conformance.rs`, for the tests here that need
/// to see what arrived on the `process` input event list.
fn read_process_capture() -> ProcessCapture {
    type F = unsafe extern "C" fn(*mut ProcessCapture) -> bool;
    let mut cap = ProcessCapture::default();
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_capture\0")
            .expect("capture symbol present");
        assert!(f(&mut cap), "plugin should have recorded a process() call");
    }
    cap
}

// ---------------------------------------------------------------------------
// Parameter enumeration
// ---------------------------------------------------------------------------

/// The host must report every parameter, in the plugin's *index* order, with
/// the plugin's own ids — not the indices it iterated with.
///
/// The point of the `101, 4242, 9` id table: a host returning `0, 1, 2`
/// (index-as-id) or `9, 101, 4242` (sorted) fails here.
/// Spec: clap.ext.params.count, clap.ext.params.get_info
#[test]
fn host_enumerates_parameters_with_plugin_ids_in_index_order() {
    let probe = Probe::acquire();
    let loaded = probe.load();

    assert_eq!(
        loaded.parameter_count(main_thread()),
        probe_params().len(),
        "host must report the plugin's parameter count"
    );

    let listed = loaded.parameter_list(main_thread());
    let got_ids: Vec<ParamId> = listed.iter().map(|p| p.id()).collect();
    let want_ids: Vec<ParamId> = probe_params().iter().map(|p| ParamId::new(p.id)).collect();
    assert_eq!(
        got_ids, want_ids,
        "host must hand back the plugin's own param ids, in the plugin's index \
         order — not indices, and not sorted"
    );
}

/// Every field of the CLAP `clap_param_info` the shared `ParameterInfo` models
/// must survive the projection with its exact value.
/// Spec: clap.ext.params.get_info
#[test]
fn host_projects_parameter_metadata_exactly() {
    let probe = Probe::acquire();
    let loaded = probe.load();
    let listed = loaded.parameter_list(main_thread());

    for (i, want) in probe_params().iter().enumerate() {
        let got = &listed[i];
        assert_eq!(got.id(), ParamId::new(want.id), "param {i} id");
        assert_eq!(
            got.name().as_bytes(),
            want.name,
            "param {} name must round-trip through the C buffer",
            want.id
        );
        assert_eq!(
            got.range().bounds(),
            Some((want.min, want.max)),
            "param {} bounds; CLAP declares a plain range, so this must not be \
             `None`",
            want.id
        );
        assert_eq!(
            got.range().default_value(),
            want.default,
            "param {} default",
            want.id
        );
        // CLAP has no unit string; the projection must leave it empty rather
        // than inventing one.
        assert!(got.unit().is_empty(), "param {} unit", want.id);
    }
}

/// A stepped parameter reports the number of positions in its range, not merely
/// "nonzero". Param 9 ("Mode") spans `0..22`, so it is a 23-way choice.
///
/// The exact count is asserted because `to_range` branches on it. The host used
/// to report `1` for every stepped parameter regardless of range, which rendered
/// "Mode" as a checkbox — and an earlier version of this test asserted only
/// `got > 0`, so it passed against that.
///
/// Note `ParamSteps` counts *positions*, so a span of `n` is `n + 1` of them; a
/// span of exactly 1 is a `Toggle`, which is the same two positions by another
/// name.
#[test]
fn host_derives_step_count_from_the_stepped_flag() {
    let probe = Probe::acquire();
    let loaded = probe.load();
    let listed = loaded.parameter_list(main_thread());

    // `CLAP_PARAM_IS_STEPPED` is bit 0.
    const STEPPED: u32 = 1 << 0;
    let mut multi_step_seen = false;
    for (i, want) in probe_params().iter().enumerate() {
        let stepped = want.flags & STEPPED != 0;
        let got = listed[i].steps();
        if stepped {
            let span = (want.max - want.min) as u32;
            assert_eq!(
                got.count(),
                Some(span + 1),
                "param {} spans {}..{} and is STEPPED, so it has {} positions; \
                 the host reported {got:?}",
                want.id,
                want.min,
                want.max,
                span + 1
            );
            multi_step_seen |= span > 1;
        } else {
            assert_eq!(
                got,
                ParamSteps::Continuous,
                "param {} is continuous but the host reported {got:?}",
                want.id
            );
        }
    }
    assert!(
        multi_step_seen,
        "no stepped parameter in the probe spans more than one step, so this \
         test cannot tell a real count from the old hardcoded 1"
    );
}

/// `CLAP_PARAM_IS_AUTOMATABLE` must reach `ParamFlags::AUTOMATABLE`.
/// Every probe param but `Manual` sets it, so a host that drops the bit fails
/// on all the others, and one that hardcodes `true` fails on `Manual`; a host that hardcodes `true` is caught by the `READ_ONLY`/`BYPASS`/`HIDDEN`
/// half, which no probe param sets.
///
/// Each assertion is `Some(_)`, not a bare bool: CLAP reports every capability
/// we model, so a `None` here would mean the projection dropped it from the
/// `known` mask and the flag became unreadable rather than merely wrong.
#[test]
fn host_projects_parameter_flags() {
    let probe = Probe::acquire();
    let loaded = probe.load();

    for p in loaded.parameter_list(main_thread()) {
        let declared = probe_params()
            .iter()
            .find(|d| d.id == p.id().get())
            .expect("a declared parameter")
            .flags
            & clap_sys::ext::params::CLAP_PARAM_IS_AUTOMATABLE
            != 0;
        assert_eq!(
            p.flag(ParamFlags::AUTOMATABLE),
            Some(declared),
            "param {} is AUTOMATABLE exactly as the plugin's info declares",
            p.id()
        );
        assert_eq!(
            p.flag(ParamFlags::READ_ONLY),
            Some(false),
            "param {} is not READONLY",
            p.id()
        );
        assert_eq!(
            p.flag(ParamFlags::BYPASS),
            Some(false),
            "param {} is not BYPASS",
            p.id()
        );
        assert_eq!(
            p.flag(ParamFlags::HIDDEN),
            Some(false),
            "param {} is not HIDDEN",
            p.id()
        );
        assert_eq!(
            p.flag(ParamFlags::WRAP),
            Some(false),
            "param {} is not PERIODIC",
            p.id()
        );
    }
}

// ---------------------------------------------------------------------------
// Value get / set
// ---------------------------------------------------------------------------

/// A fresh plugin reports each parameter's declared default, keyed by **id**.
///
/// The probe's `get_value` rejects an unknown id rather than clamping, so a
/// host passing an index gets `None` for 0 and 1 — and the *wrong parameter*
/// for 2, since id 9 sits at index 2.
/// Spec: clap.ext.params.get_value
#[test]
fn host_reads_parameter_values_by_id_not_index() {
    let probe = Probe::acquire();
    let loaded = probe.load();

    for want in probe_params() {
        assert_eq!(
            loaded.plain_value(main_thread(), want.id),
            Some(want.default),
            "host must read param id {} by its id",
            want.id
        );
    }

    // The indices are 0, 1, 2. None is a valid id, so every one must be
    // rejected — that is what makes the assertion above load-bearing.
    for index in 0..probe_params().len() as u32 {
        assert_eq!(
            loaded.plain_value(main_thread(), index),
            None,
            "index {index} is not a param id in this plugin; a host that reads \
             it as one is confusing index with id"
        );
    }
}

/// `parameter_range` answers with the plugin's own declared bounds, keyed by
/// **id**, and refuses an id the plugin never declared.
///
/// The loader's `PluginParams` impl converts normalized `0..=1` against this,
/// so a lookup that silently answered for the wrong parameter would rescale a
/// value against another parameter's bounds — a wrong value rather than a
/// missing one. `None` is what makes the caller pass the value through instead
/// of scaling it against a guess.
#[test]
fn parameter_range_is_keyed_by_id_and_refuses_unknown_ids() {
    let probe = Probe::acquire();
    let loaded = probe.load();

    for want in probe_params() {
        assert_eq!(
            loaded.parameter_range(main_thread(), ParamId::new(want.id)),
            Some((want.min, want.max)),
            "range for param id {} must be the plugin's declared bounds",
            want.id
        );
    }

    // Same trap as the read path: the indices are 0, 1, 2 and none is a valid
    // id, so answering for one would mean a host had confused the two.
    for index in 0..probe_params().len() as u32 {
        assert_eq!(
            loaded.parameter_range(main_thread(), ParamId::new(index)),
            None,
            "index {index} is not a param id in this plugin"
        );
    }
}

/// `set_parameter` on an inactive instance must reach the plugin's own value
/// table through `params.flush`, and the value must come back on the next read.
/// Spec: clap.ext.params.flush, clap.ext.params.get_value
#[test]
fn host_sets_parameter_through_flush_on_an_inactive_instance() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let p = param(0);
    let new_value = 777.5;
    assert_ne!(
        new_value, p.default,
        "the test value must actually change it"
    );

    loaded.set_plain_value(main_thread(), p.id, new_value);

    // Both oracles: the plugin's own table, and the host's read-back.
    assert_eq!(
        probe.peek(p.id),
        Some(new_value),
        "the change must land in the plugin's value table"
    );
    assert_eq!(
        loaded.plain_value(main_thread(), p.id),
        Some(new_value),
        "the host must read back what it set"
    );

    // And nothing else moved — a host that flushed the value onto every param,
    // or onto the one at that *index*, is caught here.
    for other in probe_params().iter().filter(|o| o.id != p.id) {
        assert_eq!(
            probe.peek(other.id),
            Some(other.default),
            "setting param {} must not disturb param {}",
            p.id,
            other.id
        );
    }
}

/// The `PARAM_VALUE` event the host synthesises for `set_parameter` must carry
/// the id it was asked for and the value verbatim.
///
/// `set_parameter` takes a *plain* value, so unlike the `ClapProcessContext::params`
/// path there is no range scaling to apply.
/// Spec: clap.ext.params.flush, clap.event.param_value
#[test]
fn set_parameter_emits_one_param_value_event_with_id_and_value_intact() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let p = param(1);

    loaded.set_plain_value(main_thread(), p.id, -3.25);

    let cap = probe.capture();
    assert_eq!(cap.flush_calls, 1, "set_parameter must flush exactly once");
    assert_eq!(cap.flush_event_count, 1, "one event, not zero and not two");
    let ev = cap.flush_events[0];
    assert_eq!(
        ev.event_type, CLAP_EVENT_PARAM_VALUE,
        "the event must be a PARAM_VALUE"
    );
    assert_eq!(ev.param_id, p.id, "the event must carry the requested id");
    assert_eq!(ev.value, -3.25, "a plain value must not be rescaled");
}

// ---------------------------------------------------------------------------
// Automation through `process`
// ---------------------------------------------------------------------------

/// Automation points routed through `ClapProcessContext::params` arrive as
/// `PARAM_VALUE` events, sorted by sample offset, carrying the plugin's id, and
/// **denormalized against that parameter's plain range**.
///
/// The host maps normalized `0..1` to `min + v·(max - min)`; param 101's range
/// is `100..1100`, so 0.25 → 350 and 0.75 → 850. A host forwarding the
/// normalized value verbatim delivers 0.25 to a parameter whose minimum is 100.
#[test]
fn host_denormalizes_automation_against_the_parameter_range() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let p = param(0);
    assert_eq!(
        (p.min, p.max),
        (100.0, 1100.0),
        "this test's arithmetic oracle is written for the declared range"
    );

    let mut params = ParameterChanges::reserved(1, 2);
    // Deliberately out of offset order, so the sort is exercised too.
    params.add_change(ParamId::new(p.id), at_frame(192), unit_value(0.75));
    params.add_change(ParamId::new(p.id), at_frame(64), unit_value(0.25));
    let ctx = ClapProcessContext {
        params: Some(&params),
        ..Default::default()
    };
    drive_block(&mut inst, 256, &ctx);

    let cap = read_process_capture();
    assert_eq!(
        cap.event_count, 2,
        "both automation points reach the plugin"
    );
    let got: Vec<(u32, u32, f64)> = cap.events[..2]
        .iter()
        .map(|e| (e.time, e.param_id, e.value))
        .collect();
    assert_eq!(
        got,
        vec![(64, p.id, 350.0), (192, p.id, 850.0)],
        "automation must arrive sorted by offset, with the plugin's id, \
         denormalized into the parameter's plain range"
    );
}

/// Denormalization is per-parameter: two params with different ranges,
/// automated in the same block at the same normalized value, must arrive at
/// *different* plain values. A host caching a single range cannot fake this.
#[test]
fn host_denormalizes_each_parameter_against_its_own_range() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let a = param(0); // 100 .. 1100
    let b = param(1); // -12 .. 12

    let mut params = ParameterChanges::reserved(2, 1);
    params.add_change(ParamId::new(a.id), at_frame(0), unit_value(0.5));
    params.add_change(ParamId::new(b.id), at_frame(0), unit_value(0.5));
    let ctx = ClapProcessContext {
        params: Some(&params),
        ..Default::default()
    };
    drive_block(&mut inst, 64, &ctx);

    let cap = read_process_capture();
    assert_eq!(cap.event_count, 2);
    let value_of = |id: u32| {
        cap.events[..2]
            .iter()
            .find(|e| e.param_id == id)
            .unwrap_or_else(|| panic!("no event for param {id}"))
            .value
    };
    // midpoint of 100..1100
    assert_eq!(value_of(a.id), 600.0, "param {} at 0.5", a.id);
    // midpoint of -12..12
    assert_eq!(value_of(b.id), 0.0, "param {} at 0.5", b.id);
}

/// `params.h`: a `CLAP_PARAM_IS_STEPPED` value is cast to an integer by the
/// plugin. Param 9 ("Mode") is stepped over `0..22`; every position `k`, sent as
/// the normalized `k / 22` the UI uses, must reach the plugin on the audio
/// thread as a value that casts to `k`. In `f32` (`13/22 * 22 = 12.999999`) and
/// in `f64` (`15/22 * 22`) some positions arrive as `k - epsilon` and the
/// plugin picks the previous entry.
#[test]
fn a_stepped_parameter_automated_at_each_position_reaches_that_position() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let mode = param(2);
    assert_eq!((mode.min, mode.max), (0.0, 22.0));

    for k in 0..=22u32 {
        param_reset();
        let mut params = ParameterChanges::reserved(1, 1);
        params.add_change(
            ParamId::new(mode.id),
            at_frame(0),
            unit_value(f64::from(k) / 22.0),
        );
        let ctx = ClapProcessContext {
            params: Some(&params),
            ..Default::default()
        };
        drive_block(&mut inst, 64, &ctx);
        let cap = read_process_capture();
        assert_eq!(cap.event_count, 1, "position {k}");
        assert_eq!(
            cap.events[0].value.trunc(),
            f64::from(k),
            "position {k} of 22 arrived as {}",
            cap.events[0].value
        );
    }
}

/// The control-thread path (`set_parameter`, a flushed `PARAM_VALUE`) steps the
/// same way: normalized `k / 22` for the stepped "Mode" reaches the plugin as a
/// value that casts to `k`.
#[test]
fn a_stepped_parameter_set_from_the_control_thread_reaches_that_position() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let mode = param(2);

    for k in 0..=22u32 {
        param_reset();
        let n = Normalized::new(f64::from(k) / 22.0).expect("on 0..=1");
        Writes::set_parameter(&mut loaded, main_thread(), ParamId::new(mode.id), n)
            .expect("a declared, writable parameter");
        let cap = probe.capture();
        assert_eq!(cap.flush_event_count, 1, "position {k}");
        assert_eq!(
            cap.flush_events[0].value.trunc(),
            f64::from(k),
            "position {k} of 22 arrived as {}",
            cap.flush_events[0].value
        );
    }
}

fn set_readonly_param(id: u32) {
    type F = unsafe extern "C" fn(u32);
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_set_readonly_param\0")
            .expect("readonly switch present");
        f(id);
    }
}

/// `params.h`: `CLAP_PARAM_IS_READONLY` is "the parameter can't be changed by
/// the host". A value the host's automation carries for such a parameter is not
/// sent; the other parameters of the same block still are.
#[test]
fn automation_is_not_written_to_a_read_only_parameter() {
    let probe = Probe::acquire();
    // After the load: with no handle open, the switch's own would be the last
    // and closing it would unload the image and reset the switch.
    let mut loaded = probe.load();
    set_readonly_param(param(0).id);
    // A plugin that changes a parameter's flags asks for an info rescan, which
    // the lifecycle serves.
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    let mut inst = loaded
        .activate_at::<f32>(48_000.0, 512)
        .map_err(|(_, e)| e)
        .expect("activates");
    let (ro, rw) = (param(0), param(1));

    let mut params = ParameterChanges::reserved(2, 1);
    params.add_change(ParamId::new(ro.id), at_frame(0), unit_value(0.5));
    params.add_change(ParamId::new(rw.id), at_frame(0), unit_value(0.5));
    let ctx = ClapProcessContext {
        params: Some(&params),
        ..Default::default()
    };
    drive_block(&mut inst, 64, &ctx);

    let cap = read_process_capture();
    assert_eq!(cap.event_count, 1, "only the writable parameter's value");
    assert_eq!(cap.events[0].param_id, rw.id);
    set_readonly_param(u32::MAX);
}

/// The control thread's `set_parameter` refuses a read-only parameter at the
/// call with `ParamWriteError::ReadOnly` ("can't be changed by the host",
/// `params.h`), writes nothing, and still writes a writable one.
#[test]
fn set_parameter_does_not_write_a_read_only_parameter() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    set_readonly_param(param(0).id);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    let n = Normalized::new(0.5).expect("on 0..=1");

    let read_only = ParamId::new(param(0).id);
    assert_eq!(
        Writes::set_parameter(&mut loaded, main_thread(), read_only, n),
        Err(tutti_plugin_types::ParamWriteError::ReadOnly(read_only))
    );
    assert_eq!(probe.capture().flush_event_count, 0, "a read-only value");

    Writes::set_parameter(&mut loaded, main_thread(), ParamId::new(param(1).id), n)
        .expect("a declared, writable parameter");
    assert_eq!(probe.capture().flush_event_count, 1, "a writable one");
    set_readonly_param(u32::MAX);
}

// ---------------------------------------------------------------------------
// Plugin → host parameter output
// ---------------------------------------------------------------------------

/// A plugin's output `PARAM_VALUE` events must reach the caller as parameter
/// changes, grouped by id and with the sample offset preserved.
/// Spec: clap.event.param_value, clap.events.output.try_push
#[test]
fn host_decodes_plugin_emitted_param_values() {
    let probe = Probe::acquire();
    let p = param(2);

    // Activate *before* queueing. Each helper opens the image and drops the
    // handle on return; before the host's own load the refcount reaches zero,
    // so that drop is a `dlclose` that takes the queue with it.
    let mut inst = probe.activate();
    probe.queue_output(OUT_PARAM_VALUE, p.id, 2.0);

    // The probe drains its output queue in `params.flush`, which is where
    // `flush_params` will pick it up.
    let flushed = inst.loaded_mut().flush_params(main_thread(), Vec::new());
    assert_eq!(flushed.lost(), 0);
    let out = flushed.events();

    assert_eq!(out.len(), 1, "the plugin's one output event must survive");
    let hdr = out[0].header();
    assert_eq!(hdr.type_, CLAP_EVENT_PARAM_VALUE);
}

/// Gesture begin/end and modulation events the plugin emits are *not*
/// representable as parameter values, and must not be silently dropped.
///
/// `fill_param_changes` matches only `ParamValue`; the rest stay in the
/// output event list. A host that collapses all four kinds into `PARAM_VALUE`, or
/// drops the two gesture types, fails here.
/// Spec: clap.event.param_gesture_begin, clap.event.param_gesture_end, clap.event.param_value, clap.event.param_mod, clap.events.output.try_push
#[test]
fn host_preserves_gesture_and_modulation_events_from_the_plugin() {
    let probe = Probe::acquire();
    let p = param(0);
    // Activate first — see the note in `host_decodes_plugin_emitted_param_values`.
    let mut inst = probe.activate();
    // A knob-drag: begin, a value, end — plus a modulation.
    probe.queue_output(OUT_GESTURE_BEGIN, p.id, 0.0);
    probe.queue_output(OUT_PARAM_VALUE, p.id, 500.0);
    probe.queue_output(OUT_GESTURE_END, p.id, 0.0);
    probe.queue_output(OUT_PARAM_MOD, p.id, 0.125);

    let flushed = inst.loaded_mut().flush_params(main_thread(), Vec::new());
    assert_eq!(flushed.lost(), 0);
    let out = flushed.events();

    let types: Vec<u16> = out.iter().map(|e| e.header().type_).collect();
    assert_eq!(
        types,
        vec![
            CLAP_EVENT_PARAM_GESTURE_BEGIN,
            CLAP_EVENT_PARAM_VALUE,
            CLAP_EVENT_PARAM_GESTURE_END,
            CLAP_EVENT_PARAM_MOD,
        ],
        "every plugin-emitted parameter event kind must survive with its own \
         type, in emission order"
    );
}

/// An output past the flush's room is counted where an app reads the lost
/// reports, beside the events the flush returned.
/// Spec: clap.events.output.try_push
#[test]
fn a_flush_output_past_its_room_is_counted_as_dropped_reports() {
    let probe = Probe::acquire();
    let p = param(0);
    let mut inst = probe.activate();
    assert_eq!(inst.loaded().dropped_reported_edits(), 0);
    // More gesture events than any flush has room for.
    for _ in 0..1000 {
        probe.queue_output(OUT_GESTURE_BEGIN, p.id, 0.0);
    }

    let flushed = inst.loaded_mut().flush_params(main_thread(), Vec::new());
    assert!(flushed.lost() > 0, "the flush's room is finite");
    assert_eq!(inst.loaded().dropped_reported_edits(), flushed.lost());
}

/// One silent stereo block through the Processor's `render`, which reports the
/// plugin's output events to the edit lane and the block's faults to `out`.
fn render_block(inst: &mut Active<f32>, out: &mut tutti_plugin_types::ProcessOutput) {
    const FRAMES: usize = 64;
    let (in_l, in_r) = ([0.0f32; FRAMES], [0.0f32; FRAMES]);
    let (mut out_l, mut out_r) = ([0.0f32; FRAMES], [0.0f32; FRAMES]);
    let ins: &[&[f32]] = &[&in_l[..], &in_r[..]];
    let outs: &mut [&mut [f32]] = &mut [&mut out_l[..], &mut out_r[..]];
    let buffer = tutti_buffers::InputOutput::from_slices(
        tutti_plugin_types::Samples::new(FRAMES),
        ins,
        outs,
    )
    .expect("equal channels");
    out.clear();
    tutti_plugin_types::Processor::process(
        inst.processor(),
        &mut tutti_plugin_types::PluginIo {
            buffer,
            ctx: &tutti_plugin_types::ProcessContext::new(),
            out,
        },
    )
    .expect("process");
}

/// A `params.flush` through the Processor, which reports what the plugin
/// output to the edit lane as a block does. (The probe emits its queued output
/// events in a flush, not in `process`.)
fn flush_block(inst: &mut Active<f32>) {
    let flushed = tutti_plugin_types::Processor::flush_parameters(
        inst.processor(),
        &tutti_plugin_types::ParameterChanges::default(),
    )
    .expect("flush");
    assert_eq!(flushed, tutti_plugin_types::Flushed::Applied);
}

/// What the Controller took from the lane.
fn reported(inst: &mut Active<f32>) -> Vec<tutti_plugin_types::ParamEdit> {
    let mut edits = Vec::new();
    EditPasses::take_reported_edits(inst.controller_mut(), main_thread(), &mut edits);
    edits
}

/// A flood of changes far past the lane's room loses none uncounted and counts
/// none twice: what the Controller takes plus `params.edits-lost` is what the
/// plugin sent, and the latest value is delivered last.
///
/// Spec: tutti.params.edit#3
#[test]
fn a_flood_of_changes_is_counted_and_the_latest_value_is_delivered() {
    // Far past any room, in blocks of what the probe queues.
    const PER_BLOCK: usize = 512;
    const BLOCKS: usize = 200;
    let probe = Probe::acquire();
    let p = param(0);
    let mut inst = probe.activate();
    let plain = |i: usize| p.min + (p.max - p.min) * i as f64 / (PER_BLOCK * BLOCKS) as f64;
    for i in 0..PER_BLOCK * BLOCKS {
        if i % PER_BLOCK == 0 && i > 0 {
            flush_block(&mut inst);
        }
        probe.queue_output(OUT_PARAM_VALUE, p.id, plain(i));
    }
    flush_block(&mut inst);
    assert_eq!(
        inst.output_events_refused() + inst.output_param_points_dropped(),
        0,
        "every change reached the lane"
    );
    let dropped = EditPasses::dropped_reported_edits(inst.controller());
    assert!(dropped > 0, "the flood passed the lane's room");
    let edits = reported(&mut inst);
    assert_eq!(
        edits.len() as u64 + dropped,
        (PER_BLOCK * BLOCKS) as u64 + 1,
        "every change is delivered or counted once; the latest, refused and \
         counted, is delivered again"
    );
    let last = edits.last().and_then(|e| e.value()).expect("a change");
    let newest = (plain(PER_BLOCK * BLOCKS - 1) - p.min) / (p.max - p.min);
    assert!((last.get() - newest).abs() < 1e-9, "{last:?} vs {newest}");
}

/// A gesture's ends reach the Controller in order beside the changes of a
/// flood: the lane keeps room for them.
///
/// Spec: tutti.params.edit#1
#[test]
fn a_gesture_end_survives_a_flood_of_changes() {
    let probe = Probe::acquire();
    let p = param(0);
    let mut inst = probe.activate();
    probe.queue_output(OUT_GESTURE_BEGIN, p.id, 0.0);
    for block in 0..6 {
        // The probe holds 512 queued outputs: the last block's end is one.
        for _ in 0..512 - usize::from(block == 5) {
            probe.queue_output(OUT_PARAM_VALUE, p.id, p.default);
        }
        if block == 5 {
            probe.queue_output(OUT_GESTURE_END, p.id, 0.0);
        }
        flush_block(&mut inst);
    }
    assert!(
        EditPasses::dropped_reported_edits(inst.controller()) > 0,
        "the lane was full"
    );
    let edits = reported(&mut inst);
    assert_eq!(
        edits.first(),
        Some(&tutti_plugin_types::ParamEdit::Begin(ParamId::new(p.id)))
    );
    assert!(
        edits.contains(&tutti_plugin_types::ParamEdit::End(ParamId::new(p.id))),
        "the end arrived"
    );
}

/// A flood of gesture begins past the lane's reserve, behind a ring full of
/// changes: the gesture's end is still delivered, last, by the repair, and no
/// change is lost.
///
/// Spec: tutti.params.edit#1
#[test]
fn a_flood_of_gesture_begins_delivers_the_end_last() {
    // The change room and what the probe queues a block.
    const ROOM: usize = 2048;
    const PER_BLOCK: usize = 512;
    let probe = Probe::acquire();
    let p = param(0);
    let mut inst = probe.activate();
    for _ in 0..ROOM / PER_BLOCK {
        for _ in 0..PER_BLOCK {
            probe.queue_output(OUT_PARAM_VALUE, p.id, p.default);
        }
        flush_block(&mut inst);
    }
    // The reserve is `2 * parameters + 16`: eight begins more are refused.
    for _ in 0..2 * probe_params().len() + 16 + 8 {
        probe.queue_output(OUT_GESTURE_BEGIN, p.id, 0.0);
    }
    probe.queue_output(OUT_GESTURE_END, p.id, 0.0);
    flush_block(&mut inst);
    assert_eq!(
        EditPasses::dropped_reported_edits(inst.controller()),
        0,
        "no change was refused"
    );
    let edits = reported(&mut inst);
    assert_eq!(
        edits.last(),
        Some(&tutti_plugin_types::ParamEdit::End(ParamId::new(p.id))),
        "the end the ring refused arrives last"
    );
}

/// An edit of a parameter the activation never declared, a change, a begin and
/// an end alike, is refused by the lane, not delivered or counted as lost, and
/// reaches the next block's faults once: a flush has no output to carry them.
///
/// Spec: tutti.params.edit#1
#[test]
fn an_undeclared_parameter_is_refused_and_reported_as_a_fault() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let mut out = tutti_plugin_types::ProcessOutput::default();
    let ghost = 777;
    assert!(probe_params().iter().all(|p| p.id != ghost));
    probe.queue_output(OUT_GESTURE_BEGIN, ghost, 0.0);
    probe.queue_output(OUT_PARAM_VALUE, ghost, 0.5);
    probe.queue_output(OUT_GESTURE_END, ghost, 0.0);
    flush_block(&mut inst);
    render_block(&mut inst, &mut out);
    assert_eq!(
        out.faults().iter().collect::<Vec<_>>(),
        [(tutti_plugin_types::PluginFault::UndeclaredParam, 3)],
        "the flush's three, carried to the next block"
    );
    assert!(reported(&mut inst).is_empty());
    assert_eq!(EditPasses::dropped_reported_edits(inst.controller()), 0);
    render_block(&mut inst, &mut out);
    assert_eq!(out.faults().iter().count(), 0, "reported once");
}

// ---------------------------------------------------------------------------
// Flush output while not processing (`params.edit#6`)
// ---------------------------------------------------------------------------

/// What `take_reported_edits` hands out of `loaded` now.
fn reported_by(loaded: &mut ClapLoaded) -> Vec<ParamEdit> {
    let mut edits = Vec::new();
    EditPasses::take_reported_edits(loaded, main_thread(), &mut edits);
    edits
}

/// A knob drag of `param`, as the plugin outputs it: begin, a value, end.
fn queue_drag(probe: &Probe, param: &ProbeParam, plain: f64) {
    probe.queue_output(OUT_GESTURE_BEGIN, param.id, 0.0);
    probe.queue_output(OUT_PARAM_VALUE, param.id, plain);
    probe.queue_output(OUT_GESTURE_END, param.id, 0.0);
}

/// `param`'s drag to `normalized`, as the app hears it.
fn drag(param: &ProbeParam, normalized: f64) -> [ParamEdit; 3] {
    let id = ParamId::new(param.id);
    [
        ParamEdit::Begin(id),
        ParamEdit::change(id, Normalized::of(normalized)),
        ParamEdit::End(id),
    ]
}

/// The plain value of the probe's `Cutoff` (100..1100) that normalizes to 0.25.
const CUTOFF_QUARTER: f64 = 350.0;

/// A loaded plugin that was never activated: its `request_flush` is served by
/// the request pass, and what the flush outputs is reported, in order, with the
/// value normalized against the declared range; taken once.
///
/// Spec: tutti.params.edit#6
#[test]
fn a_loaded_plugins_requested_flush_is_reported() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    queue_drag(&probe, param(0), CUTOFF_QUARTER);

    probe.command(PARAM_CMD_REQUEST_FLUSH);
    loaded.on_main_thread(main_thread());
    let _ = requests(&mut loaded);

    assert_eq!(reported_by(&mut loaded), drag(param(0), 0.25));
    assert!(reported_by(&mut loaded).is_empty(), "taken once");
    assert_eq!(EditPasses::dropped_reported_edits(&loaded), 0);
}

/// An activation's edits wait for the rejoin and arrive once, and a write a
/// block never took, replayed at the rejoin, reports what its flush outputs:
/// the sink is back before the replay.
///
/// Spec: tutti.params.edit#6
#[test]
fn edits_across_an_activation_and_its_rejoin_are_delivered_once() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    queue_drag(&probe, param(0), CUTOFF_QUARTER);
    flush_block(&mut inst);
    // The probe outputs a value for `Drive` (-12..12) on the replay's flush.
    probe.queue_output(OUT_PARAM_VALUE, param(1).id, 6.0);
    Writes::set_parameter(
        inst.controller_mut(),
        main_thread(),
        ParamId::new(param(2).id),
        Normalized::of(0.5),
    )
    .expect("a declared, writable parameter");

    let mut loaded = inst.deactivate();

    let mut expected = drag(param(0), 0.25).to_vec();
    expected.push(ParamEdit::change(
        ParamId::new(param(1).id),
        Normalized::of(0.75),
    ));
    assert_eq!(reported_by(&mut loaded), expected);
    assert!(reported_by(&mut loaded).is_empty(), "delivered once");
}

/// An activation the plugin refuses leaves the sink where it was: a later
/// inactive flush still reports.
///
/// Spec: tutti.params.edit#6
#[test]
fn a_refused_activation_keeps_the_report_sink() {
    let probe = Probe::acquire();
    let loaded = probe.load();
    // The probe has no 64-bit ports, which `activate` refuses before it builds
    // anything.
    let (mut loaded, _) = loaded
        .activate_at::<f64>(48_000.0, 512)
        .expect_err("the probe is 32-bit only");
    queue_drag(&probe, param(0), CUTOFF_QUARTER);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    assert_eq!(reported_by(&mut loaded), drag(param(0), 0.25));
}

/// A write to a loaded plugin reports what the plugin outputs in response, and
/// nothing when it outputs none.
///
/// Spec: tutti.params.edit#6
#[test]
fn an_inactive_write_reports_what_its_flush_outputs() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let cutoff = ParamId::new(param(0).id);
    let write = |loaded: &mut ClapLoaded| {
        Writes::set_parameter(loaded, main_thread(), cutoff, Normalized::of(0.5))
            .expect("a declared, writable parameter");
    };

    write(&mut loaded);
    assert!(reported_by(&mut loaded).is_empty(), "the probe is silent");

    probe.queue_output(OUT_PARAM_VALUE, param(1).id, 6.0);
    write(&mut loaded);
    assert_eq!(
        reported_by(&mut loaded),
        [ParamEdit::change(
            ParamId::new(param(1).id),
            Normalized::of(0.75)
        )]
    );
}

/// `poll_edits` returns what a flush output through the lane.
///
/// Spec: tutti.params.edit#6
#[test]
fn an_editors_poll_returns_the_flush_output_through_the_lane() {
    let probe = Probe::acquire();
    let mut editor = <ClapLoaded as tutti_plugin_types::OutOfProcess>::load_editor(
        main_thread(),
        &tutti_fixtures::detached_work(),
        &tutti_plugin_types::PluginRef::file(tutti_fixtures::clap_probe()),
    )
    .expect("loads");
    queue_drag(&probe, param(0), CUTOFF_QUARTER);

    assert_eq!(
        tutti_plugin_types::Editor::poll_edits(&mut editor, main_thread()),
        drag(param(0), 0.25)
    );
    assert!(tutti_plugin_types::Editor::poll_edits(&mut editor, main_thread()).is_empty());
}

/// Flushes nobody polls past the lane's change room count each refused change
/// once, and keep the gesture's ends.
///
/// Spec: tutti.params.edit#6
#[test]
fn unpolled_flushes_past_the_change_room_are_counted_once() {
    // Enough flushes to pass the lane's change room.
    const FLUSHES: usize = 800;
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let (mut changes, mut flush_lost) = (0u64, 0u64);
    for _ in 0..FLUSHES {
        for p in probe_params() {
            probe.queue_output(OUT_PARAM_VALUE, p.id, p.default);
        }
        let flushed = loaded.flush_params(main_thread(), Vec::new());
        flush_lost += flushed.lost();
        changes += flushed
            .events()
            .iter()
            .filter(|e| e.header().type_ == CLAP_EVENT_PARAM_VALUE)
            .count() as u64;
    }
    // The gesture comes with the ring full of changes.
    probe.queue_output(OUT_GESTURE_BEGIN, param(0).id, 0.0);
    probe.queue_output(OUT_GESTURE_END, param(0).id, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    let dropped = EditPasses::dropped_reported_edits(&loaded);
    assert!(dropped > 0, "the flushes passed the room");
    let edits = reported_by(&mut loaded);
    let is_change = |e: &&ParamEdit| matches!(e, ParamEdit::Change { .. });
    let delivered = edits.iter().filter(is_change).count() as u64;
    let total = changes + flush_lost;
    // Each parameter's refusals are counted and its latest value replayed once.
    assert_eq!(delivered + dropped, total + probe_params().len() as u64);
    let id = ParamId::new(param(0).id);
    assert!(edits.contains(&ParamEdit::Begin(id)), "the begin arrived");
    assert!(edits.contains(&ParamEdit::End(id)), "the end arrived");
    let again = EditPasses::dropped_reported_edits(&loaded);
    assert_eq!(
        again, dropped,
        "reading the edits does not recount the loss"
    );
}

/// A flush called directly on an active instance consumes the plugin's output
/// queue and reports none of it. This pins the difference `parameters.md` §12
/// states: only a block's output is reported while an activation holds the
/// sink.
#[test]
fn a_direct_flush_on_an_active_instance_reports_none() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    queue_drag(&probe, param(0), CUTOFF_QUARTER);

    let flushed = inst.loaded_mut().flush_params(main_thread(), Vec::new());

    assert_eq!(flushed.events().len(), 3, "the caller has the events");
    assert!(reported(&mut inst).is_empty());
    assert_eq!(EditPasses::dropped_reported_edits(inst.controller()), 0);
}

/// Fills `loaded`'s report lane with changes of `param` until it refuses one,
/// then sends 152 more.
fn overfill_lane(probe: &Probe, loaded: &mut ClapLoaded, param: &ProbeParam) {
    let (mut sent, mut extra) = (0, 0);
    while extra < 152 {
        assert!(sent < 1_000_000, "the lane never refused a change");
        extra += usize::from(EditPasses::dropped_reported_edits(loaded) > 0);
        probe.queue_output(OUT_PARAM_VALUE, param.id, param.default);
        let _ = loaded.flush_params(main_thread(), Vec::new());
        sent += 1;
    }
}

/// A rescan that removes a parameter rebuilds the lane: the unread edits of the
/// parameters that remain are handed out first, in order, the edits of the
/// removed one are dropped and counted once, and the lane goes on over the
/// remaining ids.
///
/// Spec: tutti.params.edit#6
#[test]
fn a_rescan_that_removes_a_parameter_keeps_the_edits_of_the_others() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let (kept, removed) = (param(0), param(2));
    probe.queue_output(OUT_GESTURE_BEGIN, kept.id, 0.0);
    probe.queue_output(OUT_PARAM_VALUE, kept.id, CUTOFF_QUARTER);
    probe.queue_output(OUT_GESTURE_BEGIN, removed.id, 0.0);
    probe.queue_output(OUT_PARAM_VALUE, removed.id, removed.default);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    // The enumeration stops at index 2: the third parameter is gone.
    let _hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    probe.queue_output(OUT_GESTURE_END, kept.id, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    assert_eq!(
        EditPasses::dropped_reported_edits(&loaded),
        2,
        "the removed parameter's begin and change"
    );
    assert_eq!(reported_by(&mut loaded), drag(kept, 0.25));
    assert_eq!(
        EditPasses::dropped_reported_edits(&loaded),
        2,
        "counted once"
    );
}

/// A rescan that removes a parameter the app holds open ends its gesture, once:
/// the app is handed one `End` whether the plugin's own `End` was unread when
/// the lane was rebuilt (dropped, counted) or was flushed after it (refused as
/// undeclared, counted).
///
/// Spec: tutti.params.edit#1
fn removed_parameter_gesture_is_ended(end_before_rescan: bool) {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let removed = ParamId::new(param(2).id);
    probe.queue_output(OUT_GESTURE_BEGIN, removed.get(), 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    assert_eq!(reported_by(&mut loaded), [ParamEdit::Begin(removed)]);

    if end_before_rescan {
        probe.queue_output(OUT_GESTURE_END, removed.get(), 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }
    let _hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    if !end_before_rescan {
        probe.queue_output(OUT_GESTURE_END, removed.get(), 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }

    assert_eq!(reported_by(&mut loaded), [ParamEdit::End(removed)]);
    assert_eq!(reported_by(&mut loaded), [], "ended once");
    assert_eq!(EditPasses::dropped_reported_edits(&loaded), 1);
}

#[test]
fn a_rescan_ends_the_gesture_of_a_removed_parameter_whose_end_was_unread() {
    removed_parameter_gesture_is_ended(true);
}

#[test]
fn a_rescan_ends_the_gesture_of_a_removed_parameter_whose_end_came_after() {
    removed_parameter_gesture_is_ended(false);
}

/// The `End` a rescan owes for a removed parameter survives a second rescan
/// that declares the parameter again before the app reads.
///
/// Spec: tutti.params.edit#1
#[test]
fn an_owed_end_survives_a_second_rescan_that_redeclares_the_parameter() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let held = ParamId::new(param(2).id);
    probe.queue_output(OUT_GESTURE_BEGIN, held.get(), 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    assert_eq!(reported_by(&mut loaded), [ParamEdit::Begin(held)]);

    let hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    drop(hole);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);

    assert_eq!(reported_by(&mut loaded), [ParamEdit::End(held)]);
    assert_eq!(reported_by(&mut loaded), [], "ended once");
}

/// A gesture the app holds open on a parameter that survives a rescan is still
/// ended when the new, full lane refuses its `End`.
///
/// Spec: tutti.params.edit#1
#[test]
fn a_gesture_open_across_a_rescan_is_ended_when_the_new_lane_refuses_its_end() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let (dragged, held) = (param(0), param(1));
    let held_id = ParamId::new(held.id);
    probe.queue_output(OUT_GESTURE_BEGIN, held.id, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    let mut seen = reported_by(&mut loaded);

    let _hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    overfill_lane(&probe, &mut loaded, dragged);
    for _ in 0..200 {
        probe.queue_output(OUT_GESTURE_BEGIN, dragged.id, 0.0);
        probe.queue_output(OUT_GESTURE_END, dragged.id, 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }
    probe.queue_output(OUT_GESTURE_END, held.id, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());
    seen.extend(reported_by(&mut loaded));

    let of_held: Vec<_> = seen.iter().filter(|e| e.id() == held_id).collect();
    assert_eq!(
        of_held,
        [&ParamEdit::Begin(held_id), &ParamEdit::End(held_id)]
    );
}

/// The edits of an id the lane does not declare are counted in
/// `dropped_reported_edits` while inactive, and the next activation's first
/// block does not report them as a fault.
///
/// Spec: tutti.params.edit#6
#[test]
fn an_undeclared_id_flushed_while_inactive_is_counted_not_faulted() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let ghost = 777;
    assert!(probe_params().iter().all(|p| p.id != ghost));
    probe.queue_output(OUT_GESTURE_BEGIN, ghost, 0.0);
    probe.queue_output(OUT_GESTURE_END, ghost, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    assert_eq!(
        EditPasses::dropped_reported_edits(&loaded),
        2,
        "counted where the flush sent them, with no take between"
    );

    let mut inst = loaded
        .activate_at::<f32>(48_000.0, 512)
        .map_err(|(_, e)| e)
        .expect("activates");
    let mut out = tutti_plugin_types::ProcessOutput::default();
    render_block(&mut inst, &mut out);
    assert_eq!(out.faults().iter().count(), 0, "not carried into the block");
}

/// A gesture whose end the full lane refused is still closed after a rescan
/// rebuilds the lane: the rebuild reads the old lane's repairs out with its
/// unread edits, so every begin the app is handed has its end, in order.
#[test]
fn a_rebuilt_lane_closes_a_gesture_whose_end_was_refused() {
    // Changes past the lane's change room, then gestures past any reserve.
    const GESTURES: usize = 200;
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let (dragged, held) = (param(0), param(1));
    overfill_lane(&probe, &mut loaded, dragged);
    // One gesture stays open across the others, so the lane fills on a begin.
    probe.queue_output(OUT_GESTURE_BEGIN, held.id, 0.0);
    for _ in 0..GESTURES {
        probe.queue_output(OUT_GESTURE_BEGIN, dragged.id, 0.0);
        probe.queue_output(OUT_GESTURE_END, dragged.id, 0.0);
        let _ = loaded.flush_params(main_thread(), Vec::new());
    }

    let _hole = ParamHole::at(2);
    EditPasses::rescan_parameters(&mut loaded, main_thread(), RescanScope::Info);
    probe.queue_output(OUT_GESTURE_END, held.id, 0.0);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    let edits = reported_by(&mut loaded);
    for p in [dragged, held] {
        let id = ParamId::new(p.id);
        let mut open = false;
        for edit in edits.iter().filter(|e| e.id() == id) {
            match edit {
                ParamEdit::Begin(_) => {
                    assert!(!open, "no begin inside an open gesture");
                    open = true;
                }
                ParamEdit::End(_) => {
                    assert!(open, "no end without its begin");
                    open = false;
                }
                ParamEdit::Change { .. } => {}
            }
        }
        assert!(!open, "the last gesture of {} is closed", p.id);
    }
    assert!(edits.contains(&ParamEdit::End(ParamId::new(held.id))));
}

/// A rescan during an activation takes effect at the rejoin: a parameter the
/// rescan declared is reported once the instance is inactive again.
///
/// Spec: tutti.params.edit#6
#[test]
fn a_rescan_during_an_activation_takes_effect_at_the_rejoin() {
    let probe = Probe::acquire();
    let hole = ParamHole::at(2);
    let loaded = probe.load();
    let mut inst = loaded
        .activate_at::<f32>(48_000.0, 512)
        .map_err(|(_, e)| e)
        .expect("activates");
    drop(hole);
    EditPasses::rescan_parameters(inst.controller_mut(), main_thread(), RescanScope::Info);
    let mut loaded = inst.deactivate();

    let added = param(2);
    queue_drag(&probe, added, added.default);
    let _ = loaded.flush_params(main_thread(), Vec::new());

    assert_eq!(
        reported_by(&mut loaded).len(),
        3,
        "the new parameter's drag"
    );
    assert_eq!(EditPasses::dropped_reported_edits(&loaded), 0);
}

// ---------------------------------------------------------------------------
// `clap_host_params` callbacks
// ---------------------------------------------------------------------------

/// Everything the plugin has asked of the host since the last call, as the
/// core's requests.
fn requests(inst: &mut ClapLoaded) -> Vec<Request> {
    let mut out = Vec::new();
    inst.take_requests(main_thread(), &mut out);
    out
}

/// `params.rescan(RESCAN_VALUES)` must reach the host as a *values* rescan that
/// does not demand a restart.
/// Spec: clap.ext.params.host.rescan
#[test]
fn host_records_a_values_rescan_as_not_needing_deactivation() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();

    // Drain whatever the probe's `process` hook already raised, so the take
    // below reflects only this scenario.
    let _ = requests(inst.loaded_mut());

    probe.command(PARAM_CMD_RESCAN_VALUES);
    // The probe runs `[main-thread]` host-params calls from `on_main_thread`.
    inst.loaded_mut().on_main_thread(main_thread());

    assert_eq!(
        requests(inst.loaded_mut()),
        [Request::RescanParams(RescanScope::Values)],
        "a value-only rescan is applicable live; demanding a restart would \
         stall audio for nothing"
    );
}

/// `params.rescan(RESCAN_ALL)` must reach the host as the flavour it may only
/// honour with the plugin deactivated.
///
/// The reason the scopes are separate requests rather than a bare boolean:
/// conflating the two either restarts on every value tweak, or re-reads the
/// parameter list underneath a running plugin.
/// Spec: clap.ext.params.host.rescan
#[test]
fn host_records_a_full_rescan_as_needing_deactivation() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let _ = requests(inst.loaded_mut());

    probe.command(PARAM_CMD_RESCAN_ALL);
    inst.loaded_mut().on_main_thread(main_thread());

    assert_eq!(
        requests(inst.loaded_mut()),
        [Request::RescanParams(RescanScope::All)],
        "a full rescan must be reported as its own scope"
    );
}

/// A plugin that changes its parameters while it is loaded and not active (a
/// `params.rescan` after a state load) has the rescan answered: the lifecycle
/// reads the parameters again rather than dropping the request.
#[test]
fn a_rescan_raised_while_only_loaded_is_answered_by_the_lifecycle() {
    use tutti_plugin_types::{Effect, Event, RestartRules, State, step};

    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let _ = requests(&mut loaded);

    probe.command(PARAM_CMD_RESCAN_ALL);
    loaded.on_main_thread(main_thread());
    let raised = requests(&mut loaded);
    assert_eq!(raised, [Request::RescanParams(RescanScope::All)]);

    let mut state = State::new(RestartRules::CLAP);
    for request in raised {
        state = step(state, Event::Request(request)).0;
    }
    let (_, effects) = step(state, Event::Tick);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::ReadParams(RescanScope::All))),
        "a loaded plugin's rescan must be read, got {effects:?}"
    );
}

/// Taking the requests is consuming: a second take with no intervening rescan
/// must report nothing. Without this, a host that never cleared the word would
/// pass every assertion above while permanently reporting a pending rescan.
#[test]
fn taking_a_rescan_consumes_it() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let _ = requests(inst.loaded_mut());

    probe.command(PARAM_CMD_RESCAN_VALUES);
    inst.loaded_mut().on_main_thread(main_thread());
    assert_eq!(requests(inst.loaded_mut()).len(), 1);

    let second = requests(inst.loaded_mut());
    assert!(
        second.is_empty(),
        "the word must clear on take, or every later take sees a phantom rescan: got {second:?}"
    );
}

/// **An active plugin's `request_flush` wakes the block instead of flushing
/// from the main thread**: a flush there would take the audio claim from the
/// block, and the block's `process` is the flush CLAP asks for. The request is
/// taken, so the wake is raised once across two passes, and the plugin's
/// `flush` is not called. Spec: clap.ext.params.host.request_flush
#[test]
fn an_active_plugins_request_flush_wakes_the_block_once() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let woken = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&woken);
    Driven::bind_wake(
        inst.loaded_mut(),
        tutti_plugin_types::ProcessWake::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }),
    );

    probe.command(PARAM_CMD_REQUEST_FLUSH);
    inst.loaded_mut().on_main_thread(main_thread());

    let before = probe.capture().flush_calls;
    let mut out = Vec::new();
    Driven::take_requests(inst.loaded_mut(), main_thread(), &mut out);
    Driven::take_requests(inst.loaded_mut(), main_thread(), &mut out);
    assert_eq!(woken.load(Ordering::Relaxed), 1, "one wake for one request");
    assert_eq!(
        probe.capture().flush_calls,
        before,
        "an active plugin is not flushed from the main thread"
    );
    assert!(
        !inst.loaded().take_params_flush_requested(),
        "the request is taken"
    );
}

/// `request_flush` must reach the host as a pending flush, and that flush must
/// then actually deliver parameters **outside `process`**. Asserting only the
/// flag would leave the second half — the part a plugin depends on — untested.
/// Spec: clap.ext.params.host.request_flush, clap.ext.params.flush
#[test]
fn request_flush_round_trips_into_a_real_out_of_band_flush() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let p = param(1);

    probe.command(PARAM_CMD_REQUEST_FLUSH);
    inst.loaded_mut().on_main_thread(main_thread());

    assert!(
        inst.loaded().take_params_flush_requested(),
        "the host must record the plugin's request_flush()"
    );
    assert!(
        !inst.loaded().take_params_flush_requested(),
        "and clear it on read"
    );

    // Honour the request: deliver a value with no `process` block in sight.
    let before = probe.capture().flush_calls;
    inst.loaded_mut().set_plain_value(main_thread(), p.id, 6.5);
    let after = probe.capture();

    assert_eq!(
        after.flush_calls,
        before + 1,
        "honouring request_flush must call the plugin's params.flush"
    );
    assert_eq!(
        probe.peek(p.id),
        Some(6.5),
        "the out-of-band flush must actually deliver the value"
    );
}

// ---------------------------------------------------------------------------
// State save / load
// ---------------------------------------------------------------------------

/// Save → mutate → load must restore the saved values exactly, through the
/// host's own `OutputStream`/`InputStream`.
///
/// The probe chunks its I/O and rejects a payload whose magic or length is
/// wrong, so a host whose ostream honours only the first `write` — or whose
/// istream restarts its offset — produces a `load` the *plugin* refuses.
/// Spec: clap.ext.state.save, clap.ext.state.load, clap.stream.istream.read, clap.stream.ostream.write
#[test]
fn host_round_trips_plugin_state_through_its_streams() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let p = param(0);

    loaded.set_plain_value(main_thread(), p.id, 999.0);
    let saved = loaded
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("state save should succeed");

    // The payload must be the plugin's, not an empty or truncated stand-in.
    assert!(
        saved.starts_with(STATE_MAGIC),
        "the host's ostream must carry the plugin's bytes verbatim; got {:?}",
        &saved[..saved.len().min(8)]
    );
    let expected_len = STATE_MAGIC.len() + 1 + probe_params().len() * (4 + 8);
    assert_eq!(
        saved.len(),
        expected_len,
        "every chunk the plugin wrote must be accumulated, not just the first"
    );
    // If the probe stopped chunking, this test would silently lose its ability
    // to catch a first-write-only host.
    let cap = probe.capture();
    assert!(
        cap.save_write_calls > 1,
        "the probe must exercise a multi-call write loop (saw {})",
        cap.save_write_calls
    );

    // Move the value away, then restore.
    loaded.set_plain_value(main_thread(), p.id, 101.0);
    assert_eq!(probe.peek(p.id), Some(101.0));

    loaded
        .load_state(main_thread(), &saved, tutti_plugin_types::StateUse::Project)
        .expect("state load should succeed");
    assert_eq!(
        probe.peek(p.id),
        Some(999.0),
        "load must restore the saved value"
    );
}

/// The restore must be keyed on parameter *id*, not on position — a payload
/// carrying several parameters must land each value on its own parameter.
/// Spec: clap.ext.state.save, clap.ext.state.load
#[test]
fn state_load_restores_every_parameter_to_its_own_value() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();

    // Give each parameter a distinct, non-default value.
    let marks: Vec<(u32, f64)> = probe_params()
        .iter()
        .enumerate()
        .map(|(i, p)| (p.id, p.min + (i as f64 + 1.0)))
        .collect();
    for &(id, v) in &marks {
        loaded.set_plain_value(main_thread(), id, v);
    }
    let saved = loaded
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("save");

    // Scramble them all, then restore.
    for &(id, _) in &marks {
        loaded.set_plain_value(main_thread(), id, 0.0);
    }
    loaded
        .load_state(main_thread(), &saved, tutti_plugin_types::StateUse::Project)
        .expect("load");

    for &(id, v) in &marks {
        assert_eq!(
            probe.peek(id),
            Some(v),
            "param {id} must be restored to its own saved value"
        );
    }
}

/// The plugin must see the whole payload and a clean end-of-stream — the host's
/// `InputStream` must report exhaustion as 0, never as an error or a short read
/// that leaves bytes behind.
/// Spec: clap.ext.state.load, clap.stream.istream.read
#[test]
fn host_input_stream_delivers_the_whole_payload_then_clean_eof() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let saved = loaded
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("save");

    loaded
        .load_state(main_thread(), &saved, tutti_plugin_types::StateUse::Project)
        .expect("load");

    let cap = probe.capture();
    assert_eq!(cap.load_calls, 1);
    assert_eq!(
        cap.loaded_len as usize,
        saved.len(),
        "the plugin must read back exactly as many bytes as the host holds"
    );
    assert_eq!(
        &cap.loaded_bytes[..saved.len()],
        &saved[..],
        "and the same bytes, in the same order"
    );
    assert!(
        cap.load_hit_clean_eof,
        "the host's istream must signal exhaustion with 0, not an error"
    );
}

/// A corrupted payload must be rejected, not silently applied.
///
/// What makes the round-trip test above non-vacuous: the plugin's magic/length
/// check is live, so a passing round trip means the bytes really did survive
/// rather than that the plugin accepts anything.
#[test]
fn host_reports_a_load_failure_when_the_payload_is_corrupt() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let mut saved = loaded
        .save_state(main_thread(), tutti_plugin_types::StateUse::Project)
        .expect("save");

    // Flip one byte of the magic.
    saved[0] ^= 0xFF;

    let result = loaded.load_state(main_thread(), &saved, tutti_plugin_types::StateUse::Project);
    assert!(
        result.is_err(),
        "a payload the plugin rejects must surface as an error, not a silent \
         no-op that leaves the caller believing the preset loaded"
    );
}

/// An empty slice is a documented no-op: the host must not call the plugin's
/// `load` with nothing, and must not report failure.
#[test]
fn empty_state_is_a_no_op() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();

    loaded
        .load_state(main_thread(), &[], tutti_plugin_types::StateUse::Project)
        .expect("empty state is not an error");

    assert_eq!(
        probe.capture().load_calls,
        0,
        "the host must not hand the plugin an empty stream"
    );
}

// ---------------------------------------------------------------------------
// `clap.state-context/2`
// ---------------------------------------------------------------------------

/// The host must report that the plugin implements state-context, and must use
/// the context entry point — passing CLAP's own context value through.
///
/// The probe stamps the context byte into its payload, so this asserts the
/// value that crossed the FFI rather than merely that *a* save happened. CLAP
/// numbers the contexts 1 (preset), 2 (duplicate), 3 (project); a host passing
/// its own enum discriminant lands on the wrong one.
/// Spec: clap.ext.state_context.save
#[test]
fn host_passes_the_state_context_through_to_the_plugin() {
    let probe = Probe::acquire();
    let loaded = probe.load();
    assert!(
        loaded.supports_state_context(),
        "the probe implements clap.state-context/2"
    );

    // (StateContext, the CLAP wire value the plugin must observe)
    let cases = [
        (StateContext::ForDuplicate, 2u32),
        (StateContext::ForProject, 3),
    ];
    for (ctx, wire) in cases {
        let saved = loaded
            .state_with_context(main_thread(), ctx)
            .unwrap_or_else(|e| panic!("save for {ctx:?} should succeed: {e}"));
        assert_eq!(
            probe.capture().last_save_context,
            wire,
            "saving {ctx:?} must reach the plugin as CLAP context {wire}"
        );
        // The context byte is stamped after the 4-byte magic.
        assert_eq!(
            saved[STATE_MAGIC.len()],
            wire as u8,
            "the payload the host collected must be the context-flavoured one"
        );
    }
}

/// Loading with a context must use the context entry point too, and the payload
/// must still round-trip.
/// Spec: clap.ext.state_context.load
#[test]
fn host_loads_state_with_the_requested_context() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let p = param(2);

    loaded.set_plain_value(main_thread(), p.id, 3.0);
    let saved = loaded
        .state_with_context(main_thread(), StateContext::ForProject)
        .expect("save");

    loaded.set_plain_value(main_thread(), p.id, 0.0);
    loaded
        .set_state_with_context(main_thread(), &saved, StateContext::ForProject)
        .expect("load");

    assert_eq!(
        probe.capture().last_load_context,
        3,
        "ForProject must reach the plugin as CLAP context 3"
    );
    assert_eq!(
        probe.peek(p.id),
        Some(3.0),
        "the context load must restore the value"
    );
}

/// The host's automation mode reaches the plugin as `param-indication`'s raw
/// states, per `clap_param_indication` (NONE 0, PLAYING 2, RECORDING 3):
/// once for every automatable parameter, and never for one that is not.
/// Spec: clap.ext.param_indication.set_automation
#[test]
fn the_automation_mode_reaches_every_automatable_parameter_as_its_indication() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();
    let automatable: Vec<u32> = probe_params()
        .iter()
        .filter(|p| p.flags & clap_sys::ext::params::CLAP_PARAM_IS_AUTOMATABLE != 0)
        .map(|p| p.id)
        .collect();
    assert!(
        automatable.len() < probe_params().len(),
        "the table holds a parameter that cannot be automated"
    );

    let cases = [
        (AutomationMode::Reading, 2u32),
        (AutomationMode::Writing, 3),
        (AutomationMode::ReadWriting, 3),
        (AutomationMode::Off, 0),
    ];
    for (mode, raw) in cases {
        param_reset();
        Control::set_automation_state(&mut loaded, main_thread(), mode);
        let cap = probe.capture();
        let got: Vec<(u32, u32)> = cap.indications[..cap.indication_calls as usize]
            .iter()
            .map(|i| (i.param_id, i.state))
            .collect();
        let want: Vec<(u32, u32)> = automatable.iter().map(|&id| (id, raw)).collect();
        assert_eq!(
            got, want,
            "{mode:?} must reach every automatable parameter as {raw}"
        );
    }
}

/// The shared layer's save is a project save, and a duplicate is saved and
/// loaded as `CLAP_STATE_CONTEXT_FOR_DUPLICATE`: the context values the plugin
/// observes are CLAP's 3 (project) and 2 (duplicate), never the plain entry
/// point's 0.
#[test]
fn the_shared_layer_saves_a_project_and_duplicates_in_their_own_contexts() {
    let probe = Probe::acquire();
    let mut loaded = probe.load();

    let project = Control::save_state(
        &mut loaded,
        main_thread(),
        tutti_plugin_types::StateUse::Project,
    )
    .expect("project save");
    assert_eq!(
        probe.capture().last_save_context,
        3,
        "save_state is FOR_PROJECT"
    );
    assert_eq!(project[STATE_MAGIC.len()], 3);

    let copy = Control::save_state(&mut loaded, main_thread(), StateUse::Duplicate)
        .expect("duplicate save");
    assert_eq!(
        probe.capture().last_save_context,
        2,
        "a duplicate is FOR_DUPLICATE"
    );
    assert_eq!(copy[STATE_MAGIC.len()], 2);

    Writes::load_state(
        &mut loaded,
        main_thread(),
        &project,
        tutti_plugin_types::StateUse::Project,
    )
    .expect("project load");
    assert_eq!(
        probe.capture().last_load_context,
        3,
        "load_state is FOR_PROJECT"
    );
    Writes::load_state(&mut loaded, main_thread(), &copy, StateUse::Duplicate)
        .expect("duplicate load");
    assert_eq!(
        probe.capture().last_load_context,
        2,
        "a duplicate is FOR_DUPLICATE"
    );
}
