//! The AU shell: the shared plugin as an Audio Unit (AUv2 plug-in interface),
//! registered in-process.
//!
//! An AU shell differs from the others in what the platform forces:
//!
//! - **No bundle.** [`register_au`] hands AudioToolbox a factory
//!   (`AudioComponentRegister`), and the component is then visible to
//!   `AudioComponentFindNext` and `AudioComponentInstanceNew` in this process
//!   and no other. The factory is also exported as `TuttiSharedAuFactory`, the
//!   entry a `.component` bundle's `factoryFunction` would name.
//! - **Parameters are `f32` in plain units.** `level`, `aux` and `mode` are
//!   declared `0..1` (so a host's normalized value and the plain one are the
//!   same number); `tone` is declared in Hertz, `20..20000`, and the shell maps
//!   it onto the core's decreasing curve (`core::tone_plain`).
//! - **State is a `ClassInfo` property list**, which carries the core's blob as
//!   its `data` entry, verbatim. A state that selects `NOTICE_DOCUMENT_STATE`
//!   also declares `kAudioUnitProperty_ClassInfoFromDocument` (id 50, global,
//!   writable): a read answers the same plist plus a `document` entry (1, or 2
//!   once the last restore came through property 50) and a write restores through
//!   the same checks as `ClassInfo`. Without the notice, id 50 is an invalid
//!   property, as it is on every Apple unit measured; a plain `ClassInfo` read
//!   has no `document` entry.
//! - **Automation arrives from the pre-render notify**: the host schedules each
//!   point with `AudioUnitScheduleParameters` (selector `0x11`), from inside the
//!   render, before the unit's own render runs. The shell implements the render
//!   notifications itself (an AU does: AudioToolbox has no say in a v2 unit's
//!   `Render`).
//! - **MIDI is a `MusicDevice` call**: `MusicDeviceMIDIEvent` (MIDI 1.0 bytes)
//!   and `MusicDeviceMIDIEventList` (UMP). The unit declares
//!   `kAudioUnitProperty_AudioUnitMIDIProtocol` = MIDI 2.0, so a host that reads
//!   it sends UMP, and a host that does not still has the byte call.
//! - **The transport is pulled**, once per render, through the host callbacks
//!   the host wrote (`kAudioUnitProperty_HostCallbacks`).
//! - **Latency and tail are in seconds.** The tail is the largest figure whose
//!   ceiling at the unit's rate is the core's frame count (a host rounds a tail
//!   up), and the infinite marker is `+inf`.
//! - **Audio is `f32`**: an AUv2 unit has no 64-bit render.
//! - **Pushed audio.** `AudioUnitProcess` (in place) and `AudioUnitProcessMultiple`
//!   (one input list, one output list) render the host's buffers without pulling
//!   an input.
//! - **Offline render and element names.** `kAudioUnitProperty_OfflineRender` is
//!   kept and read back. Each stream element's name is a heap `CFString` the
//!   instance owns and hands out under the Copy rule.
//! - **Factory presets.** `kAudioUnitProperty_FactoryPresets` lists the programs of
//!   `core::PROGRAM_LIST` as presets `0`, `1` and `2`, and
//!   `kAudioUnitProperty_PresentPreset` reads and selects one.
//! - **No notice, no gesture, no editor**: the shell does not read the notice
//!   byte as a report (AudioToolbox coalesces the changes of a gesture), and
//!   offers no Cocoa view. A `ClassInfo` load that changes the selected controller
//!   table (core, "Controller tables") replaces the mapping table and calls every
//!   listener of `kAudioUnitProperty_AllParameterMIDIMappings`.
//!
//! Every `extern "C"` entry runs under [`guard`]: a panic must not unwind into
//! AudioToolbox.

#![allow(clippy::missing_safety_doc)]

use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use core_foundation::array::CFArrayCreate;
use core_foundation::base::{CFGetTypeID, CFRetain, TCFType};
use core_foundation::data::{CFData, CFDataGetTypeID};
use core_foundation::dictionary::{CFDictionary, CFDictionaryGetValue};
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use coreaudio_sys as sys;

use crate::core::{self, Core, Dsp, Ev, MAX_CHANNELS, Transport};

/// The component type: a music effect (audio through, MIDI in).
pub const AU_TYPE: [u8; 4] = *b"aumf";
/// The component subtype.
pub const AU_SUBTYPE: [u8; 4] = *b"Tshp";
/// The component manufacturer.
pub const AU_MANUFACTURER: [u8; 4] = *b"Tutt";
/// The name the component registers under: `manufacturer: plugin`, the form a
/// host splits into vendor and name.
pub const AU_NAME: &str = "Tutti: Shared Test Plugin";
/// The version, `major << 16 | minor << 8 | bugfix`.
pub const AU_VERSION: u32 = 0x0001_0000;
/// The text of the unit's `PluginId`: `au.<type>.<subtype>.<manufacturer>`.
pub const AU_ID: &str = "au.aumf.Tshp.Tutt";

/// The parameters of `ParametersForOverview`: the unit's headline controls.
const OVERVIEW: [u32; 2] = [core::LEVEL, core::TONE];

/// `kAudioUnitProperty_AllParameterMIDIMappings`, which `coreaudio-sys` does not
/// export.
const PROPERTY_ALL_PARAMETER_MIDI_MAPPINGS: u32 = 41;

/// `kAudioUnitProperty_AddParameterMIDIMapping` and
/// `kAudioUnitProperty_RemoveParameterMIDIMapping`.
const PROPERTY_ADD_PARAMETER_MIDI_MAPPING: u32 = 42;
const PROPERTY_REMOVE_PARAMETER_MIDI_MAPPING: u32 = 43;
/// `kAudioUnitProperty_ClassInfoFromDocument`, absent from the generated bindings.
const PROPERTY_CLASS_INFO_FROM_DOCUMENT: u32 = 50;

/// Apple's `AUParameterMIDIMapping`: 32 bytes, align 4.
#[repr(C)]
#[derive(Clone, Copy)]
struct MidiMapping {
    scope: u32,
    element: u32,
    parameter_id: u32,
    flags: u32,
    sub_range_min: f32,
    sub_range_max: f32,
    status: u8,
    data1: u8,
    /// `reserved1`, `reserved2` and `reserved3`, which must be zero.
    reserved: [u8; 6],
}
const _: () = assert!(std::mem::size_of::<MidiMapping>() == 32);

impl MidiMapping {
    /// The entry the unit declares for the controller table the state selected
    /// (core, "Controller tables"): Control Change on channel 0 drives the
    /// table's parameter.
    fn declared(core: &Core) -> Self {
        let (controller, parameter_id) = core.midi_table();
        Self {
            scope: sys::kAudioUnitScope_Global,
            element: 0,
            parameter_id,
            flags: 0,
            sub_range_min: 0.0,
            sub_range_max: 0.0,
            status: 0xB0,
            data1: controller,
            reserved: [0; 6],
        }
    }

    /// Whether both name the same `(scope, element, parameter_id)`: the unit
    /// keeps one mapping per such triple.
    fn same_parameter(&self, other: &Self) -> bool {
        (self.scope, self.element, self.parameter_id)
            == (other.scope, other.element, other.parameter_id)
    }
}

/// `AudioUnitParameterNameInfo` as `ParameterClumpName` and `kAudioUnitProperty_ParameterIDName`
/// read it: the id in (and the desired length, for `kAudioUnitProperty_ParameterIDName`), the name
/// out (`{ UInt32; SInt32; CFStringRef }`, 16 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct NameInfo {
    id: u32,
    length: i32,
    name: sys::CFStringRef,
}

/// The factory presets the unit lists (`core::PROGRAM_LIST`), numbered `0`, `1` and `2`: the bare
/// `AUPreset` structs a `kAudioUnitProperty_FactoryPresets` array points at, and the strings
/// their names are.
struct FactoryPresets {
    _names: [CFString; 3],
    presets: [sys::AUPreset; 3],
}

// SAFETY: built once and never changed; a `CFString` is immutable and thread-safe, and each
// struct holds a pointer to one of the strings kept beside it.
unsafe impl Send for FactoryPresets {}
// SAFETY: as `Send`: nothing is written after construction.
unsafe impl Sync for FactoryPresets {}

fn factory_presets() -> &'static FactoryPresets {
    static PRESETS: OnceLock<FactoryPresets> = OnceLock::new();
    PRESETS.get_or_init(|| {
        let names = core::PROGRAM_LIST.2.map(CFString::new);
        let presets = std::array::from_fn(|i| sys::AUPreset {
            presetNumber: i as i32,
            presetName: names[i].as_concrete_TypeRef() as sys::CFStringRef,
        });
        FactoryPresets {
            _names: names,
            presets,
        }
    })
}

/// Channels the unit's one bus has a side.
const CHANNELS: usize = 2;
const _: () = assert!(CHANNELS <= MAX_CHANNELS);
/// Render notifications a unit keeps.
const MAX_NOTIFY: usize = 4;

// Selectors, `AUComponent.h` and `MusicDevice.h`.
const SEL_INITIALIZE: i16 = 0x0001;
const SEL_UNINITIALIZE: i16 = 0x0002;
const SEL_GET_PROPERTY_INFO: i16 = 0x0003;
const SEL_GET_PROPERTY: i16 = 0x0004;
const SEL_SET_PROPERTY: i16 = 0x0005;
const SEL_GET_PARAMETER: i16 = 0x0006;
const SEL_SET_PARAMETER: i16 = 0x0007;
const SEL_RESET: i16 = 0x0009;
const SEL_ADD_PROP_LISTENER: i16 = 0x000A;
const SEL_REMOVE_PROP_LISTENER: i16 = 0x000B;
const SEL_RENDER: i16 = 0x000E;
const SEL_ADD_RENDER_NOTIFY: i16 = 0x000F;
const SEL_REMOVE_RENDER_NOTIFY: i16 = 0x0010;
const SEL_SCHEDULE_PARAMETERS: i16 = 0x0011;
const SEL_REMOVE_PROP_LISTENER_UD: i16 = 0x0012;
const SEL_PROCESS: i16 = 0x0014;
const SEL_PROCESS_MULTIPLE: i16 = 0x0015;
const SEL_MIDI_EVENT: i16 = 0x0101;
const SEL_SYSEX: i16 = 0x0102;
const SEL_MIDI_EVENT_LIST: i16 = 0x0107;

