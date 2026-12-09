//! All-zero VST3 SDK records, for a test to fill in as a C host writes
//! `Event e = {};`, and the plugin's side of the host's COM lists.

use vst3::Steinberg::Vst::{
    Event, IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait,
    ProcessContext,
};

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

/// The plugin's `addParameterData` for `id` on the host's output
/// `IParameterChanges`: the queue filed under it (or a new one) and the index
/// it was filed under, `None` for a null queue (the index left at -1).
#[allow(
    unsafe_code,
    reason = "the plugin's COM calls on a live host object, with valid arguments"
)]
pub fn plugin_queue(
    list: vst3::ComRef<'_, IParameterChanges>,
    id: u32,
) -> (Option<vst3::ComRef<'_, IParamValueQueue>>, i32) {
    let mut index = -1;
    // SAFETY: `list` is a live host object, `id` and `index` are valid for the call.
    let queue = unsafe { list.addParameterData(&id, &mut index) };
    // SAFETY: a non-null queue the host returned is live while `list` is.
    (unsafe { vst3::ComRef::from_raw(queue) }, index)
}

/// What a plugin does to the host's output `IParameterChanges` to emit one
/// point: [`plugin_queue`] for `id`, then `addPoint` with the plugin's own
/// `stamp` and `value`, neither checked. `true` when the host handed a queue
/// and kept the point.
#[allow(
    unsafe_code,
    reason = "the plugin's COM calls on a live host object, with valid arguments"
)]
pub fn plugin_emits_point(
    list: vst3::ComRef<'_, IParameterChanges>,
    id: u32,
    stamp: i32,
    value: f64,
) -> bool {
    let Some(queue) = plugin_queue(list, id).0 else {
        return false;
    };
    let mut at = -1;
    // SAFETY: `queue` is live and `at` is valid for the call.
    unsafe { queue.addPoint(stamp, value, &mut at) == vst3::Steinberg::kResultOk }
}
