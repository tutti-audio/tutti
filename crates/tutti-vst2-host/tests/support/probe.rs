//! The VST2 probe's `#[no_mangle]` switches and readouts, reached from a test
//! binary: the probe is a cdylib the host `dlopen`s, so its exports are
//! resolved by re-opening the same file rather than declared `extern "C"`.

#![allow(dead_code)]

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