// OSStatus values, `AUComponent.h`.
const ERR_UNINITIALIZED: sys::OSStatus = -10867;
const ERR_FORMAT_NOT_SUPPORTED: sys::OSStatus = -10868;
const ERR_TOO_MANY_FRAMES: sys::OSStatus = -10874;
const ERR_INITIALIZED: sys::OSStatus = -10876;
const ERR_INVALID_PROPERTY: sys::OSStatus = -10879;
const ERR_INVALID_PARAMETER: sys::OSStatus = -10878;
const ERR_INVALID_PROPERTY_VALUE: sys::OSStatus = -10851;
const ERR_INVALID_ELEMENT: sys::OSStatus = -10877;
const ERR_INVALID_SCOPE: sys::OSStatus = -10866;
const ERR_PARAM: sys::OSStatus = -50;

/// `kMIDIProtocol_2_0`.
const MIDI_PROTOCOL_2_0: i32 = 2;

type RenderProc = unsafe extern "C" fn(
    *mut c_void,
    *mut u32,
    *const sys::AudioTimeStamp,
    u32,
    u32,
    *mut sys::AudioBufferList,
) -> sys::OSStatus;
type ListenerProc = unsafe extern "C" fn(*mut c_void, sys::AudioUnit, u32, u32, u32);
type Method = Option<unsafe extern "C" fn() -> sys::OSStatus>;

unsafe extern "C" {
    /// `AudioComponentRegister` (`AudioComponent.h`): not in `coreaudio-sys`.
    fn AudioComponentRegister(
        desc: *const sys::AudioComponentDescription,
        name: sys::CFStringRef,
        version: u32,
        factory: unsafe extern "C" fn(
            *const sys::AudioComponentDescription,
        ) -> *mut PlugInInterface,
    ) -> sys::AudioComponent;
}

/// `AudioComponentPlugInInterface`; AudioToolbox reads it by offset.
#[derive(Debug)]
#[repr(C)]
pub struct PlugInInterface {
    open: Option<unsafe extern "C" fn(*mut c_void, sys::AudioComponentInstance) -> sys::OSStatus>,
    close: Option<unsafe extern "C" fn(*mut c_void) -> sys::OSStatus>,
    lookup: Option<unsafe extern "C" fn(i16) -> Method>,
    reserved: *mut c_void,
}

/// `HostCallbackInfo` (`AudioUnitProperties.h`), as the host writes it.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(clippy::type_complexity)]
struct HostCallbacks {
    user_data: *mut c_void,
    beat_and_tempo: Option<unsafe extern "C" fn(*mut c_void, *mut f64, *mut f64) -> sys::OSStatus>,
    musical_time: *mut c_void,
    transport_state: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut u8,
            *mut u8,
            *mut f64,
            *mut u8,
            *mut f64,
            *mut f64,
        ) -> sys::OSStatus,
    >,
    transport_state2: *mut c_void,
}

/// The heap the render reads, built at `Initialize`: the input bus's scratch
/// (what the host's input callback fills), the output bus's own (for a host
/// that hands no memory) and the `AudioBufferList` over the input.
struct Buffers {
    input: [Vec<f32>; CHANNELS],
    /// What a pull on the second input bus is answered into, so its answer never
    /// touches the block's input.
    second: [Vec<f32>; CHANNELS],
    output: [Vec<f32>; CHANNELS],
    /// Backing of an `AudioBufferList` of `CHANNELS` buffers.
    list: Vec<u64>,
}

impl Buffers {
    fn new(frames: usize) -> Self {
        Self {
            input: std::array::from_fn(|_| vec![0.0; frames.max(1)]),
            second: std::array::from_fn(|_| vec![0.0; frames.max(1)]),
            output: std::array::from_fn(|_| vec![0.0; frames.max(1)]),
            list: vec![0; 2 + 2 * CHANNELS],
        }
    }
}

/// What the control side holds. Never locked across a call out.
struct Ctl {
    rate: f64,
    max_frames: u32,
    initialized: bool,
    input: Option<(RenderProc, *mut c_void)>,
    host: Option<HostCallbacks>,
    notify: [Option<(RenderProc, *mut c_void)>; MAX_NOTIFY],
    listeners: Vec<(u32, ListenerProc, *mut c_void)>,
    /// The component instance the listeners are told of.
    unit: sys::AudioUnit,
    buffers: Option<Buffers>,
    /// `kAudioUnitProperty_OfflineRender`: kept and read back, never acted on.
    offline: u32,
    /// The unit's mapping table: its declared entry until the host writes
    /// another, one entry per parameter.
    mappings: Vec<MidiMapping>,
}

/// What one render copies out of [`Ctl`] before it calls anything.
#[derive(Clone, Copy)]
struct Frame {
    initialized: bool,
    max_frames: u32,
    input: Option<(RenderProc, *mut c_void)>,
    host: Option<HostCallbacks>,
    notify: [Option<(RenderProc, *mut c_void)>; MAX_NOTIFY],
    list: *mut sys::AudioBufferList,
    input_ch: [*mut f32; CHANNELS],
    second_ch: [*mut f32; CHANNELS],
    output_ch: [*mut f32; CHANNELS],
}

