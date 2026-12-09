//! Render-time buffer management.

#![cfg(target_os = "macos")]

use std::os::raw::c_void;

use tutti_buffers::{Planes, PlanesMut, Sample};
use tutti_plugin_types::ChannelLayout;
use tutti_rt::{Counter, CounterWriter, PanicTally, counter};
use tutti_units::Losses;

use coreaudio_sys::{AudioBuffer, AudioBufferList, AudioTimeStamp, AudioUnitRenderActionFlags};

use crate::callback::{Guarded, with_state_mut};
use crate::error::{Error, Result, check};
use crate::property::{Element, Scope, SetRenderCallback};
use crate::status::{CANNOT_DO_IN_CURRENT_CONTEXT, UNINITIALIZED};
use crate::unit::Unit;

/// Input/output channel layouts for an AU.
///
/// [`ChannelLayout`] cannot represent a zero channel count, so the
/// "has an input bus at all" distinction (effect vs. generator/instrument) is
/// carried by [`BusLayout::input_elements`]; `inputs` is meaningful only when
/// that count is above zero.
#[derive(Debug, Clone, Copy)]
pub struct BusLayout {
    /// Channel layout of input bus 0, the one bus the host stages. Meaningful
    /// only when [`BusLayout::input_elements`] is above zero; generators and
    /// instruments have no input bus.
    pub inputs: ChannelLayout,
    /// Output channel layout.
    pub outputs: ChannelLayout,
    /// How many input elements the AU reports (`kAudioUnitProperty_ElementCount`
    /// on the input scope); effects have one or more, generators and
    /// instruments none. The render callback is installed on each of them, and
    /// only bus 0 is staged: a pull on any other is answered with silence.
    pub input_elements: u32,
}

/// Bytes every channel of an [`AlignedChannels`] starts on (`process.au#5`).
const CHANNEL_ALIGN: usize = 16;

/// Floats per [`CHANNEL_ALIGN`] bytes.
const ALIGN_LANES: usize = CHANNEL_ALIGN / std::mem::size_of::<f32>();

/// Planar `f32` channel storage whose every channel starts on a 16-byte
/// boundary, allocated once.
///
/// The one owner of the alignment guarantee the AU's buffer lists carry: each
/// channel is its own allocation, padded so its first frame is aligned, whatever
/// the block size.
pub(crate) struct AlignedChannels {
    channels: Box<[Channel]>,
    frames: usize,
}

/// One channel: the allocation and the floats before its first frame.
struct Channel {
    samples: Box<[f32]>,
    lead: usize,
}

impl Channel {
    fn new(frames: usize) -> Self {
        let samples = vec![0.0f32; frames + ALIGN_LANES - 1].into_boxed_slice();
        // A `Box<[f32]>` is 4-aligned, so the lead-in is below `ALIGN_LANES`.
        let lead = samples.as_ptr().align_offset(CHANNEL_ALIGN);
        assert!(
            lead < ALIGN_LANES,
            "a heap slice of f32 aligns within 3 floats"
        );
        Self { samples, lead }
    }
}

impl AlignedChannels {
    /// `channels` channels of `frames` zeroed frames each.
    pub(crate) fn new(channels: usize, frames: usize) -> Self {
        Self {
            channels: (0..channels).map(|_| Channel::new(frames)).collect(),
            frames,
        }
    }

    /// Channel `ch`, or `None` past the last.
    pub(crate) fn get(&self, ch: usize) -> Option<&[f32]> {
        let channel = self.channels.get(ch)?;
        channel
            .samples
            .get(channel.lead..channel.lead + self.frames)
    }

    /// Channel `ch` mutably, or `None` past the last.
    pub(crate) fn get_mut(&mut self, ch: usize) -> Option<&mut [f32]> {
        let channel = self.channels.get_mut(ch)?;
        channel
            .samples
            .get_mut(channel.lead..channel.lead + self.frames)
    }

    /// Every channel, in order.
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut [f32]> {
        let frames = self.frames;
        self.channels
            .iter_mut()
            .map(move |channel| &mut channel.samples[channel.lead..channel.lead + frames])
    }
}

/// Byte size of an `AudioBufferList` carrying `n` trailing `AudioBuffer`s.
pub(crate) const fn buffer_list_bytes(n: usize) -> usize {
    std::mem::offset_of!(AudioBufferList, mBuffers) + n * std::mem::size_of::<AudioBuffer>()
}

/// 8-byte-aligned allocation unit for the `AudioBufferList` slab.
///
/// `Box<[u8]>` is only 1-byte aligned; `AudioBufferList` needs
/// `align_of::<AudioBufferList>()` (8 on every Apple platform). Backing the
/// slab with `u64` gives that alignment for free without a manual
/// `alloc`/`dealloc` pair.
type AblWord = u64;

const _: () = assert!(std::mem::align_of::<AblWord>() >= std::mem::align_of::<AudioBufferList>());

/// Backing storage for an `AudioBufferList` plus its trailing `AudioBuffer`s.
///
/// The real C struct ends with a flexible-array member, so this allocates a
/// correctly-sized, correctly-aligned slab and reinterprets it.
pub(crate) struct RenderBufferList {
    storage: Box<[AblWord]>,
    channels: ChannelLayout,
}

impl RenderBufferList {
    pub(crate) fn new(channels: ChannelLayout) -> Self {
        let bytes = buffer_list_bytes(channels.count() as usize);
        let words = bytes.div_ceil(std::mem::size_of::<AblWord>());
        Self {
            storage: vec![0 as AblWord; words].into_boxed_slice(),
            channels,
        }
    }

    /// Point the list at `buffers` (one aligned channel each) and return a
    /// pointer suitable for `AudioUnitRender` or the input render callback.
    pub(crate) fn bind(
        &mut self,
        buffers: &mut AlignedChannels,
        frames: u32,
    ) -> *mut AudioBufferList {
        // `storage` is 8-aligned (see `AblWord`) and `buffer_list_bytes` long,
        // so this cast and every trailing `mBuffers[ch]` write below stay in
        // bounds for `ch < channels.count()`.
        let ptr = self.storage.as_mut_ptr() as *mut AudioBufferList;
        // SAFETY: `storage` is zeroed, 8-aligned and `buffer_list_bytes` long
        // for `channels.count()` buffers, so the header and each `mBuffers[ch]`
        // written below (`ch < count`) are in bounds and aligned; the storage is
        // exclusively ours (`&mut self`).
        unsafe {
            (*ptr).mNumberBuffers = self.channels.count() as u32;
            for (ch, buf) in buffers
                .iter_mut()
                .take(self.channels.count() as usize)
                .enumerate()
            {
                let audio_buf = &mut *((&mut (*ptr).mBuffers[0] as *mut AudioBuffer).add(ch));
                audio_buf.mNumberChannels = 1;
                // Multiply in `usize`, then narrow — `as` binds tighter than
                // `*`, so `frames * size_of::<f32>() as u32` multiplies two
                // u32s and wraps for `frames > u32::MAX / 4`, handing the
                // plugin a byte size far smaller than the buffer it is given.
                // the host's `process` rejects `num_frames > block_size`
                // before reaching here, so this is not reachable today; `bind`
                // is public and should not depend on a caller's guard for it.
                // Same form as `instance.rs`'s output-size report.
                audio_buf.mDataByteSize =
                    u32::try_from(frames as usize * std::mem::size_of::<f32>()).unwrap_or(u32::MAX);
                audio_buf.mData = buf.as_mut_ptr() as *mut c_void;
            }
        }
        ptr
    }
}

/// Iterates the `AudioBuffer`s inside a raw `AudioBufferList`.
///
/// # Safety
/// `abl` must be a valid, well-formed `AudioBufferList` with at least
/// `number_buffers` trailing `AudioBuffer`s in contiguous memory.
pub(crate) unsafe fn iter_buffers_mut<'a>(
    abl: *mut AudioBufferList,
) -> impl Iterator<Item = &'a mut AudioBuffer> {
    // SAFETY: the caller's contract.
    let count = unsafe { (*abl).mNumberBuffers } as usize;
    // SAFETY: the caller's contract.
    let base = unsafe { &mut (*abl).mBuffers[0] } as *mut AudioBuffer;
    // SAFETY: each `base.add(i)` is one of the `count` buffers (the caller's
    // contract), distinct from the others, so the `&mut` borrows do not alias.
    (0..count).map(move |i| unsafe { &mut *base.add(i) })
}

/// Render scratch area: output buffers, input buffers, and the sample position
/// used for timestamps.
pub(crate) struct RenderScratch {
    list: RenderBufferList,
    pub outputs: AlignedChannels,
    pub inputs: AlignedChannels,
    /// Channels of zeros the same shape as `inputs`, which a pull that asks for
    /// a pointer outside the staged block is pointed at.
    silence: AlignedChannels,
    /// The answers pulls with null buffers are pointed at when they start
    /// inside or before the staged block: leading zeros, then the staged frames,
    /// then zeros. [`ANSWER_SLOTS`] groups of `stride` channels shaped like
    /// `inputs`, so a pointer is 16-byte aligned and a pull's answer is not
    /// rewritten by a later pull of the same render.
    answer: AlignedChannels,
    /// Channels per answer slot: `inputs`' channel count.
    stride: usize,
    /// Answer slots the render's pulls have taken; returns to zero each block.
    answer_pulls: usize,
    /// Pulls refused for want of an answer slot, counted where they happen.
    refused: CounterWriter<Losses>,
    /// The reader of `refused`, which [`Renderer::refused_pulls`] hands out.
    refused_pulls: Counter<Losses>,
    /// Advances by one block per render and returns to zero on
    /// [`reset_position`](Self::reset_position); see that method for why a
    /// discontinuity restarts it rather than seeking it.
    sample_position: f64,
    /// The sample time of the block being rendered: the unit's pull time stamps
    /// are read relative to it.
    block_start: f64,
    /// Whether [`stage_input`](Self::stage_input) has staged a block. Until it
    /// has, every pull is answered with flagged silence.
    staged: bool,
    /// Contains a panic in the unit's input callback.
    panics: PanicTally,
}

impl Guarded for RenderScratch {
    fn panics(&self) -> &PanicTally {
        &self.panics
    }
}

impl RenderScratch {
    pub(crate) fn new(layout: BusLayout, block_size: u32, panics: PanicTally) -> Self {
        let (refused, refused_pulls) = counter::<Losses>();
        let out_ch = layout.outputs.count() as usize;
        let in_ch = if layout.input_elements > 0 {
            layout.inputs.count() as usize
        } else {
            0
        };
        let size = block_size as usize;

        // Allocate at least as many input channels as outputs so effects that
        // report 0 input channels but still pull stereo input don't OOB.
        Self {
            list: RenderBufferList::new(layout.outputs),
            outputs: AlignedChannels::new(out_ch, size),
            inputs: AlignedChannels::new(in_ch.max(out_ch), size),
            silence: AlignedChannels::new(in_ch.max(out_ch), size),
            answer: AlignedChannels::new(in_ch.max(out_ch) * ANSWER_SLOTS, size),
            stride: in_ch.max(out_ch),
            answer_pulls: 0,
            refused,
            refused_pulls,
            sample_position: 0.0,
            block_start: 0.0,
            staged: false,
            panics,
        }
    }

    pub(crate) fn bind_output(&mut self, frames: u32) -> *mut AudioBufferList {
        self.list.bind(&mut self.outputs, frames)
    }

