//! IAttributeList COM implementation — key/value store for plugin messages.

use crate::guard::Out;
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::sync::Arc;
use tutti_plugin_types::write_utf16_units;
use tutti_rt::PanicTally;

use tutti_rt::Mutex;
use vst3::Steinberg::{
    Vst::{IAttributeList, IAttributeList_::AttrID, IAttributeListTrait, TChar},
    kInternalError, kInvalidArgument, kResultOk, tresult,
};
use vst3::{Class, ComWrapper};

#[derive(Clone, Debug)]
enum AttributeValue {
    Int(i64),
    Float(f64),
    String(Vec<u16>),
    /// Shared, so `getBinary` can keep a value alive after the key is replaced.
    Binary(Arc<[u8]>),
}

pub(crate) struct AttributeList {
    attributes: Mutex<HashMap<String, AttributeValue>>,
    /// The value `getBinary` last handed a pointer to, per key.
    /// `getBinary` returns a pointer with no lifetime and releases the lock, so
    /// a `setBinary` on the same key must not free what the pointer points at.
    /// The SDK states no lifetime; its reference host (`HostAttributeList`)
    /// keeps the bytes until the attribute is next set. This keeps them longer,
    /// until the next `getBinary` of the same key (or the list's drop), which
    /// bounds the hold at one value per key however often a message is reused.
    lent: Mutex<HashMap<String, Arc<[u8]>>>,
    /// Contains a panic in a method the plugin calls.
    panics: PanicTally,
}

impl Class for AttributeList {
    type Interfaces = (IAttributeList,);
}

impl AttributeList {
    pub(crate) fn new(panics: PanicTally) -> ComWrapper<Self> {
        ComWrapper::new(Self {
            attributes: Mutex::new(HashMap::new()),
            lent: Mutex::new(HashMap::new()),
            panics,
        })
    }
}

impl AttributeList {
    /// The list `IInfoListener::setChannelContextInfos` reads: the channel's
    /// name (with its length) and its colour, each where given.
    pub(crate) fn channel_context(
        name: Option<&str>,
        argb: Option<u32>,
        panics: PanicTally,
    ) -> ComWrapper<Self> {
        let list = Self::new(panics);
        {
            let mut attributes = list.attributes.lock();
            if let Some(name) = name {
                let mut units: Vec<u16> = name.encode_utf16().collect();
                attributes.insert(
                    "channel name length".into(),
                    AttributeValue::Int(units.len() as i64),
                );
                units.push(0);
                attributes.insert("channel name".into(), AttributeValue::String(units));
            }
            if let Some(argb) = argb {
                attributes.insert("channel color".into(), AttributeValue::Int(i64::from(argb)));
            }
        }
        list
    }
}

fn key_from_ptr(key: AttrID) -> Option<String> {
    if key.is_null() {
        return None;
    }
    // SAFETY: `key` is non-null (checked above); the ABI passes an `AttrID` that is a NUL-
    // terminated string valid for the call.
    // Strict, not lossy: a key names an attribute, and lossy decoding would give two
    // distinct invalid keys the same name (`U+FFFD`), storing one under the other's. A key
    // that is not UTF-8 names nothing and is refused.
    unsafe { CStr::from_ptr(key).to_str().ok().map(|s| s.to_string()) }
}

impl IAttributeListTrait for AttributeList {
    unsafe fn setInt(&self, id: AttrID, value: i64) -> tresult {
        self.panics.run(kInternalError, || {
            let Some(k) = key_from_ptr(id) else {
                return kInvalidArgument;
            };
            self.attributes.lock().insert(k, AttributeValue::Int(value));
            kResultOk
        })
    }

    unsafe fn getInt(&self, id: AttrID, value: *mut i64) -> tresult {
        // SAFETY: a COM out-parameter: null or valid for this call.
        let value = unsafe { Out::new(value) };
        self.panics.run(kInternalError, || {
            let Some(k) = key_from_ptr(id) else {
                return kInvalidArgument;
            };
            if value.is_null() {
                return kInvalidArgument;
            }
            match self.attributes.lock().get(&k) {
                Some(AttributeValue::Int(v)) => {
                    value.set(*v);
                    kResultOk
                }
                _ => kInvalidArgument,
            }
        })
    }