/// One instance. The interface is the first field: AudioToolbox passes the
/// pointer it got from the factory back as the `self` of every method.
#[repr(C)]
struct Instance {
    interface: PlugInInterface,
    core: Arc<Core>,
    dsp: Mutex<Dsp>,
    ctl: Mutex<Ctl>,
    /// The input and output element's names. Each is a heap `CFString` the
    /// instance owns for its life, so a read hands out a retained reference and
    /// the retain count shows whether the host gave it back.
    names: [CFString; 2],
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Instance {
    fn frame(&self) -> Frame {
        let mut ctl = lock(&self.ctl);
        let mut frame = Frame {
            initialized: ctl.initialized,
            max_frames: ctl.max_frames,
            input: ctl.input,
            host: ctl.host,
            notify: ctl.notify,
            list: std::ptr::null_mut(),
            input_ch: [std::ptr::null_mut(); CHANNELS],
            second_ch: [std::ptr::null_mut(); CHANNELS],
            output_ch: [std::ptr::null_mut(); CHANNELS],
        };
        if let Some(b) = ctl.buffers.as_mut() {
            frame.list = b.list.as_mut_ptr().cast();
            for c in 0..CHANNELS {
                frame.input_ch[c] = b.input[c].as_mut_ptr();
                frame.second_ch[c] = b.second[c].as_mut_ptr();
                frame.output_ch[c] = b.output[c].as_mut_ptr();
            }
        }
        frame
    }
}

unsafe fn inst<'a>(self_: *mut c_void) -> &'a Instance {
    // SAFETY: `self_` is the pointer `factory` returned: a live `Instance`
    // until `close`.
    unsafe { &*(self_ as *const Instance) }
}

/// Runs an entry under the panic guard.
fn guard(f: impl FnOnce() -> sys::OSStatus) -> sys::OSStatus {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(ERR_PARAM)
}

// ------------------------------------------------------------ parameters

/// The plain (declared) value of parameter `id` for the core's value.
fn to_plain(id: u32, normalized: f64) -> f32 {
    match id {
        core::TONE => core::tone_plain(normalized) as f32,
        // `mode` is an indexed parameter: its plain value is the position.
        core::MODE => (normalized * f64::from(core::MODES - 1)) as f32,
        _ => normalized as f32,
    }
}

/// The core's value of parameter `id` for a plain one.
fn to_normalized(id: u32, plain: f32) -> f64 {
    match id {
        core::TONE => core::tone_normalized(f64::from(plain)),
        core::MODE => f64::from(plain) / f64::from(core::MODES - 1),
        _ => f64::from(plain),
    }
}

fn parameter_info(id: u32) -> sys::AudioUnitParameterInfo {
    // SAFETY: an all-zero `AudioUnitParameterInfo` is valid (no name string, no
    // flags).
    let mut info: sys::AudioUnitParameterInfo = unsafe { std::mem::zeroed() };
    let name = core::NAMES[id as usize];
    for (dst, &src) in info.name.iter_mut().zip(name.as_bytes()) {
        *dst = src as std::os::raw::c_char;
    }
    info.flags = sys::kAudioUnitParameterFlag_IsReadable;
    if id != core::METER {
        info.flags |= sys::kAudioUnitParameterFlag_IsWritable;
    }
    if id != core::TONE && id != core::METER {
        // `level` and `aux` take a ramp; `tone`'s value is not linear in its
        // plain units, so it takes none.
        info.flags |= sys::kAudioUnitParameterFlag_CanRamp;
    }
    let default = core::default_of(id).expect("a listed id");
    if id == core::TONE {
        info.unit = sys::kAudioUnitParameterUnit_Hertz;
        info.minValue = core::TONE_PLAIN_MIN as f32;
        info.maxValue = core::TONE_PLAIN_MAX as f32;
    } else if id == core::MODE {
        // The five positions, indexed: `0..=4`.
        info.unit = sys::kAudioUnitParameterUnit_Indexed;
        info.minValue = 0.0;
        info.maxValue = (core::MODES - 1) as f32;
    } else {
        info.unit = sys::kAudioUnitParameterUnit_Generic;
        info.minValue = 0.0;
        info.maxValue = 1.0;
    }
    if id == core::AUX {
        // `aux` is in the clump `Filter` (`ParameterClumpName`).
        info.flags |= sys::kAudioUnitParameterFlag_HasClump;
        info.clumpID = core::AUX_UNIT as u32;
    }
    info.defaultValue = to_plain(id, default);
    info
}

// ------------------------------------------------------------ properties

unsafe fn write_property<T>(data: *mut c_void, io_size: *mut u32, value: T) -> sys::OSStatus {
    let need = std::mem::size_of::<T>() as u32;
    if io_size.is_null() {
        return ERR_PARAM;
    }
    // SAFETY: `io_size` is non-null and the host's.
    if unsafe { *io_size } < need || data.is_null() {
        return ERR_INVALID_PROPERTY_VALUE;
    }
    // SAFETY: `data` holds `*io_size >= need` writable bytes.
    unsafe {
        std::ptr::write_unaligned(data.cast::<T>(), value);
        *io_size = need;
    }
    0
}

/// Writes `table` as the property's bytes, which may be none.
unsafe fn write_table(
    data: *mut c_void,
    io_size: *mut u32,
    table: &[MidiMapping],
) -> sys::OSStatus {
    let need = std::mem::size_of_val(table) as u32;
    if io_size.is_null() {
        return ERR_PARAM;
    }
    // SAFETY: `io_size` is non-null and the host's.
    if unsafe { *io_size } < need || (data.is_null() && need > 0) {
        return ERR_INVALID_PROPERTY_VALUE;
    }
    for (n, entry) in table.iter().enumerate() {
        // SAFETY: `data` holds `*io_size >= need` writable bytes, entry `n` of them.
        unsafe { std::ptr::write_unaligned(data.cast::<MidiMapping>().add(n), *entry) };
    }
    // SAFETY: `io_size` is non-null and the host's.
    unsafe { *io_size = need };
    0
}

/// The entries of a mapping write: whole records, at least one.
unsafe fn read_table(data: *const c_void, size: u32) -> Option<Vec<MidiMapping>> {
    let each = std::mem::size_of::<MidiMapping>();
    if data.is_null() || size == 0 || !(size as usize).is_multiple_of(each) {
        return None;
    }
    Some(
        (0..size as usize / each)
            // SAFETY: `data` holds `size` readable bytes, a whole number of records.
            .map(|n| unsafe { std::ptr::read_unaligned(data.cast::<MidiMapping>().add(n)) })
            .collect(),
    )
}

unsafe fn read_property<T: Copy>(data: *const c_void, size: u32) -> Option<T> {
    if data.is_null() || (size as usize) < std::mem::size_of::<T>() {
        return None;
    }
    // SAFETY: `data` holds `size >= size_of::<T>()` readable bytes.
    Some(unsafe { std::ptr::read_unaligned(data.cast::<T>()) })
}

fn is_stream_scope(scope: u32) -> bool {
    scope == sys::kAudioUnitScope_Input || scope == sys::kAudioUnitScope_Output
}

fn asbd(rate: f64) -> sys::AudioStreamBasicDescription {
    sys::AudioStreamBasicDescription {
        mSampleRate: rate,
        mFormatID: sys::kAudioFormatLinearPCM,
        mFormatFlags: sys::kAudioFormatFlagIsFloat
            | sys::kAudioFormatFlagIsPacked
            | sys::kAudioFormatFlagIsNonInterleaved,
        mBytesPerPacket: 4,
        mFramesPerPacket: 1,
        mBytesPerFrame: 4,
        mChannelsPerFrame: CHANNELS as u32,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

/// A tail in seconds: the largest figure whose ceiling, at `rate`, is `frames`
/// (a host rounds a tail up to frames, and `frames / rate` can land a hair
/// above). `u32::MAX` is the infinite marker, `+inf`.
fn tail_seconds(frames: u32, rate: f64) -> f64 {
    if frames == u32::MAX {
        return f64::INFINITY;
    }
    if rate <= 0.0 {
        return 0.0;
    }
    let mut seconds = f64::from(frames) / rate;
    // The quotient is within an ulp or two of the figure; step down until the
    // product stops rounding up past it.
    for _ in 0..4 {
        if (seconds * rate).ceil() <= f64::from(frames) {
            break;
        }
        seconds = seconds.next_down();
    }
    seconds
}

/// What a property is: its size and whether it may be written.
fn property_shape(
    i: &Instance,
    id: u32,
    scope: u32,
    elem: u32,
) -> Result<(u32, bool), sys::OSStatus> {
    let global = scope == sys::kAudioUnitScope_Global;
    Ok(match id {
        x if x == sys::kAudioUnitProperty_StreamFormat => {
            if !is_stream_scope(scope) {
                return Err(ERR_INVALID_SCOPE);
            }
            if elem != 0 {
                return Err(ERR_INVALID_ELEMENT);
            }
            (
                std::mem::size_of::<sys::AudioStreamBasicDescription>() as u32,
                true,
            )
        }
        x if x == sys::kAudioUnitProperty_ElementCount => (4, false),
        x if x == sys::kAudioUnitProperty_MaximumFramesPerSlice => (4, true),
        x if x == sys::kAudioUnitProperty_Latency || x == sys::kAudioUnitProperty_TailTime => {
            (8, false)
        }
        x if x == sys::kAudioUnitProperty_PresentationLatency => (8, true),
        x if x == sys::kAudioUnitProperty_BypassEffect => (4, true),
        x if x == sys::kAudioUnitProperty_SupportedNumChannels && global => {
            (std::mem::size_of::<sys::AUChannelInfo>() as u32, false)
        }
        x if x == sys::kAudioUnitProperty_ParameterList => {
            (if global { core::PARAMS * 4 } else { 0 }, false)
        }
        x if x == sys::kAudioUnitProperty_ParameterInfo => {
            if !global || elem >= core::PARAMS {
                return Err(ERR_INVALID_PARAMETER);
            }
            (
                std::mem::size_of::<sys::AudioUnitParameterInfo>() as u32,
                false,
            )
        }
        x if (x == sys::kAudioUnitProperty_ParameterClumpName
            || x == sys::kAudioUnitProperty_ParameterIDName)
            && global =>
        {
            (std::mem::size_of::<NameInfo>() as u32, false)
        }
        x if x == sys::kAudioUnitProperty_ParametersForOverview && global => (
            (OVERVIEW.len() * std::mem::size_of::<sys::AudioUnitParameter>()) as u32,
            false,
        ),
        x if x == PROPERTY_ALL_PARAMETER_MIDI_MAPPINGS && global => (
            (lock(&i.ctl).mappings.len() * std::mem::size_of::<MidiMapping>()) as u32,
            true,
        ),
        x if (x == PROPERTY_ADD_PARAMETER_MIDI_MAPPING
            || x == PROPERTY_REMOVE_PARAMETER_MIDI_MAPPING)
            && global =>
        {
            (std::mem::size_of::<MidiMapping>() as u32, true)
        }
        x if x == sys::kAudioUnitProperty_ClassInfo && global => {
            (std::mem::size_of::<sys::CFPropertyListRef>() as u32, true)
        }
        x if x == PROPERTY_CLASS_INFO_FROM_DOCUMENT
            && global
            && i.core.notice() == core::NOTICE_DOCUMENT_STATE =>
        {
            (std::mem::size_of::<sys::CFPropertyListRef>() as u32, true)
        }
        x if x == sys::kAudioUnitProperty_SetRenderCallback => (
            std::mem::size_of::<sys::AURenderCallbackStruct>() as u32,
            true,
        ),
        x if x == sys::kAudioUnitProperty_HostCallbacks => {
            (std::mem::size_of::<HostCallbacks>() as u32, true)
        }
        x if x == sys::kAudioUnitProperty_AudioUnitMIDIProtocol && global => (4, false),
        x if x == sys::kAudioUnitProperty_OfflineRender && global => (4, true),
        x if x == sys::kAudioUnitProperty_FactoryPresets && global => {
            (std::mem::size_of::<*const c_void>() as u32, false)
        }
        x if x == sys::kAudioUnitProperty_PresentPreset && global => {
            (std::mem::size_of::<sys::AUPreset>() as u32, true)
        }
        x if x == sys::kAudioUnitProperty_ElementName => {
            if !is_stream_scope(scope) {
                return Err(ERR_INVALID_SCOPE);
            }
            if elem != 0 {
                return Err(ERR_INVALID_ELEMENT);
            }
            (std::mem::size_of::<sys::CFStringRef>() as u32, false)
        }
        _ => {
            return Err(ERR_INVALID_PROPERTY);
        }
    })
}

unsafe extern "C" fn get_property_info(
    self_: *mut c_void,
    id: u32,
    scope: u32,
    elem: u32,
    out_size: *mut u32,
    out_writable: *mut u8,
) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        match property_shape(i, id, scope, elem) {
            Ok((size, writable)) => {
                // SAFETY: each out-pointer is null or writable.
                unsafe {
                    if !out_size.is_null() {
                        *out_size = size;
                    }
                    if !out_writable.is_null() {
                        *out_writable = u8::from(writable);
                    }
                }
                0
            }
            Err(status) => status,
        }
    })
}