    /// Stages one block of input as bus 0's answer to the unit's pulls: converts
    /// up to `input.frames()` frames of each input plane into the scratch's
    /// input channel of the same index, and zeroes every frame the caller did
    /// not supply (the rest of a short plane, and a channel with no plane), so
    /// a pull past the staged frames reads silence and never an earlier block.
    /// The AU renders in f32, so a 64-bit caller is narrowed here, against
    /// scratch that already exists (AUv2 has no f64 render entry point:
    /// `AudioUnitRender` takes an `AudioBufferList` of `Float32`). A plane past
    /// the scratch's channels is not staged.
    pub(crate) fn stage_input<S: Sample>(&mut self, input: Planes<'_, S>) {
        for (ch, dst) in self.inputs.iter_mut().enumerate() {
            let supplied = input.get_plane(ch).map_or(&[][..], |plane| plane.samples());
            let n = supplied.len().min(dst.len());
            for (d, &s) in dst.iter_mut().zip(supplied) {
                *d = s.convert_to();
            }
            dst[n..].fill(f32::SILENCE);
        }
        self.staged = true;
    }

    /// Converts the rendered block out, up to `output.frames()` frames per
    /// plane, widening for a 64-bit caller. A plane past the scratch's
    /// channels keeps what it held.
    pub(crate) fn emit_output<S: Sample>(&self, output: &mut PlanesMut<'_, '_, S>) {
        for (ch, plane) in output.iter_mut().enumerate() {
            if let Some(src) = self.outputs.get(ch) {
                for (d, &s) in plane.into_samples_mut().iter_mut().zip(src) {
                    *d = s.convert_to();
                }
            }
        }
    }

    /// Returns the pre-advance sample position and move the cursor forward by
    /// `frames`. The pre-advance value is what AudioToolbox expects for the
    /// current block's timestamp.
    pub(crate) fn advance(&mut self, frames: u32) -> f64 {
        let prev = self.sample_position;
        self.sample_position += frames as f64;
        self.block_start = prev;
        self.answer_pulls = 0;
        prev
    }

    /// Sends the render cursor back to zero, so the next block's `mSampleTime`
    /// starts a fresh run rather than continuing the previous one.
    ///
    /// Zero rather than a host-supplied playhead. `mSampleTime` is documented
    /// as the stamp that lets an AU "determine without doubt that this is the
    /// same render operation" (`AUComponent.h`, `AudioUnitRender`) — a
    /// per-instance render clock, not a position on the project timeline. The
    /// timeline has its own channel, `outCurrentSampleInTimeLine` on the
    /// transport callbacks, which an AU asks for separately and which
    /// `TransportState::set_transport`
    /// publishes. Writing a playhead here would answer that question twice, in
    /// two places, with no way for an AU to tell which clock it received.
    ///
    /// Also drops the staged input, so a render after the reset that stages
    /// nothing never replays the block staged before it.
    pub(crate) fn reset_position(&mut self) {
        self.sample_position = 0.0;
        self.staged = false;
    }

    /// Ends a block: its staged input is spent, so a render that stages nothing
    /// answers every pull with flagged silence.
    fn end_block(&mut self) {
        self.staged = false;
    }

    /// The position the next block will be stamped with.
    #[cfg(test)]
    pub(crate) fn position(&self) -> f64 {
        self.sample_position
    }
}

// ---------------------------------------------------------------- Renderer

/// A timestamp that is valid by sample time only, which is all a pull render
/// needs.
fn timestamp_at(sample_time: f64) -> AudioTimeStamp {
    AudioTimeStamp {
        mSampleTime: sample_time,
        mFlags: coreaudio_sys::kAudioTimeStampSampleTimeValid,
        ..Default::default()
    }
}

/// Pull-model rendering of an initialized unit: the scratch buffers, the
/// timestamp cursor, and the input render callback that feeds an effect.
///
/// The unit's input callback holds a pointer to the scratch, so the scratch is
/// heap-pinned and owned here, and dropping the renderer withdraws the callback
/// before the scratch is freed. A block's work is `stage_input`, `render`,
/// `emit_output`; none of them allocates.
pub struct Renderer {
    unit: Unit,
    scratch: std::ptr::NonNull<RenderScratch>,
    callback_installs: std::sync::atomic::AtomicU32,
    /// How many input elements the callback is set on; the drop withdraws it
    /// from exactly those.
    installed_elements: u32,
    block_size: u32,
    /// How many input elements the callback serves (`BusLayout::input_elements`).
    input_elements: u32,
}

impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer").finish_non_exhaustive()
    }
}

// SAFETY: the scratch is owned by the renderer (a leaked `Box` it frees in
// `Drop`) and is reached only through `&mut self` methods and the unit's input
// callback, which runs inside `render` on the calling thread; the `Unit` is
// `Send`. Moving the renderer to another thread moves its sole owner.
unsafe impl Send for Renderer {}

impl Renderer {
    /// Allocates the scratch for `layout` and `block_size` frames, its input
    /// callback contained by `panics`. Nothing is installed on the unit yet.
    pub fn new(unit: &Unit, layout: BusLayout, block_size: u32, panics: PanicTally) -> Self {
        let scratch = Box::new(RenderScratch::new(layout, block_size, panics));
        Self {
            unit: unit.clone(),
            // `Box::into_raw` never returns null.
            scratch: std::ptr::NonNull::from(Box::leak(scratch)),
            callback_installs: std::sync::atomic::AtomicU32::new(0),
            installed_elements: 0,
            block_size,
            input_elements: layout.input_elements,
        }
    }

    /// The scratch, for this renderer's own methods.
    fn scratch(&mut self) -> &mut RenderScratch {
        // SAFETY: the pointer is a live leaked box owned by `self`; `&mut self`
        // makes this the only borrow, and the input callback (the one other
        // reader) runs only inside `render`, where no borrow from here is held.
        unsafe { self.scratch.as_mut() }
    }

    /// Points every input element the layout counts at this renderer's input
    /// buffers (`kAudioUnitProperty_SetRenderCallback`). Only a unit with an
    /// input bus needs it.
    ///
    /// # Errors
    /// The `OSStatus` of the first write that fails.
    pub fn install_input_callback(&mut self) -> Result<()> {
        self.callback_installs
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let callback = coreaudio_sys::AURenderCallbackStruct {
            inputProc: Some(au_input_render_callback),
            inputProcRefCon: self.scratch.as_ptr().cast::<c_void>(),
        };
        for element in 0..self.input_elements {
            self.unit
                .set::<SetRenderCallback>(Scope::INPUT, Element(element), &callback)?;
            self.installed_elements = self.installed_elements.max(element + 1);
        }
        Ok(())
    }

    /// How many times the input callback has been installed.
    pub fn input_callback_installs(&self) -> u32 {
        self.callback_installs
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Converts the caller's input planes into the input buffers the callback
    /// serves.
    pub fn stage_input<S: Sample>(&mut self, input: Planes<'_, S>) {
        self.scratch().stage_input(input);
    }

    /// Converts the rendered block out into the caller's output planes.
    pub fn emit_output<S: Sample>(&mut self, output: &mut PlanesMut<'_, '_, S>) {
        self.scratch().emit_output(output);
    }

    /// The count of input pulls the unit made that were refused for want of an
    /// answer slot: the unit heard an error for each. Cumulative; a reader keeps
    /// its own cursor (`Counter::take_since`).
    pub fn refused_pulls(&self) -> Counter<Losses> {
        // SAFETY: the pointer is a live leaked box owned by `self`; this reads
        // a field only the construction wrote, on the control side before any
        // render writes the scratch.
        unsafe { self.scratch.as_ref() }.refused_pulls.clone()
    }

    /// Sends the render cursor back to zero (see `reset` on the unit).
    pub fn reset_position(&mut self) {
        self.scratch().reset_position();
    }

    /// Renders `frames` frames (`AudioUnitRender`) into the output buffers. The
    /// unit's `OutputIsSilence` flag is not read: the buffers are the output.
    ///
    /// # Errors
    /// [`Error::BlockTooLarge`] when `frames` exceeds the block size the buffers
    /// were sized for (nothing is rendered), else [`Error::RenderFailed`] with
    /// the status of `AudioUnitRender`; the control side reads the unit's
    /// last-render-error property ([`Unit::last_render_error`]).
    pub fn render(&mut self, frames: u32) -> Result<()> {
        if frames > self.block_size {
            return Err(Error::BlockTooLarge {
                frames,
                max: self.block_size,
            });
        }
        // The guard borrows `self.unit` until it drops, so the scratch is
        // reached through a copy of the pointer taken before it.
        let mut scratch_ptr = self.scratch;
        let Some(in_flight) = self.unit.rendering() else {
            return Err(uninitialized("AudioUnitRender"));
        };
        let (abl, sample_time) = {
            // SAFETY: the pointer is a live leaked box that lives until `Drop`,
            // and `render` has `&mut self`, so no other borrow of it exists; the
            // borrow ends with this block, before the input callback can read.
            let scratch = unsafe { scratch_ptr.as_mut() };
            let abl = scratch.bind_output(frames);
            (abl, scratch.advance(frames))
        };
        let timestamp = timestamp_at(sample_time);
        let mut flags: AudioUnitRenderActionFlags = 0;
        // SAFETY: `abl` points at the scratch's list, bound to buffers of at
        // least `frames` frames (the caller's contract); `timestamp` and `flags`
        // are live for the call. The scratch is not borrowed across it, because
        // the input callback may read it from inside the call.
        let status = unsafe {
            coreaudio_sys::AudioUnitRender(self.unit.raw(), &mut flags, &timestamp, 0, frames, abl)
        };
        drop(in_flight);
        self.scratch().end_block();
        check_render("AudioUnitRender", status)?;
        Ok(())
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if self.installed_elements > 0 {
            // Withdraw the callback before the scratch it points at is freed:
            // a real proc with a null refcon, which the callback answers
            // "nothing to read". The status is ignored; this is teardown, and
            // the unit renders only through this renderer.
            let withdrawn = coreaudio_sys::AURenderCallbackStruct {
                inputProc: Some(au_input_render_callback),
                inputProcRefCon: std::ptr::null_mut(),
            };
            let withdrawn = (0..self.installed_elements).try_for_each(|element| {
                self.unit
                    .set::<SetRenderCallback>(Scope::INPUT, Element(element), &withdrawn)
            });
            if withdrawn.is_err() {
                // The unit may still hold the pointer, and other `Unit` clones
                // can keep it alive and rendering: leak the scratch rather than
                // free memory the callback could read.
                return;
            }
        }
        // SAFETY: `scratch` is the leaked box from `new`, freed exactly once
        // here, after the callback that read it was withdrawn (or never set).
        drop(unsafe { Box::from_raw(self.scratch.as_ptr()) });
    }
}

/// The unit's input render callback: answers one pull of the unit's input.
///
/// The pull names a bus, a sample time and a frame count, and is answered for
/// those: bus 0 from the staged block at `mSampleTime - block start`, in any
/// number of pulls per render (the staged block is not consumed), and silence
/// for every other bus and for a block nothing was staged for, flagged
/// `kAudioUnitRenderAction_OutputIsSilence` in `io_action_flags`. The raw
/// `u32` bus, `f64` time and `OSStatus` are the AudioToolbox boundary.
unsafe extern "C" fn au_input_render_callback(
    in_ref_con: *mut c_void,
    io_action_flags: *mut AudioUnitRenderActionFlags,
    in_time_stamp: *const AudioTimeStamp,
    in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut AudioBufferList,
) -> i32 {
    // SAFETY: `in_ref_con` is the `RenderScratch` `install_input_callback`
    // registered (null once withdrawn); `io_data` is the unit's own list for
    // this pull, checked for null below; `in_time_stamp` is the unit's stamp or
    // null, and `io_action_flags` its flags word or null, each checked.
    unsafe {
        with_state_mut::<RenderScratch, _>(
            in_ref_con,
            -1,
            CANNOT_DO_IN_CURRENT_CONTEXT,
            |scratch| {
                if io_data.is_null() {
                    return -1;
                }
                // A stamp without a valid sample time asks from the block's start.
                let sample_time = in_time_stamp
                    .as_ref()
                    .filter(|ts| ts.mFlags & coreaudio_sys::kAudioTimeStampSampleTimeValid != 0)
                    .map_or(scratch.block_start, |ts| ts.mSampleTime);
                let pull = Pull {
                    bus: in_bus_number,
                    offset: sample_time - scratch.block_start,
                    frames: in_number_frames as usize,
                };
                let (status, silent) = fill_input(scratch, pull, io_data);
                if silent && let Some(flags) = io_action_flags.as_mut() {
                    *flags |= coreaudio_sys::kAudioUnitRenderAction_OutputIsSilence;
                }
                status
            },
        )
    }
}

/// Pulls per render that a null-`mData` answer is kept apart for; a pull past
/// it is refused, never answered over an earlier one's pointer.
const ANSWER_SLOTS: usize = 8;

/// What the unit asked of the host's input in one pull.
#[derive(Clone, Copy)]
struct Pull {
    /// The input element.
    bus: u32,
    /// Frames from the block's start to the first frame asked for; negative
    /// before the block, NaN when the time stamp was.
    offset: f64,
    /// Frames asked for.
    frames: usize,
}

impl RenderScratch {
    /// Where `pull` lands in the staged block: the frames of zeros that lead the
    /// answer and the block frame that follows them. `None` for a pull that
    /// reaches no staged frame: another bus, nothing staged, a NaN offset, or a
    /// request wholly outside the block.
    fn window(&self, pull: Pull) -> Option<(usize, usize)> {
        if pull.bus != 0 || !self.staged || pull.offset.is_nan() {
            return None;
        }
        // Sample times are whole frames; the cast saturates a huge offset.
        let from = pull.offset.round() as i64;
        let lead = usize::try_from(from.saturating_neg()).unwrap_or(0);
        let skip = usize::try_from(from).unwrap_or(0);
        (lead < pull.frames && skip < self.inputs.frames).then_some((lead, skip))
    }
}

/// Writes a pull's answer into `out`: `lead` frames of silence, then the staged
/// frames, then silence, `requested` frames in all (fewer when `out` is shorter).
fn answered<'a>(
    out: &'a mut [f32],
    staged: &[f32],
    requested: usize,
    lead: usize,
) -> &'a mut [f32] {
    let end = requested.min(out.len());
    let lead = lead.min(end);
    let n = requested
        .saturating_sub(lead)
        .min(staged.len())
        .min(end - lead);
    out[..lead].fill(f32::SILENCE);
    out[lead..lead + n].copy_from_slice(&staged[..n]);
    out[lead + n..end].fill(f32::SILENCE);
    out
}

