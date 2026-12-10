//! The VST2 probe's `#[no_mangle]` switches and readouts, reached from a test
//! binary: the probe is a cdylib the host `dlopen`s, so its exports are
//! resolved by re-opening the same file rather than declared `extern "C"`.

#![allow(dead_code)]

use tutti_vst2_test_plugin::ProcessCapture;

/// Call one of the probe's exports through `dlopen`: the linked rlib is a
/// separate image with separate statics, and only the cdylib's globals see the
/// host's calls.
///
/// The handle is leaked, deliberately. A switch is a `static` in the probe's
/// image, so it survives only while that image stays mapped, and dropping the
/// handle releases the refcount that keeps it mapped. With no `Active`
/// holding the probe open at that moment, the value would be written and then
/// discarded with the unload, and a later read would see a fresh image. A
/// test lock cannot help: the hazard is the refcount, not concurrent access.
pub(crate) fn probe_call<F, R>(symbol: &[u8], f: F) -> R
where
    F: FnOnce(libloading::Symbol<'_, *mut std::ffi::c_void>) -> R,
{
    let path = tutti_fixtures::vst2_probe();
    // SAFETY: the path is the cdylib this crate's dev-dependency built.
    let lib = unsafe { libloading::Library::new(path) }
        .unwrap_or_else(|e| panic!("re-open reference plugin at {path:?}: {e}"));
    // SAFETY: the symbol names are the probe's `#[no_mangle]` exports.
    let sym: libloading::Symbol<*mut std::ffi::c_void> =
        unsafe { lib.get(symbol) }.unwrap_or_else(|e| {
            panic!(
                "probe missing symbol {}: {e}",
                String::from_utf8_lossy(symbol)
            )
        });
    let r = f(sym);
    std::mem::forget(lib);
    r
}

/// Call an `extern "C" fn()` export of the probe.
pub(crate) fn call_void(symbol: &[u8]) {
    probe_call(symbol, |sym| {
        // SAFETY: the probe exports this symbol with exactly this signature.
        let f: extern "C" fn() = unsafe { std::mem::transmute(*sym) };
        f();
    });
}

/// Call an `extern "C" fn(i32)` switch of the probe.
pub(crate) fn set_switch_i32(symbol: &[u8], value: i32) {
    probe_call(symbol, |sym| {
        // SAFETY: the probe exports this symbol with exactly this signature.
        let f: extern "C" fn(i32) = unsafe { std::mem::transmute(*sym) };
        f(value);
    });
}

/// Call an `extern "C" fn(bool)` switch of the probe.
pub(crate) fn set_switch_bool(symbol: &[u8], value: bool) {
    probe_call(symbol, |sym| {
        // SAFETY: the probe exports this symbol with exactly this signature.
        let f: extern "C" fn(bool) = unsafe { std::mem::transmute(*sym) };
        f(value);
    });
}

/// Call an `extern "C" fn(u32)` switch of the probe.
pub(crate) fn set_switch_u32(symbol: &[u8], value: u32) {
    probe_call(symbol, |sym| {
        // SAFETY: the probe exports this symbol with exactly this signature.
        let f: extern "C" fn(u32) = unsafe { std::mem::transmute(*sym) };
        f(value);
    });
}

/// Clear the probe's capture and its switches.
pub(crate) fn reset_probe() {
    call_void(b"tutti_vst2_probe_reset_capture\0");
    call_void(b"tutti_vst2_probe_reset_switches\0");
}

/// What the probe recorded of its last process call.
pub(crate) fn read_capture() -> ProcessCapture {
    let mut cap = ProcessCapture::empty();
    probe_call(b"tutti_vst2_probe_capture\0", |sym| {
        // SAFETY: the probe exports this symbol with exactly this signature.
        let f: unsafe extern "C" fn(*mut ProcessCapture) -> bool =
            unsafe { std::mem::transmute(*sym) };
        // SAFETY: `f` is the probe's capture export; it writes one
        // `ProcessCapture` through the pointer, and `cap` is a live local.
        unsafe { f(&mut cap) }
    });
    cap
}

/// The lifecycle trace as `(opcode, value)`, oldest first.
pub(crate) fn trace() -> Vec<(i32, i32)> {
    let len = probe_call(b"tutti_vst2_probe_trace_len\0", |sym| {
        // SAFETY: the probe exports this symbol with exactly this signature.
        let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(*sym) };
        f()
    });
    (0..len)
        .map(|i| {
            let packed = probe_call(b"tutti_vst2_probe_trace_at\0", |sym| {
                // SAFETY: the probe exports this symbol with exactly this signature.
                let f: extern "C" fn(u32) -> i64 = unsafe { std::mem::transmute(*sym) };
                f(i)
            });
            ((packed >> 32) as i32, packed as i32)
        })
        .collect()
}

/// The program opcodes the probe received, two bits each, oldest first.
pub(crate) fn preset_trace() -> Vec<i32> {
    let packed = probe_call(b"tutti_vst2_probe_preset_trace\0", |sym| {
        // SAFETY: the probe exports this symbol with exactly this signature.
        let f: extern "C" fn() -> i32 = unsafe { std::mem::transmute(*sym) };
        f()
    });
    let len = probe_call(b"tutti_vst2_probe_preset_trace_len\0", |sym| {
        // SAFETY: the probe exports this symbol with exactly this signature.
        let f: extern "C" fn() -> i32 = unsafe { std::mem::transmute(*sym) };
        f()
    });
    (0..len).map(|i| (packed >> (i * 2)) & 0b11).collect()
}