/// A `+1` reference to the property list a `ClassInfo` read returns; the
/// document flavour adds the `document` entry ([`Core::document_entry`]).
fn class_info(core: &Core, document: bool) -> sys::CFPropertyListRef {
    let key = |s: &str| CFString::new(s);
    let int = |v: [u8; 4]| CFNumber::from(i32::from_be_bytes(v)).into_CFType();
    let mut pairs = vec![
        (key("version"), CFNumber::from(0i32).into_CFType()),
        (key("type"), int(AU_TYPE)),
        (key("subtype"), int(AU_SUBTYPE)),
        (key("manufacturer"), int(AU_MANUFACTURER)),
        (
            key("name"),
            CFString::new("Tutti Shared Test Plugin").into_CFType(),
        ),
        (key("data"), CFData::from_buffer(&core.save()).into_CFType()),
    ];
    if document {
        pairs.push((
            key("document"),
            CFNumber::from(core.document_entry()).into_CFType(),
        ));
    }
    let dict = CFDictionary::from_CFType_pairs(&pairs);
    let raw = dict.as_concrete_TypeRef();
    // SAFETY: `raw` is the dictionary `dict` owns; the retain is the caller's
    // (the property is a Copy-rule read), and `dict` drops its own.
    unsafe { CFRetain(raw.cast()) };
    raw.cast()
}

/// Restores the core from a `ClassInfo` dictionary: its `data` entry is the
/// blob, and an identity it carries must be ours. A restore that took records
/// whether it came through the document property.
unsafe fn set_class_info(
    i: &Instance,
    plist: sys::CFPropertyListRef,
    through_document: bool,
) -> sys::OSStatus {
    if plist.is_null() {
        return ERR_INVALID_PROPERTY_VALUE;
    }
    // SAFETY: a non-null reference the host owns for the call; the type is
    // checked before it is read as a dictionary.
    unsafe {
        if CFGetTypeID(plist.cast()) != core_foundation::dictionary::CFDictionaryGetTypeID() {
            return ERR_INVALID_PROPERTY_VALUE;
        }
        let dict = plist as core_foundation::dictionary::CFDictionaryRef;
        let get =
            |k: &str| CFDictionaryGetValue(dict, CFString::new(k).as_concrete_TypeRef().cast());
        for (k, want) in [
            ("type", AU_TYPE),
            ("subtype", AU_SUBTYPE),
            ("manufacturer", AU_MANUFACTURER),
        ] {
            let v = get(k);
            if v.is_null() {
                continue;
            }
            let number = CFNumber::wrap_under_get_rule(v.cast());
            if number.to_i32() != Some(i32::from_be_bytes(want)) {
                return ERR_INVALID_PROPERTY_VALUE;
            }
        }
        let data = get("data");
        if data.is_null() || CFGetTypeID(data) != CFDataGetTypeID() {
            return ERR_INVALID_PROPERTY_VALUE;
        }
        let data = CFData::wrap_under_get_rule(data.cast());
        if i.core.load(data.bytes()).is_err() {
            return ERR_INVALID_PROPERTY_VALUE;
        }
        i.core.note_restore(through_document);
        if i.core.take_table_change() {
            let (unit, listeners) = {
                let mut ctl = lock(&i.ctl);
                ctl.mappings = vec![MidiMapping::declared(&i.core)];
                let heard: Vec<_> = ctl
                    .listeners
                    .iter()
                    .filter(|l| l.0 == PROPERTY_ALL_PARAMETER_MIDI_MAPPINGS)
                    .copied()
                    .collect();
                (ctl.unit, heard)
            };
            for (id, proc_, ud) in listeners {
                // SAFETY: a property listener the host registered, called as an
                // AU calls one; no lock is held.
                proc_(ud, unit, id, sys::kAudioUnitScope_Global, 0);
            }
        }
        0
    }
}

unsafe extern "C" fn get_property(
    self_: *mut c_void,
    id: u32,
    scope: u32,
    elem: u32,
    data: *mut c_void,
    io_size: *mut u32,
) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        if let Err(status) = property_shape(i, id, scope, elem) {
            return status;
        }
        let (rate, frames) = {
            let ctl = lock(&i.ctl);
            (ctl.rate, ctl.max_frames)
        };
        // SAFETY: `data` and `io_size` are the host's property buffer, which
        // `write_property` sizes against `*io_size`.
        unsafe {
            match id {
                x if x == sys::kAudioUnitProperty_StreamFormat => {
                    write_property(data, io_size, asbd(rate))
                }
                x if x == sys::kAudioUnitProperty_ElementCount => write_property(
                    data,
                    io_size,
                    u32::from(scope != sys::kAudioUnitScope_Global),
                ),
                x if x == sys::kAudioUnitProperty_MaximumFramesPerSlice => {
                    write_property(data, io_size, frames)
                }
                x if x == sys::kAudioUnitProperty_Latency => write_property(
                    data,
                    io_size,
                    if rate > 0.0 {
                        f64::from(i.core.latency()) / rate
                    } else {
                        0.0
                    },
                ),
                x if x == sys::kAudioUnitProperty_TailTime => {
                    write_property(data, io_size, tail_seconds(i.core.tail_samples(), rate))
                }
                // What the host last wrote: `1` bypassed.
                x if x == sys::kAudioUnitProperty_BypassEffect => write_property(
                    data,
                    io_size,
                    u32::from(i.core.param(core::BYPASS).unwrap_or(0.0) >= 0.5),
                ),
                x if x == sys::kAudioUnitProperty_ParameterClumpName => {
                    if io_size.is_null() {
                        return ERR_PARAM;
                    }
                    let Some(request) = read_property::<NameInfo>(data, *io_size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    let (unit, _, name) = core::UNITS[core::UNITS.len() - 1];
                    if request.id != unit as u32 {
                        return ERR_INVALID_PARAMETER;
                    }
                    // Copy rule: the caller owns the reference it is given.
                    let name = CFString::new(name);
                    write_property(
                        data,
                        io_size,
                        NameInfo {
                            id: request.id,
                            length: request.length,
                            name: CFRetain(name.as_CFTypeRef()) as sys::CFStringRef,
                        },
                    )
                }
                x if x == sys::kAudioUnitProperty_ParameterIDName => {
                    if io_size.is_null() {
                        return ERR_PARAM;
                    }
                    let Some(request) = read_property::<NameInfo>(data, *io_size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    let Some(short) = core::SHORT_NAMES.get(request.id as usize) else {
                        return ERR_INVALID_PARAMETER;
                    };
                    // The name cut to the length asked for; a negative length
                    // (`kAudioUnitParameterName_Full`) asks for the whole name.
                    let name = match usize::try_from(request.length) {
                        Ok(length) => short.chars().take(length).collect::<String>(),
                        Err(_) => (*short).to_string(),
                    };
                    let name = CFString::new(&name);
                    // Copy rule: the caller owns the reference it is given.
                    write_property(
                        data,
                        io_size,
                        NameInfo {
                            id: request.id,
                            length: request.length,
                            name: CFRetain(name.as_CFTypeRef()) as sys::CFStringRef,
                        },
                    )
                }
                x if x == sys::kAudioUnitProperty_ParametersForOverview => {
                    // An all-zero `AudioUnitParameter` is valid (no unit, global scope);
                    // the enclosing `unsafe` block covers the `zeroed` call.
                    let mut list: [sys::AudioUnitParameter; OVERVIEW.len()] = std::mem::zeroed();
                    for (slot, id) in list.iter_mut().zip(OVERVIEW) {
                        slot.mParameterID = id;
                        slot.mScope = sys::kAudioUnitScope_Global;
                    }
                    write_property(data, io_size, list)
                }
                x if x == PROPERTY_ALL_PARAMETER_MIDI_MAPPINGS => {
                    let table = lock(&i.ctl).mappings.clone();
                    write_table(data, io_size, &table)
                }
                x if x == sys::kAudioUnitProperty_SupportedNumChannels => write_property(
                    data,
                    io_size,
                    sys::AUChannelInfo {
                        inChannels: CHANNELS as i16,
                        outChannels: CHANNELS as i16,
                    },
                ),
                x if x == sys::kAudioUnitProperty_ParameterList => {
                    let need = core::PARAMS * 4;
                    if io_size.is_null() {
                        return ERR_PARAM;
                    }
                    if *io_size < need || data.is_null() {
                        return ERR_INVALID_PROPERTY_VALUE;
                    }
                    for p in 0..core::PARAMS {
                        std::ptr::write_unaligned(data.cast::<u32>().add(p as usize), p);
                    }
                    *io_size = need;
                    0
                }
                x if x == sys::kAudioUnitProperty_ParameterInfo => {
                    write_property(data, io_size, parameter_info(elem))
                }
                x if x == sys::kAudioUnitProperty_ClassInfo => {
                    write_property(data, io_size, class_info(&i.core, false))
                }
                x if x == PROPERTY_CLASS_INFO_FROM_DOCUMENT => {
                    write_property(data, io_size, class_info(&i.core, true))
                }
                x if x == sys::kAudioUnitProperty_AudioUnitMIDIProtocol => {
                    write_property(data, io_size, MIDI_PROTOCOL_2_0)
                }
                x if x == sys::kAudioUnitProperty_OfflineRender => {
                    let offline = lock(&i.ctl).offline;
                    write_property(data, io_size, offline)
                }
                // The array is the caller's (Copy rule); it holds the bare structs of
                // `factory_presets`, which it neither retains nor frees.
                x if x == sys::kAudioUnitProperty_FactoryPresets => {
                    let listed = factory_presets();
                    let values: [*const c_void; 3] =
                        std::array::from_fn(|n| std::ptr::from_ref(&listed.presets[n]).cast());
                    let array = CFArrayCreate(
                        std::ptr::null(),
                        values.as_ptr(),
                        values.len() as isize,
                        std::ptr::null(),
                    );
                    write_property(data, io_size, array)
                }
                // The program `Core::program` holds, as its number and name; the name is a
                // reference the caller owns (Copy rule).
                x if x == sys::kAudioUnitProperty_PresentPreset => {
                    let preset = factory_presets().presets[i.core.program() as usize];
                    write_property(
                        data,
                        io_size,
                        sys::AUPreset {
                            presetNumber: preset.presetNumber,
                            presetName: CFRetain(preset.presetName.cast()) as sys::CFStringRef,
                        },
                    )
                }
                // Copy rule: the caller owns the reference it is given.
                x if x == sys::kAudioUnitProperty_ElementName => {
                    let name = &i.names[usize::from(scope == sys::kAudioUnitScope_Output)];
                    write_property(data, io_size, CFRetain(name.as_CFTypeRef()))
                }
                // Write-only properties.
                _ => ERR_INVALID_PROPERTY,
            }
        }
    })
}