/// Serves `pull` into the unit's buffer list, and says whether the answer is
/// silent by construction.
///
/// A buffer with a non-null `mData` is zeroed and then filled in place with the
/// frames of the block the pull covers. One with a **null** `mData` is the unit
/// asking the callback to supply the pointers (`AUComponent.h`,
/// `AudioUnitRender`: "if the mData pointers are null, then the audio unit can
/// provide pointers to its own buffers"; the callback is the same contract seen
/// from the provider's side), so it is pointed at this pull's answer slot: the
/// staged channel from the pulled frame, with zeros before and after it, or at
/// a channel of zeros when the pull does not start inside the block. A buffer
/// past the staged channels is answered with no data. Each pull of a render keeps its own
/// answer ([`ANSWER_SLOTS`] of them), so a pointer a unit holds across pulls
/// stays valid to the render's end; a pull past them fails. Answering a null buffer with zero
/// bytes and `noErr` made the unit hear silence with no error.
/// An interleaved list (`mNumberChannels` above one) cannot be pointed at a
/// planar channel; the stream format this crate sets is planar, so it is
/// answered with no data rather than a wrong layout.
///
/// # Safety
/// `io_data` is a valid buffer list whose buffers' `mData` hold
/// `mDataByteSize` bytes where it is non-null.
unsafe fn fill_input(
    scratch: &mut RenderScratch,
    pull: Pull,
    io_data: *mut AudioBufferList,
) -> (i32, bool) {
    let requested = pull.frames;
    let window = scratch.window(pull);
    // The answer slot of this pull, taken at its first null buffer.
    let mut slot: Option<Option<usize>> = None;
    let mut status = 0;

    // SAFETY: the caller's contract on `io_data`.
    for (ch, buf) in unsafe { iter_buffers_mut(io_data) }.enumerate() {
        if buf.mData.is_null() {
            let planar = buf.mNumberChannels <= 1;
            let supplied = match window {
                Some((lead, skip)) => {
                    let taken = *slot.get_or_insert_with(|| {
                        let n = scratch.answer_pulls;
                        (n < ANSWER_SLOTS).then(|| {
                            scratch.answer_pulls += 1;
                            n
                        })
                    });
                    if taken.is_none() && status == 0 {
                        status = -1;
                        scratch.refused.add(Losses::refused(1));
                    }
                    taken
                        .filter(|_| ch < scratch.stride)
                        .and_then(|n| scratch.answer.get_mut(n * scratch.stride + ch))
                        .map(|out| {
                            let staged = scratch.inputs.get(ch).map_or(&[][..], |c| &c[skip..]);
                            answered(out, staged, requested, lead)
                        })
                }
                None => {
                    // A unit may process a null-pointer pull's buffers in place.
                    let mut silence = scratch.silence.get_mut(ch);
                    if let Some(c) = silence.as_deref_mut() {
                        c.fill(f32::SILENCE);
                    }
                    silence
                }
            };
            match supplied {
                Some(src) if planar => {
                    let frames = requested.min(src.len());
                    buf.mNumberChannels = 1;
                    buf.mData = src.as_mut_ptr().cast::<c_void>();
                    buf.mDataByteSize = (frames * std::mem::size_of::<f32>()) as u32;
                }
                _ => buf.mDataByteSize = 0,
            }
            continue;
        }
        let per_channel = (buf.mNumberChannels as usize).max(1);
        let capacity_frames =
            buf.mDataByteSize as usize / (std::mem::size_of::<f32>() * per_channel);
        let frames = requested.min(capacity_frames);
        if frames == 0 {
            buf.mDataByteSize = 0;
            continue;
        }

        // SAFETY: `mData` is non-null and holds `mDataByteSize` bytes, of which
        // `frames` f32s fit (`capacity_frames` above).
        let dst = unsafe { std::slice::from_raw_parts_mut(buf.mData as *mut f32, frames) };
        dst.fill(f32::SILENCE);
        if let Some((lead, skip)) = window
            && let Some(src) = scratch.inputs.get(ch)
            && let Some(room) = dst.get_mut(lead..)
        {
            let tail = &src[skip..];
            let n = room.len().min(tail.len());
            room[..n].copy_from_slice(&tail[..n]);
        }
        buf.mDataByteSize = (frames * std::mem::size_of::<f32>() * per_channel) as u32;
    }
    (status, window.is_none())
}

// ------------------------------------------------------------------ push render

/// Pre-allocated buffer lists for the push render path.
///
/// One `AudioBufferList` slab per bus, each pointing at that bus's own channel
/// storage, all allocated once at construction so [`process_push`] and
/// [`process_push_multiple`] can bind and render without touching the
/// allocator: the push calls run on the audio thread, and a `Vec` grown per
/// block is an allocator acquisition every 1.3 ms at 48 kHz / 64 frames.
pub struct PushScratch {
    /// One `AudioBufferList` slab per input bus. 8-aligned `u64` backing for the
    /// reason the render scratch's `AblWord` documents: `AudioBufferList` needs
    /// 8-byte alignment and a `Box<[u8]>` gives only 1.
    input_slabs: Vec<Box<[u64]>>,
    /// Per-input-bus planar channel storage, each channel 16-byte aligned:
    /// `input_audio[bus][channel][frame]`.
    input_audio: Vec<AlignedChannels>,
    /// One slab per output bus, as `input_slabs`.
    output_slabs: Vec<Box<[u64]>>,
    /// Per-output-bus planar channel storage.
    output_audio: Vec<AlignedChannels>,
    /// `*const AudioBufferList` per input bus, in bus order — the array
    /// `AudioUnitProcessMultiple` takes as `inInputBufferLists`. A field rather
    /// than a local so the pointer array itself is not built per block.
    input_ptrs: Vec<*const AudioBufferList>,
    /// `*mut AudioBufferList` per output bus, for `ioOutputBufferLists`.
    output_ptrs: Vec<*mut AudioBufferList>,
    /// Channel width of each input bus, parallel to `input_audio`.
    input_widths: Vec<ChannelLayout>,
    /// Channel width of each output bus.
    output_widths: Vec<ChannelLayout>,
    /// Frames each bus's channel vectors were sized for — the bound the render
    /// functions enforce.
    block_size: u32,
    /// Sample cursor for the render timestamp, mirroring the pull path's. The
    /// push path keeps its **own** rather than sharing: they are separate render
    /// sessions, and one shared cursor would make the timestamps of whichever
    /// path was not driving jump forward, which an AU whose internal LFO is
    /// phased off `mSampleTime` hears as a discontinuity.
    ///
    /// Advances by one block per render and returns to zero on
    /// [`reset_position`](PushScratch::reset_position).
    sample_position: f64,
}

impl std::fmt::Debug for PushScratch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushScratch")
            .field("block_size", &self.block_size)
            .field("sample_position", &self.sample_position)
            .finish_non_exhaustive()
    }
}

impl PushScratch {
    /// Allocates for the given per-bus input and output widths.
    ///
    /// An empty `inputs` is legal and is what an instrument gets; it makes
    /// [`process_push_multiple`] pass a zero-length input array, which is what
    /// AudioToolbox expects for a unit with no input elements.
    ///
    /// # Panics
    /// On a zero `block_size`, which would size every channel vector to empty
    /// and make each render a no-op that still reported success — the same
    /// degenerate value
    /// the host's `set_block_size`
    /// refuses.
    pub fn new(inputs: &[ChannelLayout], outputs: &[ChannelLayout], block_size: u32) -> Self {
        assert!(block_size > 0, "PushScratch block_size must be non-zero");
        let frames = block_size as usize;

        let alloc_slab = |layout: ChannelLayout| -> Box<[u64]> {
            let bytes = buffer_list_bytes(layout.count() as usize);
            let words = bytes.div_ceil(std::mem::size_of::<u64>());
            vec![0u64; words].into_boxed_slice()
        };
        let alloc_audio =
            |layout: ChannelLayout| AlignedChannels::new(layout.count() as usize, frames);

        let mut me = Self {
            input_slabs: inputs.iter().copied().map(alloc_slab).collect(),
            input_audio: inputs.iter().copied().map(alloc_audio).collect(),
            output_slabs: outputs.iter().copied().map(alloc_slab).collect(),
            output_audio: outputs.iter().copied().map(alloc_audio).collect(),
            input_ptrs: vec![std::ptr::null(); inputs.len()],
            output_ptrs: vec![std::ptr::null_mut(); outputs.len()],
            input_widths: inputs.to_vec(),
            output_widths: outputs.to_vec(),
            block_size,
            sample_position: 0.0,
        };
        // Fill the pointer arrays once. The slabs are boxed, so their addresses
        // stay stable across a move of `PushScratch` itself — same property
        // the `Renderer` scratch relies on. Recomputing per block would be correct
        // but pointless work on the RT path.
        for (i, slab) in me.input_slabs.iter_mut().enumerate() {
            me.input_ptrs[i] = slab.as_mut_ptr() as *const AudioBufferList;
        }
        for (i, slab) in me.output_slabs.iter_mut().enumerate() {
            me.output_ptrs[i] = slab.as_mut_ptr() as *mut AudioBufferList;
        }
        me
    }