    unsafe fn setFloat(&self, id: AttrID, value: f64) -> tresult {
        self.panics.run(kInternalError, || {
            let Some(k) = key_from_ptr(id) else {
                return kInvalidArgument;
            };
            self.attributes
                .lock()
                .insert(k, AttributeValue::Float(value));
            kResultOk
        })
    }

    unsafe fn getFloat(&self, id: AttrID, value: *mut f64) -> tresult {
        // SAFETY: a COM out-parameter: null or valid for this call.
        let value = unsafe { Out::new(value) };
        self.panics.run(kInternalError, || {
            let Some(k) = key_from_ptr(id) else {
                return kInvalidArgument;
            };
            if value.is_null() {
                return kInvalidArgument;
            }
            match self.attributes.lock().get(&k) {
                Some(AttributeValue::Float(v)) => {
                    value.set(*v);
                    kResultOk
                }
                _ => kInvalidArgument,
            }
        })
    }

    unsafe fn setString(&self, id: AttrID, string: *const TChar) -> tresult {
        self.panics.run(kInternalError, || {
            let Some(k) = key_from_ptr(id) else {
                return kInvalidArgument;
            };
            if string.is_null() {
                return kInvalidArgument;
            }
            let mut buf = Vec::new();
            let mut ptr = string;
            const MAX_STRING_LEN: usize = 65536;
            while buf.len() < MAX_STRING_LEN {
                // SAFETY: `string` is a non-null NUL-terminated `TChar` string
                // valid for the call, and `ptr` has only advanced past units
                // that were not the terminator.
                let unit = unsafe { *ptr };
                if unit == 0 {
                    break;
                }
                buf.push(unit);
                // SAFETY: `unit` was not the terminator, so the next unit is
                // still inside the string (at worst the terminator itself).
                ptr = unsafe { ptr.add(1) };
            }
            buf.push(0);
            self.attributes
                .lock()
                .insert(k, AttributeValue::String(buf));
            kResultOk
        })
    }

    unsafe fn getString(&self, id: AttrID, string: *mut TChar, size_in_bytes: u32) -> tresult {
        self.panics.run(kInternalError, || {
            if string.is_null() || size_in_bytes == 0 {
                return kInvalidArgument;
            }
            let Some(k) = key_from_ptr(id) else {
                return kInvalidArgument;
            };
            match self.attributes.lock().get(&k) {
                Some(AttributeValue::String(v)) => {
                    // `size_in_bytes` is a byte count the caller may make odd; a
                    // buffer under one `TChar` has no room for a terminator, and
                    // `max_chars - 1` below must not wrap.
                    let max_chars = (size_in_bytes as usize) / std::mem::size_of::<TChar>();
                    if max_chars == 0 {
                        return kInvalidArgument;
                    }
                    // SAFETY: `string` is non-null and the ABI has it valid for writes of
                    // `size_in_bytes` bytes, which is `max_chars` units, for the call.
                    let out = unsafe { std::slice::from_raw_parts_mut(string, max_chars) };
                    // Cut without splitting a surrogate pair, and terminated.
                    write_utf16_units(out, v);
                    kResultOk
                }
                _ => kInvalidArgument,
            }
        })
    }