unsafe extern "C" fn set_property(
    self_: *mut c_void,
    id: u32,
    scope: u32,
    elem: u32,
    data: *const c_void,
    size: u32,
) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        match property_shape(i, id, scope, elem) {
            Ok((_, true)) => {}
            Ok((_, false)) => return ERR_INVALID_PROPERTY,
            Err(status) => return status,
        }
        let mut ctl = lock(&i.ctl);
        // SAFETY: `data` holds `size` readable bytes, which `read_property`
        // checks against each type.
        unsafe {
            match id {
                x if x == sys::kAudioUnitProperty_StreamFormat => {
                    let Some(f) = read_property::<sys::AudioStreamBasicDescription>(data, size)
                    else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    let flags = sys::kAudioFormatFlagIsFloat
                        | sys::kAudioFormatFlagIsPacked
                        | sys::kAudioFormatFlagIsNonInterleaved;
                    if f.mFormatID != sys::kAudioFormatLinearPCM
                        || f.mFormatFlags & flags != flags
                        || f.mBitsPerChannel != 32
                        || f.mChannelsPerFrame != CHANNELS as u32
                        || !f.mSampleRate.is_finite()
                        || f.mSampleRate <= 0.0
                    {
                        return ERR_FORMAT_NOT_SUPPORTED;
                    }
                    if ctl.initialized {
                        return ERR_INITIALIZED;
                    }
                    ctl.rate = f.mSampleRate;
                    0
                }
                x if x == sys::kAudioUnitProperty_MaximumFramesPerSlice => {
                    let Some(frames) = read_property::<u32>(data, size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    if ctl.initialized {
                        return ERR_INITIALIZED;
                    }
                    ctl.max_frames = frames.max(1);
                    0
                }
                x if x == sys::kAudioUnitProperty_ClassInfo => {
                    let Some(plist) = read_property::<sys::CFPropertyListRef>(data, size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    drop(ctl);
                    set_class_info(i, plist, false)
                }
                x if x == PROPERTY_CLASS_INFO_FROM_DOCUMENT => {
                    let Some(plist) = read_property::<sys::CFPropertyListRef>(data, size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    drop(ctl);
                    set_class_info(i, plist, true)
                }
                x if x == sys::kAudioUnitProperty_SetRenderCallback => {
                    let Some(cb) = read_property::<sys::AURenderCallbackStruct>(data, size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    ctl.input = cb.inputProc.map(|f| (f, cb.inputProcRefCon));
                    0
                }
                x if x == sys::kAudioUnitProperty_HostCallbacks => {
                    let Some(h) = read_property::<HostCallbacks>(data, size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    ctl.host = Some(h);
                    0
                }
                x if x == sys::kAudioUnitProperty_OfflineRender => {
                    let Some(offline) = read_property::<u32>(data, size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    ctl.offline = u32::from(offline != 0);
                    0
                }
                // A factory preset's number selects the program; a number
                // the unit does not list is refused.
                x if x == sys::kAudioUnitProperty_PresentPreset => {
                    let Some(preset) = read_property::<sys::AUPreset>(data, size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    let last = core::PROGRAM_LIST.2.len() as i32 - 1;
                    if !(0..=last).contains(&preset.presetNumber) {
                        return ERR_INVALID_PROPERTY_VALUE;
                    }
                    i.core.set_program(preset.presetNumber as u32);
                    0
                }
                // The host's write of the bypass is the plugin's parameter
                // `core::BYPASS`: recorded at offset 0 like any write outside
                // the block's event list, then applied.
                x if x == sys::kAudioUnitProperty_BypassEffect => {
                    let Some(bypass) = read_property::<u32>(data, size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    let value = if bypass != 0 { 1.0 } else { 0.0 };
                    i.core.log_set_param(core::BYPASS, value);
                    i.core.set_param(core::BYPASS, value);
                    0
                }
                // The mapping table: what the host sends is recorded before the table
                // changes, and an entry replaces the one for its parameter.
                x if x == PROPERTY_ALL_PARAMETER_MIDI_MAPPINGS
                    || x == PROPERTY_ADD_PARAMETER_MIDI_MAPPING
                    || x == PROPERTY_REMOVE_PARAMETER_MIDI_MAPPING =>
                {
                    let Some(entries) = read_table(data, size) else {
                        return ERR_INVALID_PROPERTY_VALUE;
                    };
                    let removes = x == PROPERTY_REMOVE_PARAMETER_MIDI_MAPPING;
                    for e in &entries {
                        i.core
                            .log_mapping(!removes, e.parameter_id, e.status, e.data1);
                    }
                    if x == PROPERTY_ALL_PARAMETER_MIDI_MAPPINGS {
                        ctl.mappings.clear();
                    }
                    for e in entries {
                        ctl.mappings.retain(|held| !held.same_parameter(&e));
                        if !removes {
                            ctl.mappings.push(e);
                        }
                    }
                    0
                }
                // Accepted and not kept: the presentation latency the host
                // reports.
                _ => 0,
            }
        }
    })
}

unsafe extern "C" fn add_listener(
    self_: *mut c_void,
    id: u32,
    proc_: *mut c_void,
    ud: *mut c_void,
) -> sys::OSStatus {
    guard(|| {
        if proc_.is_null() {
            return ERR_PARAM;
        }
        // SAFETY: AudioToolbox's own `self`; `proc_` is an
        // `AudioUnitPropertyListenerProc` by the selector's contract.
        let i = unsafe { inst(self_) };
        let proc_: ListenerProc = unsafe { std::mem::transmute(proc_) };
        lock(&i.ctl).listeners.push((id, proc_, ud));
        0
    })
}

unsafe extern "C" fn remove_listener(
    self_: *mut c_void,
    id: u32,
    proc_: *mut c_void,
) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        lock(&i.ctl)
            .listeners
            .retain(|&(lid, p, _)| !(lid == id && p as *mut c_void == proc_));
        0
    })
}

unsafe extern "C" fn remove_listener_ud(
    self_: *mut c_void,
    id: u32,
    proc_: *mut c_void,
    ud: *mut c_void,
) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        lock(&i.ctl)
            .listeners
            .retain(|&(lid, p, u)| !(lid == id && p as *mut c_void == proc_ && u == ud));
        0
    })
}

// ------------------------------------------------------------ lifecycle

unsafe extern "C" fn open(
    self_: *mut c_void,
    instance: sys::AudioComponentInstance,
) -> sys::OSStatus {
    // SAFETY: AudioToolbox's own `self`.
    let i = unsafe { inst(self_) };
    lock(&i.ctl).unit = instance;
    0
}

unsafe extern "C" fn close(self_: *mut c_void) -> sys::OSStatus {
    // SAFETY: the `Box` the factory leaked; `close` is its last use.
    drop(unsafe { Box::from_raw(self_.cast::<Instance>()) });
    0
}

unsafe extern "C" fn initialize(self_: *mut c_void) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        let mut ctl = lock(&i.ctl);
        if ctl.initialized {
            return 0;
        }
        ctl.buffers = Some(Buffers::new(ctl.max_frames as usize));
        i.core
            .prepare(&mut lock(&i.dsp), ctl.rate, ctl.max_frames as usize);
        ctl.initialized = true;
        0
    })
}

unsafe extern "C" fn uninitialize(self_: *mut c_void) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let mut ctl = lock(&unsafe { inst(self_) }.ctl);
        ctl.initialized = false;
        0
    })
}

unsafe extern "C" fn reset(self_: *mut c_void, _scope: u32, _elem: u32) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        i.core.reset(&mut lock(&i.dsp));
        0
    })
}

// ------------------------------------------------------------ parameters (calls)

unsafe extern "C" fn get_parameter(
    self_: *mut c_void,
    id: u32,
    scope: u32,
    _elem: u32,
    value: *mut f32,
) -> sys::OSStatus {
    guard(|| {
        if value.is_null() {
            return ERR_PARAM;
        }
        if scope != sys::kAudioUnitScope_Global {
            return ERR_INVALID_SCOPE;
        }
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        let Some(normalized) = i.core.param(id) else {
            return ERR_INVALID_PARAMETER;
        };
        // SAFETY: `value` is non-null and the host's.
        unsafe { *value = to_plain(id, normalized) };
        0
    })
}

unsafe extern "C" fn set_parameter(
    self_: *mut c_void,
    id: u32,
    scope: u32,
    _elem: u32,
    value: f32,
    _offset: u32,
) -> sys::OSStatus {
    guard(|| {
        if scope != sys::kAudioUnitScope_Global {
            return ERR_INVALID_SCOPE;
        }
        if id >= core::PARAMS {
            return ERR_INVALID_PARAMETER;
        }
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        // Recorded at offset 0 like any write the host makes outside the block's
        // event list (VST2's `setParameter`), then applied. The host makes one
        // for a restored or non-real-time value. It makes none to tell the
        // listeners of automation: that is `AUParameterListenerNotify` at the
        // control tick, which writes nothing and never reaches this call.
        let normalized = to_normalized(id, value);
        i.core.log_set_param(id, normalized);
        i.core.set_param(id, normalized);
        0
    })
}

