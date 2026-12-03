//! All-zero VST3 SDK records, for a test to fill in as a C host writes
//! `Event e = {};`.

use vst3::Steinberg::Vst::{Event, ProcessContext};

mod sealed {
    pub trait Sealed {}
}

/// An SDK struct whose all-zero bit pattern is a valid value: plain integers,
/// floats, arrays of them, raw pointers and unions of those.
///
/// Sealed: only the records listed here implement it.
pub trait SdkRecord: sealed::Sealed + Sized {}

impl sealed::Sealed for Event {}
impl SdkRecord for Event {}
impl sealed::Sealed for ProcessContext {}
impl SdkRecord for ProcessContext {}

/// The all-zero value of an SDK record.
#[must_use]
#[allow(
    unsafe_code,
    reason = "all-zero bytes is valid for every `SdkRecord`; see the trait"
)]
pub fn sdk_zeroed<T: SdkRecord>() -> T {
    // SAFETY: `SdkRecord` is implemented only for the records above, each made
    // of integers, floats, arrays of them, raw pointers and unions of those, for
    // which all-zero bytes is a valid value.
    unsafe { std::mem::zeroed() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(
        unsafe_code,
        reason = "reads the bytes of a record `mem::zeroed` just built"
    )]
    fn all_zero<T: SdkRecord>() -> bool {
        let record = sdk_zeroed::<T>();
        // SAFETY: reads the record's own bytes; `T` is an SDK record of plain data.
        let bytes =
            unsafe { std::slice::from_raw_parts((&raw const record).cast::<u8>(), size_of::<T>()) };
        bytes.iter().all(|b| *b == 0)
    }

    /// `SdkRecord`'s invariant: the value `sdk_zeroed` returns is all-zero bytes.
    #[test]
    fn a_zeroed_sdk_record_is_all_zero_bytes() {
        assert!(all_zero::<Event>());
        assert!(all_zero::<ProcessContext>());
    }
}