    unsafe fn setBinary(&self, id: AttrID, data: *const c_void, size_in_bytes: u32) -> tresult {
        self.panics.run(kInternalError, || {
            let Some(k) = key_from_ptr(id) else {
                return kInvalidArgument;
            };
            if data.is_null() {
                return kInvalidArgument;
            }
            // SAFETY: `data` is non-null and the ABI makes it valid for
            // `size_in_bytes` bytes for this call.
            let slice =
                unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size_in_bytes as usize) };
            self.attributes
                .lock()
                .insert(k, AttributeValue::Binary(Arc::from(slice)));
            kResultOk
        })
    }

    /// Returns a borrowed pointer to the stored binary value.
    ///
    /// # Lifetime
    ///
    /// The pointer stays valid until the next `getBinary` of the same key or the
    /// list's drop: the value is kept in `lent` when it is handed out, so a
    /// `setBinary` on the key replaces the attribute and leaves the bytes this
    /// pointer names alone. One value is held per key, so a message reused for
    /// many rounds holds a bounded amount.
    unsafe fn getBinary(
        &self,
        id: AttrID,
        data: *mut *const c_void,
        size_in_bytes: *mut u32,
    ) -> tresult {
        // SAFETY: COM out-parameters: each null or valid for this call.
        let (data, size) = unsafe { (Out::new(data), Out::new(size_in_bytes)) };
        self.panics.run(kInternalError, || {
            let Some(k) = key_from_ptr(id) else {
                return kInvalidArgument;
            };
            // Cloned out of the attribute map, then lent: the map's lock is not
            // held past this statement.
            let value = match self.attributes.lock().get(&k) {
                Some(AttributeValue::Binary(v)) => Some(Arc::clone(v)),
                _ => None,
            };
            match value {
                Some(v) => {
                    self.lent.lock().insert(k, Arc::clone(&v));
                    data.set(v.as_ptr().cast());
                    size.set(v.len() as u32);
                    kResultOk
                }
                None => kInvalidArgument,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use vst3::Steinberg::Vst::IAttributeList;

    fn make_key(s: &str) -> CString {
        CString::new(s).unwrap()
    }

    #[test]
    fn test_attr_set_string_null_value() {
        let attrs = AttributeList::new(tutti_fixtures::panic_tally());
        let ptr = attrs.to_com_ptr::<IAttributeList>().unwrap();
        let key = make_key("test");
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        unsafe {
            let result = ptr.setString(key.as_ptr(), std::ptr::null());
            assert_ne!(result, kResultOk);
        }
    }

    /// Spec: vst3.IAttributeList.setString, vst3.IAttributeList.getString
    #[test]
    fn test_attr_set_get_string_roundtrip() {
        let attrs = AttributeList::new(tutti_fixtures::panic_tally());
        let ptr = attrs.to_com_ptr::<IAttributeList>().unwrap();
        let key = make_key("name");
        let utf16: Vec<u16> = "hello".encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        unsafe {
            let result = ptr.setString(key.as_ptr(), utf16.as_ptr() as *const TChar);
            assert_eq!(result, kResultOk);
        }
        let mut out = [0u16; 32];
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        unsafe {
            let result = ptr.getString(
                key.as_ptr(),
                out.as_mut_ptr() as *mut TChar,
                (out.len() * std::mem::size_of::<TChar>()) as u32,
            );
            assert_eq!(result, kResultOk);
            let expected: Vec<u16> = "hello".encode_utf16().collect();
            assert_eq!(&out[..5], &expected[..]);
        }
    }

    #[test]
    fn test_attr_get_string_truncation_is_nul_terminated() {
        let attrs = AttributeList::new(tutti_fixtures::panic_tally());
        let ptr = attrs.to_com_ptr::<IAttributeList>().unwrap();
        let key = make_key("name");
        // Store "hello" (5 chars + terminator).
        let utf16: Vec<u16> = "hello".encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        unsafe {
            let result = ptr.setString(key.as_ptr(), utf16.as_ptr() as *const TChar);
            assert_eq!(result, kResultOk);
        }
        // Provide a buffer that only fits 3 TChars — forces truncation.
        let mut out = [0xFFFFu16; 3];
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        unsafe {
            let result = ptr.getString(
                key.as_ptr(),
                out.as_mut_ptr() as *mut TChar,
                (out.len() * std::mem::size_of::<TChar>()) as u32,
            );
            assert_eq!(result, kResultOk);
        }
        // First two chars copied, last slot forced to the NUL terminator so the
        // returned buffer is a valid (truncated) C string.
        assert_eq!(out[0], b'h' as u16);
        assert_eq!(out[1], b'e' as u16);
        assert_eq!(out[2], 0);
    }

    #[test]
    fn test_attr_get_string_null_value() {
        let attrs = AttributeList::new(tutti_fixtures::panic_tally());
        let ptr = attrs.to_com_ptr::<IAttributeList>().unwrap();
        let key = make_key("test");
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        unsafe {
            let result = ptr.getString(key.as_ptr(), std::ptr::null_mut(), 10);
            assert_ne!(result, kResultOk);
        }
    }

    #[test]
    fn test_attr_get_string_zero_size() {
        let attrs = AttributeList::new(tutti_fixtures::panic_tally());
        let ptr = attrs.to_com_ptr::<IAttributeList>().unwrap();
        let key = make_key("test");
        let mut out = [0u16; 1];
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        unsafe {
            let result = ptr.getString(key.as_ptr(), out.as_mut_ptr() as *mut TChar, 0);
            assert_ne!(result, kResultOk);
        }
    }

    /// A buffer too small for one `TChar` must be refused, not written through.
    ///
    /// `size_in_bytes` is a BYTE count on this boundary, so a caller may legally
    /// pass an odd one. `1` clears the `size_in_bytes == 0` guard and then
    /// divides to `max_chars == 0`, at which point the truncation terminator
    /// wrote `*string.add(max_chars - 1)` — `0usize - 1` wraps to `usize::MAX`,
    /// so the write lands through a wild pointer. Release builds wrap silently.
    ///
    /// The stored value must be longer than the buffer, or the truncation branch
    /// is never reached and the test passes without exercising anything.
    #[test]
    fn an_undersized_buffer_is_refused_rather_than_written_through() {
        let attrs = AttributeList::new(tutti_fixtures::panic_tally());
        let ptr = attrs.to_com_ptr::<IAttributeList>().unwrap();
        let key = make_key("name");
        let utf16: Vec<u16> = "hello".encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        unsafe {
            assert_eq!(
                ptr.setString(key.as_ptr(), utf16.as_ptr() as *const TChar),
                kResultOk
            );
        }

        // A canary each side of the one-element buffer: an out-of-bounds write
        // would be caught by the guard page or by ASan, but on a normal build
        // the observable damage is a neighbouring slot, so check them.
        let mut buf = [0xFFFFu16; 3];
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        let result = unsafe {
            // Point at the middle element and claim ONE byte — half a TChar.
            ptr.getString(
                key.as_ptr(),
                buf.as_mut_ptr().add(1) as *mut TChar,
                1, // odd, sub-TChar: legal to pass, impossible to satisfy
            )
        };

        assert_ne!(
            result, kResultOk,
            "a buffer that cannot hold one TChar must be rejected"
        );
        assert_eq!(
            buf,
            [0xFFFF, 0xFFFF, 0xFFFF],
            "getString wrote into a buffer it had declared too small"
        );
    }

    /// A string longer than the 65536-unit cap is cut at the cap and still
    /// terminated, and a short one is stored whole.
    #[test]
    fn test_attr_set_string_max_length_cap() {
        let attrs = AttributeList::new(tutti_fixtures::panic_tally());
        let ptr = attrs.to_com_ptr::<IAttributeList>().unwrap();
        let key = make_key("long");
        let mut utf16: Vec<u16> = vec![0x41; 70_000];
        utf16.push(0);
        // SAFETY: the test calls a COM method on a live object it owns, with arguments valid
        // for the call.
        unsafe {
            let result = ptr.setString(key.as_ptr(), utf16.as_ptr() as *const TChar);
            assert_eq!(result, kResultOk);
        }
        let stored = attrs.attributes.lock();
        match stored.get("long") {
            Some(AttributeValue::String(v)) => {
                assert_eq!(v.len(), 65_536 + 1, "cut at the cap, plus the terminator");
                assert_eq!(v.last(), Some(&0));
            }
            other => panic!("Expected String, got {:?}", other),
        }
    }

    /// **A pointer `getBinary` returned stays readable after the key is set
    /// again.** The lock is released on return, so the pointer names storage
    /// that `setBinary` does not drop: a plugin that reads it after the sender
    /// reuses the message reads live memory.
    ///
    /// The lifetime is observed through a `Weak` of the stored buffer, not by
    /// reading freed memory: the buffer must still be alive after the key is
    /// replaced.
    #[test]
    fn a_binary_pointer_outlives_its_replacement() {
        let attrs = AttributeList::new(tutti_fixtures::panic_tally());
        let ptr = attrs.to_com_ptr::<IAttributeList>().unwrap();
        let key = make_key("blob");
        let first = [1u8, 2, 3, 4];
        let mut data: *const c_void = std::ptr::null();
        let mut size = 0u32;
        // SAFETY: the test calls COM methods on a live object it owns, with arguments valid
        // for each call.
        unsafe {
            assert_eq!(
                ptr.setBinary(key.as_ptr(), first.as_ptr().cast(), 4),
                kResultOk
            );
            assert_eq!(ptr.getBinary(key.as_ptr(), &mut data, &mut size), kResultOk);
        }
        let weak = match attrs.attributes.lock().get("blob") {
            Some(AttributeValue::Binary(v)) => Arc::downgrade(v),
            other => panic!("expected Binary, got {other:?}"),
        };
        // SAFETY: as above.
        unsafe {
            let second = [9u8; 4096];
            assert_eq!(
                ptr.setBinary(key.as_ptr(), second.as_ptr().cast(), 4096),
                kResultOk
            );
        }
        assert!(weak.upgrade().is_some(), "the lent buffer outlives its key");
        // SAFETY: the buffer is alive (just asserted), held by `lent`.
        unsafe {
            assert_eq!(
                std::slice::from_raw_parts(data.cast::<u8>(), size as usize),
                &first
            );
        }
        assert_eq!(attrs.lent.lock().len(), 1, "one value lent");
        // Rounds of set and get on the key hold one value, not one per round.
        // SAFETY: as above.
        unsafe {
            for round in 0..1000u32 {
                let bytes = round.to_le_bytes();
                assert_eq!(
                    ptr.setBinary(key.as_ptr(), bytes.as_ptr().cast(), 4),
                    kResultOk
                );
                let (mut again, mut n) = (std::ptr::null(), 0u32);
                assert_eq!(ptr.getBinary(key.as_ptr(), &mut again, &mut n), kResultOk);
            }
        }
        assert_eq!(attrs.lent.lock().len(), 1, "bounded: one value per key");
        assert!(
            weak.upgrade().is_none(),
            "the first buffer went at the next get"
        );
    }

    /// A channel context carries the name, its length and the colour under the
    /// keys `ivstchannelcontextinfo.h` names.
    ///
    /// Spec: vst3.IInfoListener.setChannelContextInfos
    #[test]
    fn a_channel_context_is_read_under_the_sdks_keys() {
        use vst3::Steinberg::Vst::ChannelContext::{
            kChannelColorKey, kChannelNameKey, kChannelNameLengthKey,
        };
        let list = AttributeList::channel_context(
            Some("Lead"),
            Some(0xFF11_2233),
            tutti_fixtures::panic_tally(),
        );
        let ptr = list.to_com_ptr::<IAttributeList>().unwrap();
        let mut name = [0u16; 16];
        let (mut length, mut color) = (0i64, 0i64);
        // SAFETY: the test calls COM methods on a live object it owns, with
        // arguments valid for the call.
        unsafe {
            assert_eq!(
                ptr.getString(
                    kChannelNameKey,
                    name.as_mut_ptr() as *mut TChar,
                    std::mem::size_of_val(&name) as u32
                ),
                kResultOk
            );
            assert_eq!(ptr.getInt(kChannelNameLengthKey, &mut length), kResultOk);
            assert_eq!(ptr.getInt(kChannelColorKey, &mut color), kResultOk);
        }
        assert_eq!(String::from_utf16(&name[..4]).unwrap(), "Lead");
        assert_eq!((name[4], length, color), (0, 4, 0xFF11_2233));
    }
}