unsafe extern "C" fn schedule_parameters(
    self_: *mut c_void,
    events: *const sys::AudioUnitParameterEvent,
    count: u32,
) -> sys::OSStatus {
    guard(|| {
        if events.is_null() && count > 0 {
            return ERR_PARAM;
        }
        // SAFETY: AudioToolbox's own `self`; `events` holds `count` events.
        let i = unsafe { inst(self_) };
        let events = if count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(events, count as usize) }
        };
        let mut dsp = lock(&i.dsp);
        for e in events {
            if e.scope != sys::kAudioUnitScope_Global || e.parameter >= core::PARAMS {
                return ERR_INVALID_PARAMETER;
            }
            let ev = match e.eventType {
                sys::kParameterEvent_Immediate => {
                    // SAFETY: the event type says the immediate arm is the live one.
                    let at = unsafe { e.eventValues.immediate };
                    Ev::Param {
                        id: e.parameter,
                        offset: at.bufferOffset,
                        value: to_normalized(e.parameter, at.value),
                    }
                }
                sys::kParameterEvent_Ramped => {
                    // SAFETY: the event type says the ramp arm is the live one.
                    let r = unsafe { e.eventValues.ramp };
                    Ev::Ramp {
                        id: e.parameter,
                        offset: r.startBufferOffset,
                        duration: r.durationInFrames,
                        start: r.startValue,
                        end: r.endValue,
                    }
                }
                _ => continue,
            };
            i.core.push(&mut dsp, ev);
        }
        0
    })
}

// ------------------------------------------------------------ MIDI

unsafe extern "C" fn midi_event(
    self_: *mut c_void,
    status: u32,
    data1: u32,
    data2: u32,
    offset: u32,
) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        let (key, velocity) = ((data1 & 0x7F) as u8, (data2 & 0x7F) as u8);
        let ev = match status & 0xF0 {
            0x90 if velocity > 0 => Ev::NoteOn { offset, key },
            0x90 | 0x80 => Ev::NoteOff { offset, key },
            0xB0 => Ev::Control {
                offset,
                controller: key,
                value: velocity,
            },
            _ => return 0,
        };
        i.core.push(&mut lock(&i.dsp), ev);
        0
    })
}

unsafe extern "C" fn sysex(_self: *mut c_void, _data: *const u8, _size: u32) -> sys::OSStatus {
    0
}

/// Words of the UMP that begins with `first`, by message type (M2-104 Table 4).
fn ump_words(first: u32) -> usize {
    match first >> 28 {
        0x0..=0x2 | 0x6 | 0x7 => 1,
        0x3 | 0x4 | 0x8..=0xA => 2,
        0xB | 0xC => 3,
        _ => 4,
    }
}

/// The event a UMP is, for the three the core records: note on, note off and
/// control change, in MIDI 1.0 (type 2) or MIDI 2.0 (type 4) form.
fn ump_event(words: &[u32], offset: u32) -> Option<Ev> {
    let first = *words.first()?;
    let (kind, status) = (first >> 28, (first >> 20) & 0xF);
    let (b1, b2) = (((first >> 8) & 0xFF) as u8, (first & 0xFF) as u8);
    match (kind, status) {
        (0x2, 0x9) if b2 > 0 => Some(Ev::NoteOn {
            offset,
            key: b1 & 0x7F,
        }),
        (0x2, 0x9 | 0x8) => Some(Ev::NoteOff {
            offset,
            key: b1 & 0x7F,
        }),
        (0x2, 0xB) => Some(Ev::Control {
            offset,
            controller: b1 & 0x7F,
            value: b2 & 0x7F,
        }),
        // MIDI 2.0: the note's velocity is the second word's top 16 bits, and
        // zero is still a Note On (§7.4.2).
        (0x4, 0x9) => Some(Ev::NoteOn {
            offset,
            key: b1 & 0x7F,
        }),
        (0x4, 0x8) => Some(Ev::NoteOff {
            offset,
            key: b1 & 0x7F,
        }),
        (0x4, 0xB) => Some(Ev::Control {
            offset,
            controller: b1 & 0x7F,
            value: (words.get(1)? >> 25) as u8,
        }),
        _ => None,
    }
}

unsafe extern "C" fn midi_event_list(
    self_: *mut c_void,
    offset: u32,
    list: *const sys::MIDIEventList,
) -> sys::OSStatus {
    guard(|| {
        if list.is_null() {
            return ERR_PARAM;
        }
        // SAFETY: AudioToolbox's own `self`; a `MIDIEventList` is a header of
        // two `u32`s and `numPackets` packets of `{ u64 time, u32 words, words }`
        // at 4-byte packing.
        let i = unsafe { inst(self_) };
        let mut dsp = lock(&i.dsp);
        unsafe {
            let base = list.cast::<u8>();
            let packets = std::ptr::read_unaligned(base.add(4).cast::<u32>());
            let mut at = base.add(8);
            for _ in 0..packets {
                // A packet's timestamp is its frame into the next render, on top
                // of the list's base offset (`MusicDevice.h`).
                let stamp = std::ptr::read_unaligned(at.cast::<u64>());
                let frame = offset.saturating_add(u32::try_from(stamp).unwrap_or(u32::MAX));
                let count = std::ptr::read_unaligned(at.add(8).cast::<u32>()) as usize;
                let words = std::slice::from_raw_parts(at.add(12).cast::<u32>(), count.min(64));
                let mut w = 0;
                while w < words.len() {
                    let n = ump_words(words[w]);
                    if let Some(ev) = ump_event(&words[w..(w + n).min(words.len())], frame) {
                        i.core.push(&mut dsp, ev);
                    }
                    w += n;
                }
                at = at.add(12 + 4 * count);
            }
        }
        0
    })
}

// ------------------------------------------------------------ render

unsafe extern "C" fn add_render_notify(
    self_: *mut c_void,
    proc_: *mut c_void,
    ud: *mut c_void,
) -> sys::OSStatus {
    guard(|| {
        if proc_.is_null() {
            return ERR_PARAM;
        }
        // SAFETY: AudioToolbox's own `self`; `proc_` is an `AURenderCallback`.
        let i = unsafe { inst(self_) };
        let proc_: RenderProc = unsafe { std::mem::transmute(proc_) };
        let mut ctl = lock(&i.ctl);
        match ctl.notify.iter_mut().find(|n| n.is_none()) {
            Some(slot) => {
                *slot = Some((proc_, ud));
                0
            }
            None => ERR_PARAM,
        }
    })
}

unsafe extern "C" fn remove_render_notify(
    self_: *mut c_void,
    proc_: *mut c_void,
    ud: *mut c_void,
) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        for slot in lock(&i.ctl).notify.iter_mut() {
            if slot.is_some_and(|(p, u)| p as *mut c_void == proc_ && u == ud) {
                *slot = None;
            }
        }
        0
    })
}

/// Pulls the transport the host offers and records it, once, at the block's
/// first frame (an AU has no event for a change inside one).
unsafe fn ask_transport(core: &Core, h: &HostCallbacks) {
    let mut flags = 0;
    let (mut beat, mut tempo) = (0.0f64, 0.0f64);
    if let Some(f) = h.beat_and_tempo
        // SAFETY: the host's procs, live from its property write.
        && unsafe { f(h.user_data, &mut beat, &mut tempo) } == 0
    {
        flags |= core::T_TEMPO | core::T_BEAT;
    }
    if let Some(f) = h.transport_state {
        let (mut playing, mut changed, mut cycling) = (0u8, 0u8, 0u8);
        let (mut sample, mut start, mut end) = (0.0f64, 0.0f64, 0.0f64);
        // SAFETY: as above, with out-parameters of the proc's types.
        let status = unsafe {
            f(
                h.user_data,
                &mut playing,
                &mut changed,
                &mut sample,
                &mut cycling,
                &mut start,
                &mut end,
            )
        };
        if status == 0 {
            if playing != 0 {
                flags |= core::T_PLAYING;
            }
            if cycling != 0 {
                flags |= core::T_CYCLE;
            }
        }
    }
    core.log_transport(Transport {
        offset: 0,
        flags,
        tempo,
        beat,
    });
}

unsafe fn notify(
    f: &Frame,
    phase: u32,
    flags: &mut u32,
    ts: *const sys::AudioTimeStamp,
    frames: u32,
    io: *mut sys::AudioBufferList,
) {
    for (proc_, ud) in f.notify.iter().flatten() {
        *flags |= phase;
        // SAFETY: a render notification the host registered, called as an AU
        // calls one.
        unsafe { proc_(*ud, flags, ts, 0, frames, io) };
        *flags &= !phase;
    }
}

/// One pull of the host's input callback for the `(start, n)` frames of every
/// input channel, on input `bus` and at the time stamp `ts`, recorded as
/// the host answered it (the flags word it returned, the frames it gave that are
/// not zero). With `settle` a buffer the host pointed at memory of its own is
/// copied into the channel, so the channel holds the answer.
///
/// # Safety
///
/// `f`'s list and `channels` are this instance's, sized for the block (`start + n`
/// frames at most); `proc_` and `ud` are the host's callback; `ts` is null or a
/// valid stamp.
unsafe fn pull_input(
    core: &Core,
    f: &Frame,
    (proc_, ud): (RenderProc, *mut c_void),
    channels: &[*mut f32; CHANNELS],
    ts: *const sys::AudioTimeStamp,
    bus: u32,
    (start, n): (u32, u32),
    settle: bool,
) -> sys::OSStatus {
    // SAFETY: the caller's contract; every buffer is one of the list's
    // `CHANNELS`, bound to a channel of at least `start + n` frames.
    unsafe {
        let list = &mut *f.list;
        list.mNumberBuffers = CHANNELS as u32;
        let buffers = list.mBuffers.as_mut_ptr();
        for (c, &ptr) in channels.iter().enumerate() {
            *buffers.add(c) = sys::AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: n * 4,
                mData: ptr.add(start as usize).cast(),
            };
        }
        let mut returned = 0u32;
        let status = proc_(ud, &mut returned, ts, bus, n, f.list);
        let mut nonzero = 0u32;
        for (c, &ptr) in channels.iter().enumerate() {
            let (data, bytes) = ((*buffers.add(c)).mData, (*buffers.add(c)).mDataByteSize);
            if data.is_null() {
                continue;
            }
            let answered = (bytes / 4).min(n) as usize;
            let data = data.cast::<f32>();
            nonzero += std::slice::from_raw_parts(data, answered)
                .iter()
                .filter(|&&v| v != 0.0)
                .count() as u32;
            let channel = ptr.add(start as usize);
            if settle && data != channel {
                std::ptr::copy(data, channel, answered);
            }
        }
        core.note_pull(bus, start, n, returned, nonzero);
        status
    }
}