    /// Frames this scratch was sized for.
    pub fn block_size(&self) -> u32 {
        self.block_size
    }

    /// How many input buses this scratch carries.
    pub fn input_bus_count(&self) -> usize {
        self.input_audio.len()
    }

    /// How many output buses this scratch carries.
    pub fn output_bus_count(&self) -> usize {
        self.output_audio.len()
    }

    /// Sends this scratch's render cursor back to zero.
    ///
    /// The push twin of the pull path's cursor restart, and it has to be a
    /// separate call because the two cursors are separate objects with separate
    /// owners: the pull cursor lives inside the instance, so
    /// the host's `reset` can restart it
    /// directly, while this one is host-owned — the host constructs it and
    /// lends it per render, and `reset` never sees it. A host driving the push
    /// path over a discontinuity therefore calls both, in either order; they
    /// touch disjoint state.
    pub fn reset_position(&mut self) {
        self.sample_position = 0.0;
    }

    /// Copies `src` (planar, one slice per channel) into input bus `bus`.
    ///
    /// Extra channels in `src` beyond the bus width are dropped and extra frames
    /// beyond `frames` ignored, matching the pull path's `stage_input`. Channels
    /// and frames the caller does **not** supply are zeroed rather than left
    /// holding the previous block: stale audio in an unfed sidechain channel
    /// makes a compressor duck against a signal that is no longer there, and
    /// that artefact outlives the block that caused it.
    ///
    /// Returns `false` for an out-of-range `bus`, so a caller that miscounts its
    /// buses finds out instead of silently feeding nothing into the render.
    pub fn stage_input(&mut self, bus: usize, src: &[&[f32]], frames: u32) -> bool {
        let Some(channels) = self.input_audio.get_mut(bus) else {
            return false;
        };
        let n = (frames as usize).min(self.block_size as usize);
        for (ch, dst) in channels.iter_mut().enumerate() {
            let limit = n.min(dst.len());
            match src.get(ch) {
                Some(s) => {
                    let len = limit.min(s.len());
                    dst[..len].copy_from_slice(&s[..len]);
                    // A short source is padded, not left stale — same reason an
                    // absent channel is zeroed below.
                    dst[len..limit].fill(0.0);
                }
                None => dst[..limit].fill(0.0),
            }
        }
        true
    }

    /// Copies output bus `bus` out into `dst`.
    ///
    /// Returns `false` for an out-of-range `bus`.
    pub fn emit_output(&self, bus: usize, dst: &mut [&mut [f32]], frames: u32) -> bool {
        let Some(channels) = self.output_audio.get(bus) else {
            return false;
        };
        let n = (frames as usize).min(self.block_size as usize);
        for (ch, out) in dst.iter_mut().enumerate() {
            if let Some(src) = channels.get(ch) {
                let len = n.min(out.len()).min(src.len());
                out[..len].copy_from_slice(&src[..len]);
            }
        }
        true
    }

    /// Point every input bus's `AudioBufferList` at its channel storage.
    ///
    /// The slabs and channel vectors are `self`'s own and were sized together in
    /// [`Self::new`], so the [`bind_list`] preconditions hold for every bus.
    /// The pointers written into the lists borrow `self` and are valid only
    /// until the next `&mut self` call.
    fn bind_inputs(&mut self, frames: u32) {
        for bus in 0..self.input_slabs.len() {
            let width = self.input_widths[bus];
            let ptr = self.input_slabs[bus].as_mut_ptr() as *mut AudioBufferList;
            // SAFETY: `ptr` is slab `bus`, sized for `width` buffers, and
            // `input_audio[bus]` holds `width` channels of `block_size` frames.
            unsafe { bind_list(ptr, width, &mut self.input_audio[bus], frames) };
        }
    }

    /// Point every output bus's `AudioBufferList` at its channel storage.
    ///
    /// As [`Self::bind_inputs`].
    fn bind_outputs(&mut self, frames: u32) {
        for bus in 0..self.output_slabs.len() {
            let width = self.output_widths[bus];
            let ptr = self.output_slabs[bus].as_mut_ptr() as *mut AudioBufferList;
            // SAFETY: as for `bind_inputs`, for the output slab.
            unsafe { bind_list(ptr, width, &mut self.output_audio[bus], frames) };
        }
    }

    /// Returns the pre-advance sample position and move the cursor on, exactly as
    /// the pull path's `RenderScratch::advance` does — AudioToolbox wants the
    /// block's *start* time, not its end.
    fn advance(&mut self, frames: u32) -> f64 {
        let prev = self.sample_position;
        self.sample_position += frames as f64;
        prev
    }
}

/// Fills one `AudioBufferList` in place from planar channel storage.
///
/// Written here rather than reusing `RenderBufferList::bind` because that type
/// owns its slab and its single width, whereas the push path has one slab per
/// bus with widths that differ per bus. The field math is identical —
/// see `buffer_list_bytes` for why the slab size is driven by
/// `offset_of!(AudioBufferList, mBuffers)` and not `size_of::<u32>()`, a 4-byte
/// under-allocation that put the last channel's `mData` store past the end.
///
/// # Safety
/// `list` must point at a slab of at least `buffer_list_bytes(width.count())`
/// bytes, aligned for `AudioBufferList`, and `channels` must hold at least
/// `width.count()` channels each at least `frames` long.
unsafe fn bind_list(
    list: *mut AudioBufferList,
    width: ChannelLayout,
    channels: &mut AlignedChannels,
    frames: u32,
) {
    let count = width.count() as usize;
    // SAFETY: the caller's contract.
    unsafe { (*list).mNumberBuffers = count as u32 };
    for (ch, buf) in channels.iter_mut().take(count).enumerate() {
        // SAFETY: `ch < width`, within the slab (the caller's contract).
        let audio_buf = unsafe { &mut *((&mut (*list).mBuffers[0] as *mut AudioBuffer).add(ch)) };
        audio_buf.mNumberChannels = 1;
        // Multiply in `usize` then narrow, for the reason `RenderBufferList::bind`
        // spells out: `frames * size_of::<f32>() as u32` binds the cast tighter
        // than the multiply, wraps for absurd frame counts, and hands the AU a
        // byte size smaller than the buffer it was given.
        audio_buf.mDataByteSize =
            u32::try_from(frames as usize * std::mem::size_of::<f32>()).unwrap_or(u32::MAX);
        audio_buf.mData = buf.as_mut_ptr() as *mut c_void;
    }
}

/// Pushes `frames` of audio through the AU with `AudioUnitProcess`.
///
/// The single-buffer-list form: input bus 0 is handed in, and the AU writes its
/// output back over the *same* list — that in-place contract is
/// `AudioUnitProcess`'s own (one `ioData` parameter, named "io" in Apple's
/// header), not a choice made here. So [`PushScratch::stage_input`] must have
/// been called on bus 0 first, and this function copies the AU's result across
/// into output bus 0 itself, so [`PushScratch::emit_output`]`(0, ..)` means the
/// same thing whichever push function produced the audio.
///
/// # Errors
/// * `Error::BlockTooLarge` if `frames` exceeds the scratch's block size, and
///   `Error::MissingBus` if the scratch has no input bus 0 / no output bus 0.
///   The frame bound is
///   checked here rather than left to the AU because the host owns the buffer:
///   `bind_list` would report `frames * 4` bytes for storage sized to
///   `block_size`, and the AU would write past it. (The AU *also* refuses —
///   measured `-10874`, `kAudioUnitErr_TooManyFramesToProcess`, for a 256-frame
///   render on a 64-frame AUDelay — but only after being handed a buffer list
///   that lies about its size.)
/// * `Error::RenderFailed` with the call's status when
///   `AudioUnitProcess` itself fails, which for most units means `unimpErr`.
///
pub fn process_push(
    unit: &Unit,
    scratch: &mut PushScratch,
    frames: u32,
) -> Result<AudioUnitRenderActionFlags> {
    if frames > scratch.block_size {
        return Err(Error::BlockTooLarge {
            frames,
            max: scratch.block_size,
        });
    }
    if scratch.input_audio.is_empty() || scratch.output_audio.is_empty() {
        return Err(Error::MissingBus {
            function: "AudioUnitProcess",
            needs: "one input bus and one output bus",
        });
    }

    let Some(in_flight) = unit.rendering() else {
        return Err(uninitialized("AudioUnitProcess"));
    };
    scratch.bind_inputs(frames);
    let list = scratch.input_slabs[0].as_mut_ptr() as *mut AudioBufferList;
    let timestamp = timestamp_at(scratch.advance(frames));
    let mut flags: AudioUnitRenderActionFlags = 0;

    // SAFETY: `list` is input slab 0, bound to buffers of `frames` frames by
    // `bind_inputs`, and `timestamp` and `flags` are live for the call.
    let status = unsafe {
        coreaudio_sys::AudioUnitProcess(unit.raw(), &mut flags, &timestamp, frames, list)
    };
    drop(in_flight);
    check_render("AudioUnitProcess", status)?;

    copy_in_bus0_to_out_bus0(scratch, frames);
    Ok(flags)
}

/// Copies input bus 0 into output bus 0, without allocating.
///
/// Split out of [`process_push`] only so the two borrows do not overlap: source
/// and destination live in different fields of the same struct, which index
/// expressions inline cannot express to the borrow checker.
fn copy_in_bus0_to_out_bus0(scratch: &mut PushScratch, frames: u32) {
    let n = (frames as usize).min(scratch.block_size as usize);
    let Some(src) = scratch.input_audio.first() else {
        return;
    };
    let Some(dst) = scratch.output_audio.first_mut() else {
        return;
    };
    for (ch, out) in dst.iter_mut().enumerate() {
        let limit = n.min(out.len());
        match src.get(ch) {
            Some(s) => {
                let len = limit.min(s.len());
                out[..len].copy_from_slice(&s[..len]);
                out[len..limit].fill(0.0);
            }
            None => out[..limit].fill(0.0),
        }
    }
}

/// Pushes `frames` through the AU with `AudioUnitProcessMultiple` — the sidechain
/// call.
///
/// Every input bus staged into `scratch` is handed to the AU at once and every
/// output bus written separately, so input and output do **not** alias. This is
/// the only AUv2 call that can deliver a second input bus in the same render —
/// what a sidechain is: bus 0 the signal, bus 1 the key the compressor listens
/// to.
///
/// # Errors
/// * `Error::BlockTooLarge` if `frames` exceeds the scratch's block size, and
///   `Error::MissingBus` if the scratch has no output bus at all — an AU must write somewhere, and a
///   zero-length output array is not a render.
/// * `Error::RenderFailed` carrying the call's status. An AU handed
///   more input lists than it has input elements reports
///   `kAudioUnitErr_InvalidElement` here, and one that does not implement the
///   selector reports `unimpErr`. Both surface rather than being absorbed: a
///   silently-dropped sidechain is a compressor that simply never ducks, which
///   is indistinguishable from one whose threshold is set too high.
///
pub fn process_push_multiple(
    unit: &Unit,
    scratch: &mut PushScratch,
    frames: u32,
) -> Result<AudioUnitRenderActionFlags> {
    if frames > scratch.block_size {
        return Err(Error::BlockTooLarge {
            frames,
            max: scratch.block_size,
        });
    }
    if scratch.output_audio.is_empty() {
        return Err(Error::MissingBus {
            function: "AudioUnitProcessMultiple",
            needs: "at least one output bus",
        });
    }

    let Some(in_flight) = unit.rendering() else {
        return Err(uninitialized("AudioUnitProcessMultiple"));
    };
    scratch.bind_inputs(frames);
    scratch.bind_outputs(frames);
    let timestamp = timestamp_at(scratch.advance(frames));
    let mut flags: AudioUnitRenderActionFlags = 0;

    // The pointer arrays are fields, pre-filled in `new`, so `as_mut_ptr` here
    // is a field read and nothing on this path allocates.
    let n_in = scratch.input_ptrs.len() as u32;
    let n_out = scratch.output_ptrs.len() as u32;
    // SAFETY: both pointer tables name `n_in` and `n_out` slabs bound by
    // `bind_inputs`/`bind_outputs` to buffers of `frames` frames; the timestamp
    // and flags are live for the call.
    let status = unsafe {
        coreaudio_sys::AudioUnitProcessMultiple(
            unit.raw(),
            &mut flags,
            &timestamp,
            frames,
            n_in,
            scratch.input_ptrs.as_mut_ptr(),
            n_out,
            scratch.output_ptrs.as_mut_ptr(),
        )
    };
    drop(in_flight);
    check_render("AudioUnitProcessMultiple", status)?;

    Ok(flags)
}

