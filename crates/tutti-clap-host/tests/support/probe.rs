//! The reference plugin's parameter and state probe: its lock, its fixture and
//! the C symbols that drive and read its process-globals, shared by every
//! conformance suite that loads it.

use std::path::Path;
use std::sync::MutexGuard;
use tutti_rt::Mutex;

use super::active::{Activate, Active};
use super::main_thread;

use tutti_clap_host::{ClapLoaded, LoadOptions};
use tutti_clap_test_plugin::ParamStateCapture;
use tutti_clap_test_plugin::params_state::{ProbeParam, probe_params};
use tutti_plugin_types::{EditPasses, ParamEdit};
use tutti_units::{Normalized, ParamId};

/// Kinds accepted by `tutti_test_plugin_queue_output`.
pub(crate) const OUT_GESTURE_BEGIN: u32 = 0;
pub(crate) const OUT_PARAM_VALUE: u32 = 1;
pub(crate) const OUT_GESTURE_END: u32 = 2;
pub(crate) const OUT_PARAM_MOD: u32 = 3;

/// The probe's capture, value table and command word are process-globals shared
/// by every test in this binary. Serialize whole scenarios — reset → drive →
/// read — so one test cannot observe another's writes.
static PROBE_LOCK: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// A held [`PROBE_LOCK`] plus a freshly-reset plugin. Acquiring one is the only
/// way to touch the probe globals, so the reset cannot race a concurrent test.
pub(crate) struct Probe {
    _lock: MutexGuard<'static, ()>,
}

impl Probe {
    /// Take the lock and clear the probe's capture, restoring every parameter to
    /// its declared default.
    pub(crate) fn acquire() -> Self {
        let lock = PROBE_LOCK.lock();
        param_reset();
        Probe { _lock: lock }
    }

    /// Load the reference plugin through the real host, without activating.
    ///
    /// CLAP's `params` and `state` extensions are usable on an inactive
    /// instance, and that is the state a host is in when it restores a saved
    /// project — so several tests here deliberately stay loaded-but-inactive.
    pub(crate) fn load(&self) -> ClapLoaded {
        load_reference_plugin()
    }

    /// Load + activate.
    pub(crate) fn activate(&self) -> Active<f32> {
        self.load()
            .activate_at::<f32>(48_000.0, 512)
            .map_err(|(_, e)| e)
            .expect("reference plugin should activate")
    }

    pub(crate) fn capture(&self) -> ParamStateCapture {
        read_param_capture()
    }

    /// Read a parameter's value straight out of the plugin, bypassing the host.
    ///
    /// What makes a set/load assertion non-vacuous: on its own
    /// `ClapLoaded::parameter` cannot distinguish "the host delivered the
    /// change" from "the host is echoing its own cache".
    pub(crate) fn peek(&self, id: u32) -> Option<f64> {
        peek_param(id)
    }

    pub(crate) fn queue_output(&self, kind: u32, param_id: u32, value: f64) {
        queue_output(kind, param_id, value);
    }

    pub(crate) fn command(&self, cmd: u32) {
        set_param_command(cmd);
    }
}

/// The probe parameter at `index`, for tests that assert against the fixture's
/// own table rather than a hand-copied second one.
pub(crate) fn param(index: usize) -> &'static ProbeParam {
    &probe_params()[index]
}

/// Loads the reference plugin through the real host, without activating.
///
/// A bare dylib is passed as both bundle and library so the host dlopens it
/// directly, no `.clap` bundle structure needed.
pub(crate) fn load_reference_plugin() -> ClapLoaded {
    let path = Path::new(tutti_fixtures::clap_probe());
    ClapLoaded::load(
        main_thread(),
        &tutti_fixtures::detached_work(),
        path,
        LoadOptions::new().library(path),
    )
    .expect("reference plugin should load")
}

// --- exported C symbols, reached across the dlopen seam ---------------------
//
// Opening the same path a second time shares the already-loaded image, so these
// see (and drive) exactly the globals the host's calls touched.

pub(crate) fn read_param_capture() -> ParamStateCapture {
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

pub(crate) fn param_reset() {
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

pub(crate) fn peek_param(id: u32) -> Option<f64> {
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

pub(crate) fn queue_output(kind: u32, param_id: u32, value: f64) {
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

pub(crate) fn set_param_command(cmd: u32) {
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

/// One silent stereo block through the Processor's `render`, which reports the
/// plugin's output events to the edit lane and the block's faults to `out`.
pub(crate) fn render_block(inst: &mut Active<f32>, out: &mut tutti_plugin_types::ProcessOutput) {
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

/// What `take_reported_edits` hands out of `loaded` now.
pub(crate) fn reported_by(loaded: &mut ClapLoaded) -> Vec<ParamEdit> {
    let mut edits = Vec::new();
    EditPasses::take_reported_edits(loaded, main_thread(), &mut edits);
    edits
}

/// A knob drag of `param`, as the plugin outputs it: begin, a value, end.
pub(crate) fn queue_drag(probe: &Probe, param: &ProbeParam, plain: f64) {
    probe.queue_output(OUT_GESTURE_BEGIN, param.id, 0.0);
    probe.queue_output(OUT_PARAM_VALUE, param.id, plain);
    probe.queue_output(OUT_GESTURE_END, param.id, 0.0);
}

/// `param`'s drag to `normalized`, as the app hears it.
pub(crate) fn drag(param: &ProbeParam, normalized: f64) -> [ParamEdit; 3] {
    let id = ParamId::new(param.id);
    [
        ParamEdit::Begin(id),
        ParamEdit::change(id, Normalized::of(normalized)),
        ParamEdit::End(id),
    ]
}

/// The plain value of the probe's `Cutoff` (100..1100) that normalizes to 0.25.
pub(crate) const CUTOFF_QUARTER: f64 = 350.0;