/// Pulls made with no buffer of the plugin's, past a host's answer slots.
const PAST_SLOTS_PULLS: u32 = 9;

/// One pull of input bus 0 over `frames` frames whose buffers have no data
/// pointer, so the host supplies its own; the answer is not read.
///
/// # Safety
/// `f`'s list is this instance's, with `CHANNELS` buffers; `proc_` and `ud` are
/// the host's callback; `ts` is null or a valid stamp.
unsafe fn pull_unbound(
    f: &Frame,
    (proc_, ud): (RenderProc, *mut c_void),
    ts: *const sys::AudioTimeStamp,
    frames: u32,
) -> sys::OSStatus {
    // SAFETY: the caller's contract.
    unsafe {
        let list = &mut *f.list;
        list.mNumberBuffers = CHANNELS as u32;
        let buffers = list.mBuffers.as_mut_ptr();
        for c in 0..CHANNELS {
            *buffers.add(c) = sys::AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: frames * 4,
                mData: std::ptr::null_mut(),
            };
        }
        let mut returned = 0u32;
        proc_(ud, &mut returned, ts, 0, frames, f.list)
    }
}

unsafe extern "C" fn render(
    self_: *mut c_void,
    flags: *mut u32,
    ts: *const sys::AudioTimeStamp,
    bus: u32,
    frames: u32,
    io: *mut sys::AudioBufferList,
) -> sys::OSStatus {
    guard(|| {
        if bus != 0 {
            return ERR_INVALID_ELEMENT;
        }
        if io.is_null() {
            return ERR_PARAM;
        }
        // SAFETY: AudioToolbox's own `self`.
        let i = unsafe { inst(self_) };
        let f = i.frame();
        if !f.initialized {
            return ERR_UNINITIALIZED;
        }
        if frames > f.max_frames {
            return ERR_TOO_MANY_FRAMES;
        }
        let n = frames as usize;
        let mut own_flags = 0u32;
        let flags = if flags.is_null() {
            &mut own_flags
        } else {
            // SAFETY: the host's flags word.
            unsafe { &mut *flags }
        };
        // SAFETY: every raw pointer below is the host's for this call or this
        // instance's scratch, sized at `Initialize` for `max_frames`.
        unsafe {
            notify(
                &f,
                sys::kAudioUnitRenderAction_PreRender,
                flags,
                ts,
                frames,
                io,
            );

            // The input: the host's callback fills our list, and may point its
            // buffers at memory of its own. The state selects how the block is
            // pulled (core, "Input pulls"); each pull is recorded as answered.
            let mut input = f.input_ch;
            if let Some((proc_, ud)) = f.input {
                i.core.begin_pulls();
                let first = frames / 2;
                let two = i.core.pulls() == core::PULLS_TWO_PIECES && first > 0;
                let pieces: &[(u32, u32)] = if two {
                    &[(0, first), (first, frames - first)]
                } else {
                    &[(0, frames)]
                };
                for &(start, n) in pieces {
                    let moved = ts.as_ref().map(|t| sys::AudioTimeStamp {
                        mSampleTime: t.mSampleTime + f64::from(start),
                        ..*t
                    });
                    let stamp = moved.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
                    let status = pull_input(
                        &i.core,
                        &f,
                        (proc_, ud),
                        &f.input_ch,
                        stamp,
                        0,
                        (start, n),
                        two,
                    );
                    if status != 0 {
                        return status;
                    }
                }
                if !two {
                    let buffers = (*f.list).mBuffers.as_mut_ptr();
                    for (c, slot) in input.iter_mut().enumerate() {
                        let data = (*buffers.add(c)).mData;
                        if !data.is_null() {
                            *slot = data.cast();
                        }
                    }
                }
                if i.core.pulls() == core::PULLS_PAST_SLOTS {
                    // Nine pulls with no buffer of ours: the host answers each
                    // from its answer slots, and the ninth has none left.
                    // Neither the statuses nor the answers are the plugin's to act on.
                    for _ in 0..PAST_SLOTS_PULLS {
                        pull_unbound(&f, (proc_, ud), ts, frames);
                    }
                }
                if i.core.pulls() == core::PULLS_AND_SECOND_BUS {
                    // The unit has one input element: the host answers bus 1
                    // with silence, flagged. The status is not the plugin's to act on.
                    pull_input(
                        &i.core,
                        &f,
                        (proc_, ud),
                        &f.second_ch,
                        ts,
                        1,
                        (0, frames),
                        false,
                    );
                }
            } else {
                for ch in f.input_ch {
                    std::slice::from_raw_parts_mut(ch, n).fill(0.0);
                }
            }

            // The output: the host's memory, or ours for a buffer it left null.
            let out = &mut *io;
            if (out.mNumberBuffers as usize) < CHANNELS {
                return ERR_FORMAT_NOT_SUPPORTED;
            }
            let buffers = out.mBuffers.as_mut_ptr();
            let mut output = f.output_ch;
            for (c, slot) in output.iter_mut().enumerate() {
                let b = &mut *buffers.add(c);
                if b.mData.is_null() {
                    b.mData = (*slot).cast();
                    b.mDataByteSize = frames * 4;
                } else if (b.mDataByteSize as usize) < n * 4 {
                    return ERR_PARAM;
                }
                *slot = b.mData.cast();
            }
            // An input that is the output's own memory is copied aside first:
            // the core reads one and writes the other.
            for c in 0..CHANNELS {
                if input[c] == output[c] {
                    std::ptr::copy_nonoverlapping(input[c], f.input_ch[c], n);
                    input[c] = f.input_ch[c];
                }
            }

            if let Some(h) = &f.host {
                ask_transport(&i.core, h);
            }

            let ins: [&[f32]; CHANNELS] =
                std::array::from_fn(|c| std::slice::from_raw_parts(input[c], n));
            let mut outs: [&mut [f32]; CHANNELS] =
                std::array::from_fn(|c| std::slice::from_raw_parts_mut(output[c], n));
            i.core.process(&mut lock(&i.dsp), n, 0, &ins, &mut outs);
            raise_output_flag(&i.core, flags);

            notify(
                &f,
                sys::kAudioUnitRenderAction_PostRender,
                flags,
                ts,
                frames,
                io,
            );
        }
        0
    })
}

/// Raises `kAudioUnitRenderAction_OutputIsSilence` over the audio the unit wrote when the state selected
/// `PORTS_RAISE_OUTPUT_FLAG`.
///
/// # Safety
///
/// `flags` is null or the host's flag word for the call.
unsafe fn raise_output_flag(core: &Core, flags: *mut u32) {
    if core.ports() & core::PORTS_RAISE_OUTPUT_FLAG != 0 && !flags.is_null() {
        // SAFETY: the host's flag word, writable for the call.
        unsafe { *flags |= sys::kAudioUnitRenderAction_OutputIsSilence };
    }
}

/// Renders `frames` frames from the first `CHANNELS` buffers of `input` into
/// those of `output`: the push model, where the host hands over the audio and
/// the unit pulls nothing. `input` may be `output` (`AudioUnitProcess` works in
/// place), so the input is copied into the unit's scratch first.
unsafe fn process_lists(
    i: &Instance,
    flags: *mut u32,
    frames: u32,
    input: *const sys::AudioBufferList,
    output: *mut sys::AudioBufferList,
) -> sys::OSStatus {
    if input.is_null() || output.is_null() {
        return ERR_PARAM;
    }
    let f = i.frame();
    if !f.initialized {
        return ERR_UNINITIALIZED;
    }
    if frames > f.max_frames {
        return ERR_TOO_MANY_FRAMES;
    }
    let n = frames as usize;
    // SAFETY: both lists are the host's for this call; every buffer is checked
    // for a width of `CHANNELS` buffers of `n` frames before it is read or
    // written, and `f`'s scratch holds `max_frames >= n` frames per channel.
    unsafe {
        if (*input).mNumberBuffers as usize != CHANNELS
            || (*output).mNumberBuffers as usize != CHANNELS
        {
            return ERR_FORMAT_NOT_SUPPORTED;
        }
        let read = (*input).mBuffers.as_ptr();
        let write = (*output).mBuffers.as_mut_ptr();
        for (c, &channel) in f.input_ch[..CHANNELS].iter().enumerate() {
            let (src, dst) = (&*read.add(c), &*write.add(c));
            if src.mData.is_null()
                || dst.mData.is_null()
                || (src.mDataByteSize as usize) < n * 4
                || (dst.mDataByteSize as usize) < n * 4
            {
                return ERR_PARAM;
            }
            std::ptr::copy_nonoverlapping(src.mData.cast::<f32>(), channel, n);
        }
        if let Some(h) = &f.host {
            ask_transport(&i.core, h);
        }
        let ins: [&[f32]; CHANNELS] =
            std::array::from_fn(|c| std::slice::from_raw_parts(f.input_ch[c], n));
        let mut outs: [&mut [f32]; CHANNELS] = std::array::from_fn(|c| {
            std::slice::from_raw_parts_mut((*write.add(c)).mData.cast::<f32>(), n)
        });
        i.core.process(&mut lock(&i.dsp), n, 0, &ins, &mut outs);
        raise_output_flag(&i.core, flags);
    }
    0
}

