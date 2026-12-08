//! A VST3 module that reports how often its image was entered and exited.
//!
//! The factory sets `kUnicode | kClassesDiscardable | kComponentNonDiscardable`
//! and lists one class whose name is `entries=<n> exits=<m>`, read from the
//! counters at the `getClassInfo` call. The counters live in the loaded image: a
//! host that unmaps the library and opens it again reads `entries=1`; one that
//! keeps it mapped reads the running totals. `createInstance` refuses: the
//! module has no plugin.

#![allow(non_snake_case)]

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

use vst3::{Class, ComWrapper, Steinberg::*, uid};

static ENTRIES: AtomicU32 = AtomicU32::new(0);
static EXITS: AtomicU32 = AtomicU32::new(0);

const CID: TUID = uid(0x5453_464C, 0x4147_5350, 0x4C55_4749, 0x4E00_0001);

/// The module entry and exit points of the running OS.
mod os {
    use super::{ENTRIES, EXITS, SeqCst};

    fn enter() -> bool {
        ENTRIES.fetch_add(1, SeqCst);
        true
    }
    fn exit() -> bool {
        EXITS.fetch_add(1, SeqCst);
        true
    }

    #[cfg(target_os = "linux")]
    mod names {
        use super::*;
        use std::ffi::c_void;
        #[unsafe(no_mangle)]
        extern "system" fn ModuleEntry(_handle: *mut c_void) -> bool {
            enter()
        }
        #[unsafe(no_mangle)]
        extern "system" fn ModuleExit() -> bool {
            exit()
        }
    }
    #[cfg(target_os = "macos")]
    mod names {
        use super::*;
        use std::ffi::c_void;
        #[unsafe(no_mangle)]
        extern "system" fn bundleEntry(_bundle: *mut c_void) -> bool {
            enter()
        }
        #[unsafe(no_mangle)]
        extern "system" fn bundleExit() -> bool {
            exit()
        }
    }
    #[cfg(target_os = "windows")]
    mod names {
        use super::*;
        #[unsafe(no_mangle)]
        extern "system" fn InitDll() -> bool {
            enter()
        }
        #[unsafe(no_mangle)]
        extern "system" fn ExitDll() -> bool {
            exit()
        }
    }
}

fn put_cstring(src: &str, dst: &mut [c_char]) {
    for (s, d) in src.bytes().zip(dst.iter_mut()) {
        *d = s as c_char;
    }
    if src.len() < dst.len() {
        dst[src.len()] = 0;
    }
}

struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        // SAFETY: `info` is an out-pointer the host owns for the call.
        let info = unsafe { &mut *info };
        put_cstring("Tutti", &mut info.vendor);
        put_cstring("", &mut info.url);
        put_cstring("", &mut info.email);
        use PFactoryInfo_::FactoryFlags_ as Flag;
        info.flags =
            (Flag::kUnicode | Flag::kClassesDiscardable | Flag::kComponentNonDiscardable) as int32;
        kResultOk
    }
    unsafe fn countClasses(&self) -> i32 {
        1
    }
    unsafe fn getClassInfo(&self, index: i32, info: *mut PClassInfo) -> tresult {
        if index != 0 {
            return kInvalidArgument;
        }
        // SAFETY: `info` is an out-pointer the host owns for the call.
        let info = unsafe { &mut *info };
        info.cid = CID;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
        put_cstring("Audio Module Class", &mut info.category);
        let name = format!(
            "entries={} exits={}",
            ENTRIES.load(SeqCst),
            EXITS.load(SeqCst)
        );
        put_cstring(&name, &mut info.name);
        kResultOk
    }
    unsafe fn createInstance(
        &self,
        _cid: FIDString,
        _iid: FIDString,
        _obj: *mut *mut c_void,
    ) -> tresult {
        kNoInterface
    }
}

/// The VST3 factory.
#[unsafe(no_mangle)]
extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    ComWrapper::new(Factory)
        .to_com_ptr::<IPluginFactory>()
        .map_or(std::ptr::null_mut(), |p| p.into_raw())
}