/// The refusal of a render on a unit that is not initialized: nothing was called.
fn uninitialized(function: &'static str) -> Error {
    Error::RenderFailed {
        function,
        status: UNINITIALIZED,
    }
}

/// `check` for a render call: a failure carries the call and its `OSStatus`, and
/// nothing else (no property read, no allocation).
fn check_render(function: &'static str, status: i32) -> Result<()> {
    check(function, status).map_err(|e| Error::RenderFailed {
        function: e.function,
        status: e.status,
    })
}

/// Every `mDataByteSize` the AU left on the output buses of the last push
/// render.
///
/// Exposed for the test suite rather than for hosts: how `tests/render/au_offline.rs`
/// observes that the AU wrote for the frame count it was asked for, without
/// reimplementing the `AudioBufferList` walk. An AU rendering fewer frames than
/// requested reports the shortfall here and nowhere else — sample values alone
/// can't distinguish "wrote 32 frames" from "wrote 64, half near zero".
///
pub fn output_byte_sizes(scratch: &PushScratch) -> Vec<u32> {
    let mut sizes = Vec::new();
    for slab in scratch.output_slabs.iter() {
        let list = slab.as_ptr().cast::<AudioBufferList>();
        // SAFETY: each slab is `buffer_list_bytes` long for its bus's width,
        // 8-aligned and bound by `bind_outputs`, so the header and `count`
        // buffers are in bounds; this only reads, through `&PushScratch`.
        let count = unsafe { (*list).mNumberBuffers } as usize;
        // SAFETY: as above.
        let base = unsafe { std::ptr::addr_of!((*list).mBuffers) }.cast::<AudioBuffer>();
        for i in 0..count {
            // SAFETY: `i < count`, within the slab.
            sizes.push(unsafe { (*base.add(i)).mDataByteSize });
        }
    }
    sizes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The callback as a unit calls it for bus 0 at the block's start, flags
    /// and time stamp unused.
    unsafe fn render_input(
        in_ref_con: *mut c_void,
        frames: u32,
        io_data: *mut AudioBufferList,
    ) -> i32 {
        // SAFETY: forwarded; each test passes what it documents.
        unsafe {
            au_input_render_callback(
                in_ref_con,
                std::ptr::null_mut(),
                std::ptr::null(),
                0,
                frames,
                io_data,
            )
        }
    }

    /// A pull of bus `bus` at `sample_time` for `frames` frames, answered into
    /// fresh planar buffers of `frames` frames each (one per scratch channel
    /// the test wants): the answered channels and the flags word the callback
    /// left.
    fn pull(
        scratch: &mut RenderScratch,
        bus: u32,
        sample_time: f64,
        frames: usize,
        channels: usize,
    ) -> (Vec<Vec<f32>>, AudioUnitRenderActionFlags) {
        let mut answer = vec![vec![f32::from_bits(0xDEAD_BEEF); frames]; channels];
        let mut descs: Vec<(*mut f32, u32)> = answer
            .iter_mut()
            .map(|c| (c.as_mut_ptr(), (frames * 4) as u32))
            .collect();
        let (_storage, abl) = make_abl(&mut descs);
        let mut flags: AudioUnitRenderActionFlags = 0;
        let ts = timestamp_at(sample_time);
        // SAFETY: the list and buffers are this function's own, live for the call.
        let status = unsafe {
            au_input_render_callback(
                (scratch as *mut RenderScratch).cast::<c_void>(),
                &mut flags,
                &ts,
                bus,
                frames as u32,
                abl,
            )
        };
        assert_eq!(status, 0);
        (answer, flags)
    }

    /// The size math must be driven by
    /// `offset_of!(AudioBufferList, mBuffers)`, never by `size_of::<u32>()`.
    /// The two differ by the 4 bytes of tail padding after `mNumberBuffers`
    /// (the struct is 8-aligned because `AudioBuffer` holds a pointer), and
    /// sizing off `u32` makes the LAST channel's `mData` store run past the end
    /// of the slab on every render — mono included. It only ever "worked"
    /// because malloc rounds 36 up to a 48-byte bucket.
    #[test]
    fn buffer_list_size_matches_the_c_abi() {
        // Ground truth, measured on macOS/arm64 against the real SDK header.
        assert_eq!(std::mem::size_of::<AudioBuffer>(), 16);
        assert_eq!(std::mem::offset_of!(AudioBufferList, mBuffers), 8);
        assert_eq!(std::mem::size_of::<AudioBufferList>(), 24);

        // The header contribution is the *offset*, strictly larger than
        // `size_of::<u32>()` because of the alignment padding after
        // `mNumberBuffers`. Sizing from the field width instead of the offset
        // under-allocates by exactly that padding, so this inequality is what
        // makes the two formulas distinguishable at all.
        assert!(
            std::mem::offset_of!(AudioBufferList, mBuffers) > std::mem::size_of::<u32>(),
            "if these were equal the old formula would have been correct"
        );

        // A 1-buffer list must be at least as large as the declared struct.
        assert!(buffer_list_bytes(1) >= std::mem::size_of::<AudioBufferList>());

        for n in 0..=8usize {
            assert_eq!(
                buffer_list_bytes(n),
                std::mem::offset_of!(AudioBufferList, mBuffers)
                    + n * std::mem::size_of::<AudioBuffer>(),
            );
        }
        // The concrete numbers: 40 for stereo, not 36.
        assert_eq!(buffer_list_bytes(2), 40);
        assert_eq!(buffer_list_bytes(1), 24);
    }

    /// The slab must be big enough AND aligned for `AudioBufferList`. A
    /// `Box<[u8]>` is only 1-byte aligned, which is UB to reinterpret as an
    /// 8-aligned struct even where it happens to work.
    ///
    /// The required size is recomputed here straight from `offset_of!` rather
    /// than reusing `buffer_list_bytes`, which is the function under test —
    /// checking it against itself would pass with any formula.
    #[test]
    fn slab_is_large_enough_and_aligned() {
        for layout in [
            ChannelLayout::MONO,
            ChannelLayout::STEREO,
            ChannelLayout::QUAD,
            ChannelLayout::from(8u16),
        ] {
            let list = RenderBufferList::new(layout);
            let n = layout.count() as usize;
            let required = std::mem::offset_of!(AudioBufferList, mBuffers)
                + n * std::mem::size_of::<AudioBuffer>();
            let bytes = std::mem::size_of_val(&*list.storage);
            assert!(
                bytes >= required,
                "slab {bytes} bytes < required {required} for {n} channels"
            );
            assert_eq!(
                list.storage.as_ptr() as usize % std::mem::align_of::<AudioBufferList>(),
                0,
                "slab must be aligned for AudioBufferList"
            );
        }
    }

    /// The render cursor advances by one block per call, returns the block's
    /// *start* frame, and goes back to zero on `reset_position`.
    ///
    /// The narrow, allocation-free half of what `tests/au_render_clock.rs`
    /// asserts against a real AU: that suite proves the timestamp the plugin
    /// receives, this one proves the arithmetic underneath it. Kept separate
    /// because the failure modes differ — a wrong `advance` and a `reset` wired
    /// to the wrong place look identical from outside.
    #[test]
    fn the_render_cursor_advances_and_restarts() {
        let mut scratch = RenderScratch::new(
            BusLayout {
                inputs: ChannelLayout::STEREO,
                outputs: ChannelLayout::STEREO,
                input_elements: 1,
            },
            64,
            tutti_fixtures::panic_tally(),
        );

        assert_eq!(scratch.position(), 0.0, "a fresh cursor starts at zero");
        assert_eq!(
            scratch.advance(64),
            0.0,
            "the first block starts at frame 0"
        );
        assert_eq!(scratch.advance(64), 64.0, "the second starts one block on");
        assert_eq!(scratch.position(), 128.0);

        scratch.reset_position();
        assert_eq!(scratch.position(), 0.0);
        // And it advances again from there rather than sticking — the wrong fix
        // (zeroing on every block) would pass the line above and fail here.
        assert_eq!(scratch.advance(64), 0.0);
        assert_eq!(scratch.advance(64), 64.0);
    }

    /// A stereo scratch with `block` frames per channel.
    fn stereo_scratch(block: u32) -> RenderScratch {
        RenderScratch::new(
            BusLayout {
                inputs: ChannelLayout::STEREO,
                outputs: ChannelLayout::STEREO,
                input_elements: 1,
            },
            block,
            tutti_fixtures::panic_tally(),
        )
    }

    /// **A block's staged input is spent when the block ends or the unit is
    /// reset**: a pull of a later render that staged nothing reads silence,
    /// never the earlier block.
    #[test]
    fn a_render_that_stages_nothing_never_replays_an_earlier_block() {
        for spend in [RenderScratch::end_block, RenderScratch::reset_position] {
            let mut scratch = stereo_scratch(8);
            let l = [0.5f32; 4];
            let ins = [&l[..], &l[..]];
            scratch.stage_input(Planes::new(&ins).expect("equal planes"));
            spend(&mut scratch);
            let (status, silent, _) = null_pull(&mut scratch, 0.0, 4);
            assert_eq!(status, 0);
            assert!(silent, "an unstaged pull is flagged silence");
        }
    }

    /// A stereo pull of `frames` at `offset` whose buffers all have null
    /// `mData`: the callback's status, silence flag, and each buffer's answered
    /// pointer and byte size.
    fn null_pull(
        scratch: &mut RenderScratch,
        offset: f64,
        frames: usize,
    ) -> (i32, bool, Vec<(*const f32, usize)>) {
        let mut list = RenderBufferList::new(ChannelLayout::STEREO);
        let mut spare = AlignedChannels::new(2, frames);
        let abl = list.bind(&mut spare, frames as u32);
        // SAFETY: `abl` is the live, bound list `bind` returned.
        for buf in unsafe { iter_buffers_mut(abl) } {
            buf.mData = std::ptr::null_mut();
            buf.mDataByteSize = (frames * 4) as u32;
        }
        let pull = Pull {
            bus: 0,
            offset,
            frames,
        };
        // SAFETY: `abl` is a valid list whose `mData` are null.
        let (status, silent) = unsafe { fill_input(scratch, pull, abl) };
        // SAFETY: as above.
        let answers = unsafe { iter_buffers_mut(abl) }
            .map(|b| (b.mData as *const f32, b.mDataByteSize as usize))
            .collect();
        (status, silent, answers)
    }

    /// **A pull outside the staged block is answered with zeros, whatever an
    /// earlier answer was overwritten with**: a unit may process a null-pointer
    /// pull's buffers in place, so the channel it was pointed at is zeroed
    /// before each pull. Bus 1, and bus 0 before any block is staged, are such
    /// pulls.
    #[test]
    fn a_pull_outside_the_staged_block_reads_zeros_after_a_unit_wrote_over_the_last() {
        /// A null-pointer pull of `bus`: the channels the callback pointed at.
        fn null_bus_pull(scratch: &mut RenderScratch, bus: u32) -> Vec<&'static mut [f32]> {
            let mut list = RenderBufferList::new(ChannelLayout::STEREO);
            let mut spare = AlignedChannels::new(2, 64);
            let abl = list.bind(&mut spare, 64);
            // SAFETY: `abl` is the live, bound list `bind` returned.
            for buf in unsafe { iter_buffers_mut(abl) } {
                buf.mData = std::ptr::null_mut();
                buf.mDataByteSize = 256;
            }
            let ts = timestamp_at(0.0);
            // SAFETY: `abl` is valid and the scratch is this test's own.
            let status = unsafe {
                au_input_render_callback(
                    (scratch as *mut RenderScratch).cast::<c_void>(),
                    &mut 0,
                    &ts,
                    bus,
                    64,
                    abl,
                )
            };
            assert_eq!(status, 0);
            // SAFETY: as above.
            unsafe { iter_buffers_mut(abl) }
                .map(|b| {
                    assert!(!b.mData.is_null(), "bus {bus} is pointed at silence");
                    // SAFETY: the pointer names a scratch channel of 64 frames,
                    // which outlives the slices (the test's `scratch`).
                    unsafe { std::slice::from_raw_parts_mut(b.mData.cast::<f32>(), 64) }
                })
                .collect()
        }

        let mut scratch = stereo_scratch(64);
        // Bus 0 before any block is staged, then bus 1: each is answered with
        // silence, and the unit then writes over what it was handed.
        for bus in [0, 1, 0] {
            for channel in null_bus_pull(&mut scratch, bus) {
                assert!(
                    channel.iter().all(|&v| v == f32::SILENCE),
                    "bus {bus} reads silence"
                );
                channel.fill(0.5);
            }
        }
    }

    /// A null-`mData` pull starting before the block leads with zeros then the
    /// staged frames, flagged real; one from an odd frame is answered at a
    /// 16-byte aligned pointer (`process.au#5`).
    #[test]
    fn a_null_pull_is_answered_with_leading_zeros_and_aligned() {
        let (mut scratch, ramp) = ramp_scratch(128, 0.0);
        for (offset, frames, lead) in [(-64.0, 128usize, 64usize), (33.0, 64, 0)] {
            let (status, silent, answers) = null_pull(&mut scratch, offset, frames);
            assert_eq!(status, 0);
            assert!(!silent);
            let skip = offset.max(0.0) as usize;
            for (ptr, bytes) in answers {
                assert_eq!(ptr as usize % CHANNEL_ALIGN, 0, "offset {offset}");
                assert_eq!(bytes, frames * 4);
                // SAFETY: `ptr` points at the scratch's answer channel, `frames` long.
                let got = unsafe { std::slice::from_raw_parts(ptr, frames) };
                assert!(got[..lead].iter().all(|&v| v == f32::SILENCE));
                let n = (frames - lead).min(128 - skip);
                assert_eq!(got[lead..lead + n], ramp[skip..skip + n]);
                assert!(got[lead + n..].iter().all(|&v| v == f32::SILENCE));
            }
        }
    }

    /// Pointers a unit holds from earlier null pulls of one render stay valid
    /// (`process.au#1`): a second pull never rewrites the first's frames, and a
    /// pull past the slots fails rather than reuse one.
    #[test]
    fn null_pulls_of_one_render_keep_their_own_answers() {
        let (mut scratch, ramp) = ramp_scratch(128, 0.0);
        let mut held = Vec::new();
        for (i, offset) in [-32.0, 0.0].into_iter().chain([1.0; 6]).enumerate() {
            let (status, _, answers) = null_pull(&mut scratch, offset, 64);
            assert_eq!(status, 0, "pull {i}");
            held.push((answers[0].0, offset));
        }
        for &(ptr, offset) in &held {
            // SAFETY: the pointers name the scratch's answer slots, `64` frames long.
            let got = unsafe { std::slice::from_raw_parts(ptr, 64) };
            let lead = (-offset).max(0.0) as usize;
            let skip = offset.max(0.0) as usize;
            assert!(got[..lead].iter().all(|&v| v == f32::SILENCE));
            assert_eq!(got[lead..], ramp[skip..skip + 64 - lead]);
        }
        let refused = scratch.refused_pulls.clone();
        let mut seen = Losses::NONE;
        assert_eq!(
            refused.take_since(&mut seen),
            Losses::NONE,
            "eight pulls fit"
        );
        assert_eq!(null_pull(&mut scratch, 0.0, 64).0, -1);
        assert_eq!(
            refused.take_since(&mut seen),
            Losses::refused(1),
            "the ninth is counted"
        );
        for (ptr, offset) in held {
            // SAFETY: as above; the refused pull wrote nowhere.
            let got = unsafe { std::slice::from_raw_parts(ptr, 64) };
            let lead = (-offset).max(0.0) as usize;
            let skip = offset.max(0.0) as usize;
            assert_eq!(got[lead..], ramp[skip..skip + 64 - lead], "offset {offset}");
        }
        scratch.advance(64);
        assert_eq!(null_pull(&mut scratch, 0.0, 64).0, 0);
    }

    /// A buffer list longer than the answer slots' channel stride gets no data
    /// for a channel past the stride, and the next slot's first channel, which
    /// the flat index would otherwise reach, is left as it was.
    #[test]
    fn a_null_buffer_past_the_slot_stride_gets_no_data_and_spares_the_next_slot() {
        let (mut scratch, _) = ramp_scratch(128, 0.0);
        let mut list = RenderBufferList::new(ChannelLayout::QUAD);
        let mut spare = AlignedChannels::new(4, 64);
        let abl = list.bind(&mut spare, 64);
        // SAFETY: `abl` is the live, bound list `bind` returned.
        for buf in unsafe { iter_buffers_mut(abl) } {
            buf.mData = std::ptr::null_mut();
            buf.mDataByteSize = 64 * 4;
        }
        let pull = Pull {
            bus: 0,
            offset: 1.0,
            frames: 64,
        };
        // SAFETY: `abl` is a valid list whose `mData` are null.
        let (status, _) = unsafe { fill_input(&mut scratch, pull, abl) };
        assert_eq!(status, 0);
        // SAFETY: as above.
        let buffers: Vec<_> = unsafe { iter_buffers_mut(abl) }
            .map(|b| (b.mData.is_null(), b.mDataByteSize))
            .collect();
        assert_eq!(buffers[0], (false, 256));
        assert_eq!(buffers[1], (false, 256));
        for (ch, buffer) in buffers.iter().enumerate().skip(2) {
            assert_eq!(*buffer, (true, 0), "channel {ch} is past the stride");
        }
        let next_slot = scratch
            .answer
            .get(scratch.stride)
            .expect("slot 1, channel 0");
        assert!(
            next_slot.iter().all(|&v| v == f32::SILENCE),
            "the pull took slot 0 and wrote nothing into slot 1"
        );
    }

    /// A buffer the unit hands over with a null `mData` is pointed at the staged
    /// channel, and what it then reads is the staged audio at the requested size
    /// (`AUComponent.h`: with null pointers the provider supplies its own
    /// buffers). The previous answer was zero bytes and `noErr`: silence.
    #[test]
    fn a_null_input_buffer_is_supplied_from_the_staged_channel() {
        let mut scratch = stereo_scratch(8);
        let l = [0.25f32, -0.5, 0.75, -1.0];
        let r = [1.0f32, 0.5, -0.25, 0.125];
        let ins = [&l[..], &r[..]];
        scratch.stage_input(Planes::new(&ins).expect("equal planes"));

        let mut list = RenderBufferList::new(ChannelLayout::STEREO);
        let mut spare = AlignedChannels::new(2, 4);
        let abl = list.bind(&mut spare, 4);
        // SAFETY: `abl` is the live, bound list of two buffers `bind` returned.
        for buf in unsafe { iter_buffers_mut(abl) } {
            buf.mData = std::ptr::null_mut();
            buf.mDataByteSize = 4 * 4;
        }

        let pull = Pull {
            bus: 0,
            offset: 0.0,
            frames: 4,
        };
        // SAFETY: `abl` is a valid list; its `mData` are null, which is the case.
        let (status, silent) = unsafe { fill_input(&mut scratch, pull, abl) };
        assert_eq!(status, 0);
        assert!(!silent, "a staged block is not silence");

        // SAFETY: as above; the buffers now point into the scratch, which is live.
        let buffers: Vec<_> = unsafe { iter_buffers_mut(abl) }.collect();
        for (buf, want) in buffers.iter().zip([&l, &r]) {
            assert!(!buf.mData.is_null(), "the unit was left with no pointer");
            assert_eq!(buf.mDataByteSize, 4 * 4, "four frames of f32");
            // SAFETY: `mData` points at the scratch channel, 4 f32 long at least.
            let got = unsafe { std::slice::from_raw_parts(buf.mData as *const f32, 4) };
            assert_eq!(got, want);
        }
    }

    /// The f64 staging pair must carry a block through unchanged apart from the
    /// f32 narrowing the AU forces.
    ///
    /// Round-tripping through `outputs` directly (rather than through a real
    /// `AudioUnitRender`) is what makes this a pure test of the conversion: an AU
    /// in the loop would make a failure ambiguous between the staging and the
    /// plugin.
    #[test]
    fn f64_staging_round_trips_through_the_f32_scratch() {
        let mut scratch = stereo_scratch(4);

        let l: [f64; 4] = [0.25, -0.5, 0.75, -1.0];
        let r: [f64; 4] = [1.0, 0.5, -0.25, 0.125];
        let ins = [&l[..], &r[..]];
        scratch.stage_input(Planes::new(&ins).expect("equal planes"));

        // Every value above is exactly representable in f32, so the staging must
        // be bit-exact: no epsilon needed, and a comparison that needed one
        // would be reporting a bug rather than float noise.
        assert_eq!(
            scratch.inputs.get(0).expect("channel")[..4],
            [0.25f32, -0.5, 0.75, -1.0]
        );
        assert_eq!(
            scratch.inputs.get(1).expect("channel")[..4],
            [1.0f32, 0.5, -0.25, 0.125]
        );

        // Stand in for the AU's render: whatever lands in `outputs` is what
        // `emit_output` must widen back out.
        scratch.outputs.get_mut(0).expect("channel")[..4]
            .copy_from_slice(&[0.25, -0.5, 0.75, -1.0]);
        scratch.outputs.get_mut(1).expect("channel")[..4]
            .copy_from_slice(&[1.0, 0.5, -0.25, 0.125]);

        let (mut out_l, mut out_r) = ([0.0f64; 4], [0.0f64; 4]);
        let mut outs: Vec<&mut [f64]> = vec![&mut out_l, &mut out_r];
        scratch.emit_output(&mut PlanesMut::new(&mut outs).expect("equal planes"));

        assert_eq!(out_l, [0.25, -0.5, 0.75, -1.0]);
        assert_eq!(out_r, [1.0, 0.5, -0.25, 0.125]);
    }

    /// Precision past f32 does not survive, and that is the documented contract
    /// rather than a defect: AUv2 renders in f32 and has no f64 entry point.
    ///
    /// Pinned so the loss is a stated property with a test behind it. If AUv3 or
    /// a future path ever renders natively at f64, this test failing is the
    /// correct alarm: the doc on `AuProcessor::render` would then be wrong.
    #[test]
    fn f64_staging_narrows_to_the_aus_own_precision() {
        // Needs 53 bits of mantissa: exact in f64, rounds in f32.
        const EXACT: f64 = 1.0 + f64::EPSILON;
        assert_ne!(
            EXACT as f32 as f64, EXACT,
            "the fixture is vacuous unless this value actually rounds in f32"
        );

        let mut scratch = stereo_scratch(4);
        let src = [EXACT; 4];
        let ins = [&src[..]];
        scratch.stage_input(Planes::new(&ins).expect("one plane"));

        assert_eq!(
            scratch.inputs.get(0).expect("channel")[0],
            EXACT as f32,
            "staged at the AU's precision, not the caller's"
        );
    }

    /// A caller block longer than the scratch holds is staged as far as the scratch goes, and
    /// one shorter than the scratch leaves the rest of the row alone.
    #[test]
    fn staging_and_emitting_are_bounded_by_the_scratch_and_the_caller() {
        let mut scratch = stereo_scratch(8);

        let short = [1.0f64; 3];
        let ins = [&short[..]];
        scratch.stage_input(Planes::new(&ins).expect("one plane"));
        assert_eq!(&scratch.inputs.get(0).expect("channel")[..3], &[1.0f32; 3]);

        let long = [2.0f64; 32];
        let ins = [&long[..]];
        scratch.stage_input(Planes::new(&ins).expect("one plane"));
        assert_eq!(&scratch.inputs.get(0).expect("channel")[..8], &[2.0f32; 8]);

        for ch in scratch.outputs.iter_mut() {
            ch.fill(0.5);
        }

        let mut out_short = [0.0f64; 3];
        let mut outs: Vec<&mut [f64]> = vec![&mut out_short];
        scratch.emit_output(&mut PlanesMut::new(&mut outs).expect("one plane"));
        assert_eq!(out_short, [0.5f64; 3], "filled as far as the caller goes");

        let mut out_long = [-1.0f64; 12];
        let mut outs: Vec<&mut [f64]> = vec![&mut out_long];
        scratch.emit_output(&mut PlanesMut::new(&mut outs).expect("one plane"));
        assert_eq!(&out_long[..8], &[0.5f64; 8]);
        assert!(
            out_long[8..].iter().all(|&v| v == -1.0),
            "past the scratch stays untouched"
        );
    }

    /// More caller channels than the scratch holds are skipped, not indexed into.
    #[test]
    fn staging_ignores_channels_the_scratch_lacks() {
        let mut scratch = RenderScratch::new(
            BusLayout {
                inputs: ChannelLayout::MONO,
                outputs: ChannelLayout::MONO,
                input_elements: 1,
            },
            4,
            tutti_fixtures::panic_tally(),
        );

        let (a, b) = ([1.0f64; 4], [2.0f64; 4]);
        let ins = [&a[..], &b[..]];
        scratch.stage_input(Planes::new(&ins).expect("equal planes"));
        assert_eq!(&scratch.inputs.get(0).expect("channel")[..4], &[1.0f32; 4]);

        scratch.outputs.get_mut(0).expect("channel")[..4].fill(0.25);
        let (mut out_a, mut out_b) = ([0.0f64; 4], [-1.0f64; 4]);
        let mut outs: Vec<&mut [f64]> = vec![&mut out_a, &mut out_b];
        scratch.emit_output(&mut PlanesMut::new(&mut outs).expect("equal planes"));

        assert_eq!(out_a, [0.25f64; 4]);
        assert_eq!(out_b, [-1.0f64; 4], "channel 1 has no scratch behind it");
    }

    /// Every `mData` the bind loop writes must land inside the slab — the exact
    /// store that was out of bounds before.
    #[test]
    fn bind_writes_stay_inside_the_slab() {
        for layout in [
            ChannelLayout::MONO,
            ChannelLayout::STEREO,
            ChannelLayout::from(6u16),
        ] {
            let n = layout.count() as usize;
            let mut list = RenderBufferList::new(layout);
            let lo = list.storage.as_ptr() as usize;
            let hi = lo + std::mem::size_of_val(&*list.storage);

            let mut chans = AlignedChannels::new(n, 64);
            let abl = list.bind(&mut chans, 64);

            // SAFETY: `abl` points at the list `bind` just filled for `n` buffers, live while `list` is.
            unsafe {
                assert_eq!((*abl).mNumberBuffers as usize, n);
                let base = &raw const (*abl).mBuffers[0];
                for ch in 0..n {
                    let b = base.add(ch);
                    // The whole AudioBuffer, including its trailing mData
                    // field, must sit within the allocation.
                    let start = b as usize;
                    let end = start + std::mem::size_of::<AudioBuffer>();
                    assert!(
                        start >= lo && end <= hi,
                        "AudioBuffer[{ch}] spans {start}..{end}, slab is {lo}..{hi}"
                    );
                    assert_eq!((*b).mNumberChannels, 1);
                    assert_eq!((*b).mDataByteSize, 64 * 4);
                    assert_eq!(
                        (*b).mData,
                        chans.get_mut(ch).expect("channel").as_mut_ptr() as *mut c_void
                    );
                }
            }
        }
    }

    /// Builds a standalone `AudioBufferList` for the render-callback tests.
    /// Mirrors what AudioToolbox hands the callback.
    fn make_abl(buffers: &mut [(*mut f32, u32)]) -> (Vec<u8>, *mut AudioBufferList) {
        let n = buffers.len();
        let bytes = std::mem::offset_of!(AudioBufferList, mBuffers)
            + n.max(1) * std::mem::size_of::<AudioBuffer>();
        // Over-allocate and align by hand; this is test scaffolding standing in
        // for AudioToolbox's own allocation.
        let mut storage = vec![0u8; bytes + 16];
        let base = storage.as_mut_ptr();
        let offset = base.align_offset(std::mem::align_of::<AudioBufferList>());
        // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
        // for the call and described truthfully (or deliberately malformed in the
        // ways the callback must survive).
        let abl = unsafe { base.add(offset) } as *mut AudioBufferList;
        // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
        // for the call and described truthfully (or deliberately malformed in the
        // ways the callback must survive).
        unsafe {
            (*abl).mNumberBuffers = n as u32;
            let first = &raw mut (*abl).mBuffers[0];
            for (i, &mut (data, byte_size)) in buffers.iter_mut().enumerate() {
                let b = first.add(i);
                (*b).mNumberChannels = 1;
                (*b).mDataByteSize = byte_size;
                (*b).mData = data as *mut c_void;
            }
        }
        (storage, abl)
    }

    /// The callback must honour `mDataByteSize` and null-check `mData` rather
    /// than trusting `in_number_frames` to describe the buffer it was handed.
    ///
    /// Building the destination slice from `mData` over the full frame extent
    /// is an out-of-bounds write against a short buffer, and a null deref
    /// against a null one — both on the render thread.
    #[test]
    fn render_callback_respects_a_short_buffer() {
        let scratch = RenderScratch::new(
            BusLayout {
                inputs: ChannelLayout::STEREO,
                outputs: ChannelLayout::STEREO,
                input_elements: 1,
            },
            512,
            tutti_fixtures::panic_tally(),
        );

        // The AU offers room for 8 frames but asks for 64. Sentinels past the
        // 8th slot must survive.
        const CAPACITY: usize = 8;
        const REQUESTED: u32 = 64;
        let mut chan = vec![f32::from_bits(0xDEAD_BEEF); 32];
        let data = chan.as_mut_ptr();
        let mut descs = [(data, (CAPACITY * 4) as u32)];
        let (_storage, abl) = make_abl(&mut descs);

        // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
        // for the call and described truthfully (or deliberately malformed in the
        // ways the callback must survive).
        let status = unsafe {
            render_input(
                &scratch as *const RenderScratch as *mut c_void,
                REQUESTED,
                abl,
            )
        };
        assert_eq!(status, 0);

        // Everything past the declared capacity is untouched — that is the OOB
        // write not happening.
        for (i, s) in chan.iter().enumerate().skip(CAPACITY) {
            assert_eq!(
                s.to_bits(),
                0xDEAD_BEEF,
                "frame {i} past the declared {CAPACITY}-frame capacity was overwritten"
            );
        }
        // And the reported size is the capacity actually written, not the
        // host's requested figure — writing the request back blindly would
        // tell the AU a short buffer is full-length.
        // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
        // for the call and described truthfully (or deliberately malformed in the
        // ways the callback must survive).
        unsafe {
            let b = &raw const (*abl).mBuffers[0];
            assert_eq!((*b).mDataByteSize as usize, CAPACITY * 4);
        }
    }

    /// A null `mData` is never dereferenced: the callback supplies its own
    /// pointer, an aligned answer channel holding the staged frames, for the
    /// frames asked (`AUComponent.h`, the
    /// null-pointer arm of `AudioUnitRender`). The byte size is the 32 frames
    /// asked, not the 256 bytes the caller's header carried, and not zero.
    #[test]
    fn render_callback_survives_a_null_buffer() {
        let mut scratch = RenderScratch::new(
            BusLayout {
                inputs: ChannelLayout::STEREO,
                outputs: ChannelLayout::STEREO,
                input_elements: 1,
            },
            512,
            tutti_fixtures::panic_tally(),
        );
        let block = [0.5f32; 32];
        scratch.stage_input(Planes::new(&[&block[..]]).expect("one plane"));
        let mut descs = [(std::ptr::null_mut::<f32>(), 256u32)];
        let (_storage, abl) = make_abl(&mut descs);

        let status =
            // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
            // for the call and described truthfully (or deliberately malformed in the
            // ways the callback must survive).
            unsafe { render_input(&mut scratch as *mut RenderScratch as *mut c_void, 32, abl) };
        assert_eq!(status, 0);
        // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
        // for the call and described truthfully (or deliberately malformed in the
        // ways the callback must survive).
        unsafe {
            let b = &raw const (*abl).mBuffers[0];
            let ptr = (*b).mData as *const f32;
            assert!(!ptr.is_null(), "the unit must be given a pointer");
            assert_eq!(ptr as usize % CHANNEL_ALIGN, 0, "16-byte aligned");
            assert_eq!((*b).mDataByteSize, 32 * 4, "the frames asked, as bytes");
            assert_eq!(
                std::slice::from_raw_parts(ptr, 32),
                &block[..],
                "the staged frames are what the unit reads"
            );
        }
    }

    /// A zero-capacity buffer is the degenerate short case; it must write
    /// nothing rather than forming a slice over a zero-length allocation.
    #[test]
    fn render_callback_handles_zero_capacity() {
        let scratch = RenderScratch::new(
            BusLayout {
                inputs: ChannelLayout::STEREO,
                outputs: ChannelLayout::STEREO,
                input_elements: 1,
            },
            512,
            tutti_fixtures::panic_tally(),
        );
        let mut chan = vec![f32::from_bits(0xDEAD_BEEF); 8];
        let mut descs = [(chan.as_mut_ptr(), 0u32)];
        let (_storage, abl) = make_abl(&mut descs);

        let status =
            // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
            // for the call and described truthfully (or deliberately malformed in the
            // ways the callback must survive).
            unsafe { render_input(&scratch as *const RenderScratch as *mut c_void, 64, abl) };
        assert_eq!(status, 0);
        assert!(chan.iter().all(|s| s.to_bits() == 0xDEAD_BEEF));
    }

    /// Null `ref_con` / `io_data` are rejected before any deref.
    #[test]
    fn render_callback_rejects_null_arguments() {
        let scratch = RenderScratch::new(
            BusLayout {
                inputs: ChannelLayout::STEREO,
                outputs: ChannelLayout::STEREO,
                input_elements: 1,
            },
            512,
            tutti_fixtures::panic_tally(),
        );
        let mut descs = [(std::ptr::null_mut::<f32>(), 0u32)];
        let (_storage, abl) = make_abl(&mut descs);

        // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
        // for the call and described truthfully (or deliberately malformed in the
        // ways the callback must survive).
        assert_eq!(unsafe { render_input(std::ptr::null_mut(), 64, abl) }, -1);
        assert_eq!(
            // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
            // for the call and described truthfully (or deliberately malformed in the
            // ways the callback must survive).
            unsafe {
                render_input(
                    &scratch as *const RenderScratch as *mut c_void,
                    64,
                    std::ptr::null_mut(),
                )
            },
            -1
        );
    }

    /// The unwind half, driven through the real `extern "C"` entry
    /// point rather than through `render_input`.
    ///
    /// The guard is what stands between a panicking render body and undefined
    /// behaviour in AudioToolbox, so exercise the guarded symbol itself across
    /// the same malformed inputs. Every one of these must return a status —
    /// reaching this assert at all proves nothing unwound out of the
    /// `extern "C"` frame.
    #[test]
    fn the_guarded_callback_returns_a_status_for_every_malformed_input() {
        let scratch = RenderScratch::new(
            BusLayout {
                inputs: ChannelLayout::STEREO,
                outputs: ChannelLayout::STEREO,
                input_elements: 1,
            },
            512,
            tutti_fixtures::panic_tally(),
        );
        let ref_con = &scratch as *const RenderScratch as *mut c_void;
        let mut flags: AudioUnitRenderActionFlags = 0;
        let ts = AudioTimeStamp::default();

        let mut short_chan = vec![0.0f32; 32];
        let mut zero_chan = vec![0.0f32; 8];
        // (buffer descriptors, requested frames): short, null, zero-capacity,
        // and a frame count far past anything the scratch holds.
        let mut cases: Vec<(Vec<(*mut f32, u32)>, u32)> = vec![
            (vec![(short_chan.as_mut_ptr(), 8 * 4)], 64),
            (vec![(std::ptr::null_mut::<f32>(), 256)], 64),
            (vec![(zero_chan.as_mut_ptr(), 0)], 64),
            (vec![(short_chan.as_mut_ptr(), 32 * 4)], u32::MAX),
        ];

        for (descs, frames) in cases.iter_mut() {
            let (_storage, abl) = make_abl(descs);
            let status =
                // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
                // for the call and described truthfully (or deliberately malformed in the
                // ways the callback must survive).
                unsafe { au_input_render_callback(ref_con, &mut flags, &ts, 0, *frames, abl) };
            assert_eq!(
                status, 0,
                "a malformed-but-handleable buffer list should render silence, not fail"
            );
        }

        // Null arguments still short-circuit through the guard.
        let (_storage, abl) = make_abl(&mut [(std::ptr::null_mut::<f32>(), 0u32)]);
        assert_eq!(
            // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
            // for the call and described truthfully (or deliberately malformed in the
            // ways the callback must survive).
            unsafe { au_input_render_callback(std::ptr::null_mut(), &mut flags, &ts, 0, 64, abl) },
            -1
        );
        assert_eq!(
            // SAFETY: the buffer lists and pointers are the test scaffolding's own, live
            // for the call and described truthfully (or deliberately malformed in the
            // ways the callback must survive).
            unsafe {
                au_input_render_callback(ref_con, &mut flags, &ts, 0, 64, std::ptr::null_mut())
            },
            -1
        );
    }

    /// A scratch of one stereo input element holding the ramp `0..n` on both
    /// channels as the block starting at sample time `start`.
    fn ramp_scratch(n: usize, start: f64) -> (RenderScratch, Vec<f32>) {
        let mut scratch = stereo_scratch(n as u32);
        scratch.block_start = start;
        let ramp: Vec<f32> = (0..n).map(|i| i as f32).collect();
        scratch.stage_input(Planes::new(&[&ramp[..], &ramp[..]]).expect("equal planes"));
        (scratch, ramp)
    }

    /// `process.au#1` and `#2`: each pull is answered for the sample time and
    /// frame count it names, so two pulls that split the block, and one that
    /// repeats a piece, return the staged frames at those times, and the staged
    /// block is not consumed by a pull.
    #[test]
    fn pulls_in_pieces_are_answered_for_their_sample_time_and_frames() {
        let (mut scratch, ramp) = ramp_scratch(64, 1000.0);
        let k = 24;

        let (first, flags) = pull(&mut scratch, 0, 1000.0, k, 2);
        assert_eq!(first[0], ramp[..k]);
        assert_eq!(first[1], ramp[..k]);
        assert_eq!(flags, 0, "a staged answer is not silence");

        let (second, _) = pull(&mut scratch, 0, 1000.0 + k as f64, 64 - k, 2);
        assert_eq!(second[0], ramp[k..]);
        assert_eq!(second[1], ramp[k..]);

        let (again, _) = pull(&mut scratch, 0, 1000.0, k, 2);
        assert_eq!(again[0], ramp[..k], "a repeated pull is answered again");
    }

    /// A pull the block does not cover is zero-filled where it falls outside and
    /// refuses nothing: a request running past the block's end keeps the staged
    /// frames and zeroes the rest, one starting before it leads with zeros, and
    /// one wholly outside, or at a NaN time, is silence.
    #[test]
    fn a_pull_outside_the_staged_block_is_zeros_and_no_error() {
        let (mut scratch, ramp) = ramp_scratch(16, 0.0);

        let (past_end, flags) = pull(&mut scratch, 0, 12.0, 8, 1);
        assert_eq!(past_end[0][..4], ramp[12..]);
        assert!(past_end[0][4..].iter().all(|&v| v == f32::SILENCE));
        assert_eq!(flags, 0);

        let (before, _) = pull(&mut scratch, 0, -3.0, 8, 1);
        assert!(before[0][..3].iter().all(|&v| v == f32::SILENCE));
        assert_eq!(before[0][3..], ramp[..5]);

        for time in [
            16.0,
            4096.0,
            -8.0,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let (outside, flags) = pull(&mut scratch, 0, time, 8, 1);
            assert!(outside[0].iter().all(|&v| v == f32::SILENCE), "time {time}");
            assert_eq!(
                flags & coreaudio_sys::kAudioUnitRenderAction_OutputIsSilence,
                coreaudio_sys::kAudioUnitRenderAction_OutputIsSilence,
                "a pull with nothing to serve is flagged silent at time {time}"
            );
        }
    }

    /// A pull at a nonzero block start is answered for its time relative to the
    /// block: the block starting at sample time 1000 answers a pull at 1004 with
    /// the staged frames from 4, and one at 996 with four zeros then frames 0..
    #[test]
    fn pulls_are_answered_relative_to_a_nonzero_block_start() {
        let (mut scratch, _) = ramp_scratch(16, 1000.0);
        let (after, flags) = pull(&mut scratch, 0, 1004.0, 4, 2);
        assert_eq!(after[0], [4.0, 5.0, 6.0, 7.0]);
        assert_eq!(after[1], [4.0, 5.0, 6.0, 7.0]);
        assert_eq!(flags, 0);
        let (before, flags) = pull(&mut scratch, 0, 996.0, 6, 2);
        let silence = f32::SILENCE;
        assert_eq!(
            before[0],
            [silence, silence, silence, silence, silence, 1.0]
        );
        assert_eq!(flags, 0);
    }

    /// `process.au#3`: a bus nothing is staged for, and a block nothing was
    /// staged for, are answered with zeros flagged as silence, over a buffer
    /// that held other audio.
    #[test]
    fn a_pull_with_nothing_staged_is_flagged_silence() {
        let silent = coreaudio_sys::kAudioUnitRenderAction_OutputIsSilence;

        let (mut scratch, _) = ramp_scratch(16, 0.0);
        let (other_bus, flags) = pull(&mut scratch, 1, 0.0, 16, 2);
        assert!(other_bus.iter().flatten().all(|&v| v == f32::SILENCE));
        assert_eq!(flags & silent, silent);

        let mut unstaged = stereo_scratch(16);
        let (answer, flags) = pull(&mut unstaged, 0, 0.0, 16, 2);
        assert!(answer.iter().flatten().all(|&v| v == f32::SILENCE));
        assert_eq!(flags & silent, silent);
    }

    /// `process.au#5`: every channel of the aligned storage, and so every buffer
    /// the unit is given, starts on a 16-byte boundary, whatever the channel
    /// count and the block size.
    #[test]
    fn every_channel_starts_on_a_16_byte_boundary() {
        for channels in 1..=9usize {
            for frames in [1usize, 3, 5, 63, 64, 65, 511, 513] {
                let mut storage = AlignedChannels::new(channels, frames);
                assert_eq!(storage.iter_mut().count(), channels);
                for (ch, channel) in storage.iter_mut().enumerate() {
                    assert_eq!(channel.len(), frames);
                    assert_eq!(
                        channel.as_ptr() as usize % CHANNEL_ALIGN,
                        0,
                        "channel {ch} of {channels} x {frames}"
                    );
                }
            }
        }
    }

    /// `process.au#5` on the push path: every channel of every bus a
    /// `PushScratch` binds into a buffer list is 16-byte aligned.
    #[test]
    fn a_push_scratch_binds_aligned_channels() {
        let widths = [ChannelLayout::from(3u16), ChannelLayout::STEREO];
        let mut scratch = PushScratch::new(&widths, &[ChannelLayout::from(5u16)], 67);
        scratch.bind_inputs(67);
        scratch.bind_outputs(67);
        let slabs = scratch.input_slabs.iter().chain(&scratch.output_slabs);
        let mut buffers = 0;
        for slab in slabs {
            let list = slab.as_ptr().cast::<AudioBufferList>();
            // SAFETY: each slab is bound by `bind_inputs`/`bind_outputs`, so the
            // header and its `mNumberBuffers` buffers are in bounds.
            unsafe {
                let base = std::ptr::addr_of!((*list).mBuffers).cast::<AudioBuffer>();
                for i in 0..(*list).mNumberBuffers as usize {
                    assert_eq!((*base.add(i)).mData as usize % CHANNEL_ALIGN, 0);
                    buffers += 1;
                }
            }
        }
        assert_eq!(buffers, 3 + 2 + 5);
    }

    /// The channels of one storage do not overlap: a write to one channel's
    /// every frame leaves the others at zero.
    #[test]
    fn aligned_channels_do_not_overlap() {
        let mut storage = AlignedChannels::new(3, 5);
        storage.get_mut(1).expect("channel").fill(1.0);
        assert!(
            storage
                .get(0)
                .expect("channel")
                .iter()
                .chain(storage.get(2).expect("channel").iter())
                .all(|&v| v == f32::SILENCE)
        );
        assert!(storage.get(1).expect("channel").iter().all(|&v| v == 1.0));
    }

    /// A render longer than the block the buffers were sized for is refused
    /// before any buffer is bound: `bind` would otherwise advertise `frames`
    /// samples on a `block_size` buffer and the unit would write past it.
    #[test]
    fn a_render_past_the_block_size_is_refused() {
        let key = crate::ComponentKey::new(
            coreaudio_sys::kAudioUnitType_Effect,
            u32::from_be_bytes(*b"dely"),
            u32::from_be_bytes(*b"appl"),
        )
        .expect("an exact key");
        let comp = crate::ComponentRef::find(key).expect("AUDelay ships with macOS");
        let (_work, handle) = tutti_plugin_types::MainWork::new();
        let unit = Unit::new(comp, &handle).expect("instantiate");
        let mut renderer = Renderer::new(
            &unit,
            BusLayout {
                inputs: ChannelLayout::STEREO,
                outputs: ChannelLayout::STEREO,
                input_elements: 1,
            },
            64,
            tutti_fixtures::panic_tally(),
        );
        assert!(matches!(
            renderer.render(65),
            Err(Error::BlockTooLarge {
                frames: 65,
                max: 64
            })
        ));
        assert!(matches!(
            renderer.render(u32::MAX),
            Err(Error::BlockTooLarge { max: 64, .. })
        ));
    }
}