/// `AudioUnitProcess`: one list, in and out.
unsafe extern "C" fn process(
    self_: *mut c_void,
    flags: *mut u32,
    _ts: *const sys::AudioTimeStamp,
    frames: u32,
    io: *mut sys::AudioBufferList,
) -> sys::OSStatus {
    guard(|| {
        // SAFETY: AudioToolbox's own `self`; `io` is the host's list.
        unsafe { process_lists(inst(self_), flags, frames, io, io) }
    })
}

/// `AudioUnitProcessMultiple`: the unit's one input bus and one output bus.
unsafe extern "C" fn process_multiple(
    self_: *mut c_void,
    flags: *mut u32,
    _ts: *const sys::AudioTimeStamp,
    frames: u32,
    inputs: u32,
    input_lists: *const *const sys::AudioBufferList,
    outputs: u32,
    output_lists: *const *mut sys::AudioBufferList,
) -> sys::OSStatus {
    guard(|| {
        if inputs != 1 || outputs != 1 {
            return ERR_INVALID_ELEMENT;
        }
        if input_lists.is_null() || output_lists.is_null() {
            return ERR_PARAM;
        }
        // SAFETY: AudioToolbox's own `self`; each array holds the one list
        // counted above.
        unsafe { process_lists(inst(self_), flags, frames, *input_lists, *output_lists) }
    })
}

// ------------------------------------------------------------ the component

/// Re-types a function pointer as `Lookup`'s one return type.
///
/// # Safety
///
/// `F` is an `unsafe extern "C"` function-pointer type. Whoever calls the
/// returned pointer first re-types it as `F`, the signature its selector names.
unsafe fn erase<F: Copy>(f: F) -> Method {
    const { assert!(size_of::<F>() == size_of::<unsafe extern "C" fn() -> sys::OSStatus>()) };
    // SAFETY: both are function pointers of one size (asserted above); the
    // caller re-types the pointer by the selector's contract.
    Some(unsafe { std::mem::transmute_copy::<F, unsafe extern "C" fn() -> sys::OSStatus>(&f) })
}

unsafe extern "C" fn lookup(selector: i16) -> Method {
    type P = *mut c_void;
    // SAFETY: each arm names the exact signature of the function it passes,
    // which is the selector's contract.
    unsafe {
        match selector {
            SEL_INITIALIZE => erase::<unsafe extern "C" fn(P) -> sys::OSStatus>(initialize),
            SEL_UNINITIALIZE => erase::<unsafe extern "C" fn(P) -> sys::OSStatus>(uninitialize),
            SEL_RESET => erase::<unsafe extern "C" fn(P, u32, u32) -> sys::OSStatus>(reset),
            SEL_GET_PROPERTY_INFO => erase::<
                unsafe extern "C" fn(P, u32, u32, u32, *mut u32, *mut u8) -> sys::OSStatus,
            >(get_property_info),
            SEL_GET_PROPERTY => erase::<
                unsafe extern "C" fn(P, u32, u32, u32, P, *mut u32) -> sys::OSStatus,
            >(get_property),
            SEL_SET_PROPERTY => erase::<
                unsafe extern "C" fn(P, u32, u32, u32, *const c_void, u32) -> sys::OSStatus,
            >(set_property),
            SEL_GET_PARAMETER => erase::<
                unsafe extern "C" fn(P, u32, u32, u32, *mut f32) -> sys::OSStatus,
            >(get_parameter),
            SEL_SET_PARAMETER => erase::<
                unsafe extern "C" fn(P, u32, u32, u32, f32, u32) -> sys::OSStatus,
            >(set_parameter),
            SEL_ADD_PROP_LISTENER => {
                erase::<unsafe extern "C" fn(P, u32, P, P) -> sys::OSStatus>(add_listener)
            }
            SEL_REMOVE_PROP_LISTENER => {
                erase::<unsafe extern "C" fn(P, u32, P) -> sys::OSStatus>(remove_listener)
            }
            SEL_REMOVE_PROP_LISTENER_UD => {
                erase::<unsafe extern "C" fn(P, u32, P, P) -> sys::OSStatus>(remove_listener_ud)
            }
            SEL_ADD_RENDER_NOTIFY => {
                erase::<unsafe extern "C" fn(P, P, P) -> sys::OSStatus>(add_render_notify)
            }
            SEL_REMOVE_RENDER_NOTIFY => {
                erase::<unsafe extern "C" fn(P, P, P) -> sys::OSStatus>(remove_render_notify)
            }
            SEL_SCHEDULE_PARAMETERS => erase::<
                unsafe extern "C" fn(P, *const sys::AudioUnitParameterEvent, u32) -> sys::OSStatus,
            >(schedule_parameters),
            SEL_RENDER => erase::<
                unsafe extern "C" fn(
                    P,
                    *mut u32,
                    *const sys::AudioTimeStamp,
                    u32,
                    u32,
                    *mut sys::AudioBufferList,
                ) -> sys::OSStatus,
            >(render),
            SEL_PROCESS => erase::<
                unsafe extern "C" fn(
                    P,
                    *mut u32,
                    *const sys::AudioTimeStamp,
                    u32,
                    *mut sys::AudioBufferList,
                ) -> sys::OSStatus,
            >(process),
            SEL_PROCESS_MULTIPLE => erase::<
                unsafe extern "C" fn(
                    P,
                    *mut u32,
                    *const sys::AudioTimeStamp,
                    u32,
                    u32,
                    *const *const sys::AudioBufferList,
                    u32,
                    *const *mut sys::AudioBufferList,
                ) -> sys::OSStatus,
            >(process_multiple),
            SEL_MIDI_EVENT => {
                erase::<unsafe extern "C" fn(P, u32, u32, u32, u32) -> sys::OSStatus>(midi_event)
            }
            SEL_SYSEX => erase::<unsafe extern "C" fn(P, *const u8, u32) -> sys::OSStatus>(sysex),
            SEL_MIDI_EVENT_LIST => erase::<
                unsafe extern "C" fn(P, u32, *const sys::MIDIEventList) -> sys::OSStatus,
            >(midi_event_list),
            _ => None,
        }
    }
}

/// The component's factory: one fresh plugin per call. Exported by name for a
/// `.component` bundle's `factoryFunction`; [`register_au`] passes it to
/// `AudioComponentRegister`.
///
/// # Safety
///
/// Called by AudioToolbox; the pointer returned is owned by it until `close`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn TuttiSharedAuFactory(
    _desc: *const sys::AudioComponentDescription,
) -> *mut PlugInInterface {
    let core = Arc::new(Core::new());
    let instance = Box::new(Instance {
        interface: PlugInInterface {
            open: Some(open),
            close: Some(close),
            lookup: Some(lookup),
            reserved: std::ptr::null_mut(),
        },
        core: Arc::clone(&core),
        dsp: Mutex::new(Dsp::default()),
        ctl: Mutex::new(Ctl {
            // What AudioToolbox's own units start at; the host writes both
            // before it initializes.
            rate: 44_100.0,
            max_frames: 1156,
            initialized: false,
            input: None,
            host: None,
            notify: [None; MAX_NOTIFY],
            listeners: Vec::new(),
            unit: std::ptr::null_mut(),
            buffers: None,
            offline: 0,
            mappings: vec![MidiMapping::declared(&core)],
        }),
        names: [
            CFString::new("Shared Plugin Main Input"),
            CFString::new("Shared Plugin Main Output"),
        ],
    });
    Box::into_raw(instance).cast()
}

/// The subtype [`register_au_async_only`] registers under.
pub const AU_ASYNC_SUBTYPE: [u8; 4] = *b"Tasy";

/// Registers the shared plugin as an Audio Unit of this process: found by
/// `AudioComponentFindNext` under [`AU_TYPE`], [`AU_SUBTYPE`] and
/// [`AU_MANUFACTURER`], instantiated by `AudioComponentInstanceNew`.
/// Registration cannot be undone, so it happens once, however often this is
/// called.
///
/// # Panics
///
/// When AudioToolbox refuses the registration.
pub fn register_au() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| register(AU_SUBTYPE, 0));
}

/// Registers a second copy of the unit under [`AU_ASYNC_SUBTYPE`] whose
/// component flags carry `kAudioComponentFlag_RequiresAsyncInstantiation`, the
/// flag of a component `AudioComponentInstanceNew` must refuse. Once, as
/// [`register_au`].
///
/// # Panics
///
/// When AudioToolbox refuses the registration.
pub fn register_au_async_only() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        register(
            AU_ASYNC_SUBTYPE,
            sys::kAudioComponentFlag_RequiresAsyncInstantiation,
        )
    });
}

fn register(sub_type: [u8; 4], flags: u32) {
    let desc = sys::AudioComponentDescription {
        componentType: u32::from_be_bytes(AU_TYPE),
        componentSubType: u32::from_be_bytes(sub_type),
        componentManufacturer: u32::from_be_bytes(AU_MANUFACTURER),
        componentFlags: flags,
        componentFlagsMask: 0,
    };
    let name = CFString::new(AU_NAME);
    // SAFETY: `desc` is complete, AudioToolbox copies the name, and the factory
    // is a `'static` function of the documented signature.
    let component = unsafe {
        AudioComponentRegister(
            &desc,
            name.as_concrete_TypeRef().cast(),
            AU_VERSION,
            TuttiSharedAuFactory,
        )
    };
    assert!(
        !component.is_null(),
        "AudioComponentRegister refused the shared plugin"
    );
}
