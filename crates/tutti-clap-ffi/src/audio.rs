//! The audio-thread half of an instance: `process` and its buffers.

use std::cell::Cell;
use std::marker::PhantomData;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::events::clap_event_transport;
use clap_sys::process::{CLAP_PROCESS_CONTINUE, CLAP_PROCESS_ERROR, clap_process};

use tutti_buffers::FloatWidth;
use tutti_buffers::{Planes, PlanesMut};
use tutti_graph_node::Helpers;

use crate::events::{EventSink, EventSource, with_input, with_output};
use crate::plugin::{Core, InPlace, PortLayout};
use crate::pool::PoolRequest;
use crate::roles::Refused;

/// Why a block did not run, or ran and failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ProcessError {
    /// The instance was destroyed (its `Plugin` dropped); nothing was called.
    #[error("the plugin instance was destroyed")]
    Retired,
    /// `start_processing` answered `false` (or the plugin refused it).
    #[error("start_processing failed")]
    StartFailed,
    /// A channel slice is shorter than the block; nothing was called.
    #[error("a view is shorter than the block")]
    BufferTooShort,
    /// The block is longer than the plugin was activated for, or than the
    /// scratch was sized for; nothing was called.
    #[error("the block is longer than the plugin was activated for")]
    BlockTooLarge,
    /// The block is shorter than the plugin was activated for (an
    /// empty block); nothing was called.
    #[error("the block is shorter than the plugin was activated for")]
    BlockTooSmall,
    /// The call's port channel counts are not the plugin's own audio ports as
    /// of the activation; nothing was called.
    #[error("the call's port channel counts are not the plugin's audio ports")]
    PortsMismatch,
    /// The port layout in the call needs more channel pointers or port
    /// buffers than the scratch was sized for (`resize_for`); nothing was
    /// called, and nothing allocated.
    #[error("the port layout needs more channel pointers or port buffers than the scratch holds")]
    LayoutMismatch,
    /// The block's sample width is not the width the scratch was made for;
    /// nothing was called.
    #[error("the block's sample width is not the one the scratch was made for")]
    FormatMismatch,
    /// The plugin returned `CLAP_PROCESS_ERROR`; its outputs were zeroed.
    #[error("the plugin returned CLAP_PROCESS_ERROR")]
    PluginReturnedError,
    /// The main thread held the instance (a lifecycle change or a parameter
    /// flush) and the block does not wait for it; nothing was called.
    #[error("the main thread holds the instance")]
    Busy,
    /// Host code panicked while it held the instance, which ends it: no
    /// block runs on it again; nothing was called.
    #[error("host code panicked while holding the instance, so it is never called again")]
    Poisoned,
}

/// The channel-pointer tables of one sample width, and the silent channels
/// that stand in for any the caller does not supply.
///
/// Sized once off the audio thread (`resize_for`) so that
/// `process` allocates nothing. The pointers it holds are rewritten at the
/// start of every block from that block's slices and read only inside the same
/// `process` call, so none outlives the borrow it came from.
#[derive(Debug)]
struct Typed<T: Width> {
    pad: Vec<Vec<T>>,
    input_ptrs: Vec<*mut T>,
    output_ptrs: Vec<*mut T>,
    input_bufs: Vec<clap_audio_buffer>,
    output_bufs: Vec<clap_audio_buffer>,
    /// What `resize_for` sized the tables for: channels and ports per side.
    sized: Capacity,
}

#[derive(Debug, Default, Clone, Copy)]
struct Capacity {
    in_channels: usize,
    out_channels: usize,
    in_ports: usize,
    out_ports: usize,
}

// SAFETY: the raw pointers are scratch rewritten and read inside one `process`
// call and never dereferenced across calls or threads; the rest is `Vec`s of
// `T: Send`.
unsafe impl<T: Width> Send for Typed<T> {}

/// The index of port `port`'s first channel among `ports`' channels.
fn first_channel(ports: &[u32], port: usize) -> usize {
    ports[..port].iter().map(|&c| c as usize).sum()
}

/// `clap_audio_buffer::constant_mask` for a port of `channels` channels from
/// channel `first` on, of which the caller supplied the first `supplied`:
/// bit `c` is set for each channel the caller did not supply, which is
/// silence. CLAP's mask has 64 bits, so a channel past 63 is never flagged.
fn pad_mask(first: usize, channels: usize, supplied: usize) -> u64 {
    (0..channels.min(64))
        .filter(|c| first + c >= supplied)
        .fold(0, |mask, c| mask | 1 << c)
}

/// A sample width CLAP carries: `f32` through `data32`, `f64` through
/// `data64`. A fixed fact of each type; the width a scratch holds is the
/// runtime [`FloatWidth`] in its [`Pool`].
trait Width: tutti_buffers::Float {
    /// A port buffer over `channel_count` channel pointers at `ptrs`, whose
    /// channels `constant_mask` flags as constant (bit `c` is channel `c`).
    fn port_buffer(
        ptrs: *mut *mut Self,
        channel_count: u32,
        constant_mask: u64,
    ) -> clap_audio_buffer;
}

impl Width for f32 {
    fn port_buffer(
        ptrs: *mut *mut f32,
        channel_count: u32,
        constant_mask: u64,
    ) -> clap_audio_buffer {
        clap_audio_buffer {
            data32: ptrs,
            data64: ptr::null_mut(),
            channel_count,
            latency: 0,
            constant_mask,
        }
    }
}

impl Width for f64 {
    fn port_buffer(
        ptrs: *mut *mut f64,
        channel_count: u32,
        constant_mask: u64,
    ) -> clap_audio_buffer {
        clap_audio_buffer {
            data32: ptr::null_mut(),
            data64: ptrs,
            channel_count,
            latency: 0,
            constant_mask,
        }
    }
}

impl<T: Width> Typed<T> {
    /// An empty scratch; `resize_for` before use.
    fn new() -> Self {
        Self {
            pad: Vec::new(),
            input_ptrs: Vec::new(),
            output_ptrs: Vec::new(),
            input_bufs: Vec::new(),
            output_bufs: Vec::new(),
            sized: Capacity::default(),
        }
    }

    /// The port tables `bind` built, for the width-independent call.
    fn tables(&mut self) -> (&[clap_audio_buffer], &mut [clap_audio_buffer]) {
        (&self.input_bufs, &mut self.output_bufs)
    }

    /// Sizes the tables for ports of `inputs` / `outputs` channels each and
    /// blocks up to `max_frames`. Allocates; off the audio thread.
    fn resize_for(&mut self, inputs: &[u32], outputs: &[u32], max_frames: usize) {
        let in_total: usize = inputs.iter().map(|&c| c as usize).sum();
        let out_total: usize = outputs.iter().map(|&c| c as usize).sum();
        self.pad.clear();
        self.pad.reserve_exact(in_total + out_total);
        for _ in 0..in_total + out_total {
            self.pad.push(vec![T::SILENCE; max_frames]);
        }
        self.input_ptrs.clear();
        self.input_ptrs.reserve_exact(in_total);
        self.output_ptrs.clear();
        self.output_ptrs.reserve_exact(out_total);
        self.input_bufs.clear();
        self.input_bufs.reserve_exact(inputs.len());
        self.output_bufs.clear();
        self.output_bufs.reserve_exact(outputs.len());
        self.sized = Capacity {
            in_channels: in_total,
            out_channels: out_total,
            in_ports: inputs.len(),
            out_ports: outputs.len(),
        };
    }

    /// Points the tables at this block's channels, padding the missing ones
    /// with silence. An input channel the caller did not supply is flagged
    /// constant on its port; a caller's channel never is. A pair in `pairs`
    /// shares one buffer: the input channels are copied into the output
    /// channels and the input pointers name them, so the plugin reads the
    /// caller's input and then overwrites it. An unfed channel of a paired
    /// input is silence in the shared buffer and flagged like any other.
    /// `Err` when a view is shorter than the block or the pad cannot cover the
    /// layout.
    fn bind(
        &mut self,
        inputs: Planes<'_, T>,
        outputs: &mut PlanesMut<'_, '_, T>,
        input_ports: &[u32],
        output_ports: &[u32],
        pairs: &[InPlace],
        frames: usize,
    ) -> Result<(), ProcessError> {
        let wanted_in: usize = input_ports.iter().map(|&c| c as usize).sum();
        let wanted_out: usize = output_ports.iter().map(|&c| c as usize).sum();
        let used_in = inputs.channels().min(wanted_in);
        let used_out = outputs.channels().min(wanted_out);
        if (used_in > 0 && inputs.frames().get() < frames)
            || (used_out > 0 && outputs.frames().get() < frames)
        {
            return Err(ProcessError::BufferTooShort);
        }
        let sized = self.sized;
        if wanted_in > sized.in_channels
            || wanted_out > sized.out_channels
            || input_ports.len() > sized.in_ports
            || output_ports.len() > sized.out_ports
        {
            return Err(ProcessError::LayoutMismatch);
        }
        let pad_needed = (wanted_in - used_in) + (wanted_out - used_out);
        if self.pad.len() < wanted_in + wanted_out
            || pad_needed > self.pad.len()
            || self.pad.iter().any(|c| c.len() < frames)
        {
            return Err(ProcessError::BlockTooLarge);
        }

        self.input_ptrs.clear();
        self.output_ptrs.clear();
        self.input_bufs.clear();
        self.output_bufs.clear();

        // Input channels. The plugin reads them; `*mut` is the C struct's
        // type, not a licence to write (`process.h`: inputs are const).
        self.input_ptrs.extend(
            inputs
                .iter()
                .take(used_in)
                .map(|plane| plane.samples().as_ptr().cast_mut()),
        );
        let mut pad = self.pad.iter_mut();
        while self.input_ptrs.len() < wanted_in {
            let channel = pad.next().ok_or(ProcessError::BlockTooLarge)?;
            channel[..frames].fill(T::SILENCE);
            self.input_ptrs.push(channel.as_mut_ptr());
        }
        self.output_ptrs.extend(
            outputs
                .iter_mut()
                .take(used_out)
                .map(|mut plane| plane.samples_mut().as_mut_ptr()),
        );
        while self.output_ptrs.len() < wanted_out {
            let channel = pad.next().ok_or(ProcessError::BlockTooLarge)?;
            channel[..frames].fill(T::SILENCE);
            self.output_ptrs.push(channel.as_mut_ptr());
        }

        for pair in pairs {
            let (Some(&channels), Some(_)) =
                (input_ports.get(pair.input), output_ports.get(pair.output))
            else {
                return Err(ProcessError::PortsMismatch);
            };
            let input_first = first_channel(input_ports, pair.input);
            let output_first = first_channel(output_ports, pair.output);
            for c in 0..channels as usize {
                let (Some(&source), Some(&target)) = (
                    self.input_ptrs.get(input_first + c),
                    self.output_ptrs.get(output_first + c),
                ) else {
                    return Err(ProcessError::PortsMismatch);
                };
                // SAFETY: both channels hold at least `frames` samples (the
                // caller's views were checked above and a pad channel is as
                // long as the block); `copy` allows the two to overlap.
                unsafe { ptr::copy(source, target, frames) };
                self.input_ptrs[input_first + c] = target;
            }
        }

        // The tables are final: take the base pointers only now, so no later
        // push can move them.
        let mut offset = 0usize;
        for &channels in input_ports {
            let base = self.input_ptrs.as_mut_ptr().wrapping_add(offset);
            let mask = pad_mask(offset, channels as usize, used_in);
            self.input_bufs.push(T::port_buffer(base, channels, mask));
            offset += channels as usize;
        }
        let mut offset = 0usize;
        for &channels in output_ports {
            let base = self.output_ptrs.as_mut_ptr().wrapping_add(offset);
            self.output_bufs.push(T::port_buffer(base, channels, 0));
            offset += channels as usize;
        }
        Ok(())
    }
}

/// Which width a scratch holds, as a value.
#[derive(Debug)]
enum Pool {
    F32(Typed<f32>),
    F64(Typed<f64>),
}

/// The channel-pointer tables of a port layout at one sample format, and the
/// silent channels that stand in for any the caller does not supply.
///
/// The format is a value chosen when the scratch is made (the activation's
/// negotiated one); `process` matches it once per block against the width of
/// the caller's buffers and binds them into the tables; the call itself is
/// width-independent. Sized once off the audio
/// thread ([`resize_for`](Self::resize_for)) so that `process` allocates
/// nothing; the pointers it holds are rewritten at the start of every block
/// and read only inside the same `process` call.
#[derive(Debug)]
pub struct PortScratch {
    pool: Pool,
}

impl PortScratch {
    /// An empty scratch for `format`; [`resize_for`](Self::resize_for) before
    /// use.
    #[must_use]
    pub fn new(format: FloatWidth) -> Self {
        Self {
            pool: match format {
                FloatWidth::F64 => Pool::F64(Typed::<f64>::new()),
                FloatWidth::F32 => Pool::F32(Typed::<f32>::new()),
            },
        }
    }

    /// The format this scratch was made for.
    #[must_use]
    pub fn format(&self) -> FloatWidth {
        match self.pool {
            Pool::F32(_) => FloatWidth::F32,
            Pool::F64(_) => FloatWidth::F64,
        }
    }

    /// Sizes the tables for ports of `inputs` / `outputs` channels each and
    /// blocks up to `max_frames`. Allocates; off the audio thread.
    pub fn resize_for(&mut self, inputs: &[u32], outputs: &[u32], max_frames: usize) {
        match &mut self.pool {
            Pool::F32(t) => t.resize_for(inputs, outputs, max_frames),
            Pool::F64(t) => t.resize_for(inputs, outputs, max_frames),
        }
    }
}

/// A block's planar channels at their width.
///
/// `'a` borrows the channel list and `'b` the samples behind it, as
/// [`PlanesMut`] does: a caller's `&mut [&mut [S]]` is invariant in the inner
/// lifetime, so one lifetime would force every caller's two borrows equal.
#[derive(Debug)]
pub enum Planar<'a, 'b> {
    /// 32-bit channels.
    F32 {
        /// Input channels.
        inputs: Planes<'a, f32>,
        /// Output channels.
        outputs: PlanesMut<'a, 'b, f32>,
    },
    /// 64-bit channels.
    F64 {
        /// Input channels.
        inputs: Planes<'a, f64>,
        /// Output channels.
        outputs: PlanesMut<'a, 'b, f64>,
    },
}

impl Planar<'_, '_> {
    fn format(&self) -> FloatWidth {
        match self {
            Self::F32 { .. } => FloatWidth::F32,
            Self::F64 { .. } => FloatWidth::F64,
        }
    }

    /// Silences every output channel.
    fn silence_outputs(&mut self) {
        match self {
            Self::F32 { outputs, .. } => outputs.silence(),
            Self::F64 { outputs, .. } => outputs.silence(),
        }
    }
}

/// Everything one block hands the plugin. `'b` is [`Planar`]'s second lifetime.
pub struct ProcessCall<'a, 'b> {
    /// The channel tables, at the activation's format.
    pub scratch: &'a mut PortScratch,
    /// The caller's channels, at the same width as the scratch.
    pub audio: Planar<'a, 'b>,
    /// Channels of each input port.
    pub input_ports: &'a [u32],
    /// Channels of each output port.
    pub output_ports: &'a [u32],
    /// Frames in the block.
    pub frames: u32,
    /// The plugin's running frame counter.
    pub steady_time: i64,
    /// The transport, if any.
    pub transport: Option<&'a clap_event_transport>,
    /// Events for the plugin.
    pub in_events: &'a dyn EventSource,
    /// Where the plugin's events go.
    pub out_events: &'a mut dyn EventSink,
    /// The helpers to serve `clap.thread-pool` requests on for this call, or
    /// `None` to refuse them.
    pub helpers: Option<&'a dyn Helpers>,
}

impl std::fmt::Debug for ProcessCall<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessCall")
            .field("frames", &self.frames)
            .field("input_ports", &self.input_ports)
            .field("output_ports", &self.output_ports)
            .finish_non_exhaustive()
    }
}

/// The audio-thread half of one activation: the entries `process` runs
/// through, each under the instance's audio claim.
///
/// Made by [`Plugin::audio_side`](crate::Plugin::audio_side). It names no
/// main-thread entry, so a processor holding it cannot make one.
pub struct AudioSide {
    core: Arc<Core>,
    /// The ports the activation declared; `process` is handed exactly these.
    layout: Arc<PortLayout>,
    _not_sync: PhantomData<Cell<()>>,
}

impl std::fmt::Debug for AudioSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioSide")
            .field("processing", &self.is_processing())
            .finish_non_exhaustive()
    }
}

impl AudioSide {
    pub(crate) fn new(core: Arc<Core>, layout: Arc<PortLayout>) -> Self {
        Self {
            core,
            layout,
            _not_sync: PhantomData,
        }
    }

    pub(crate) fn core(&self) -> &Arc<Core> {
        &self.core
    }

    /// Whether `start_processing` has run and `stop_processing` has not.
    #[must_use]
    pub fn is_processing(&self) -> bool {
        self.core.processing.load(Ordering::Relaxed)
    }

    /// Whether the instance can no longer be called: destroyed (its `Plugin`
    /// dropped) or deactivated. Read under the claim, it is exact.
    #[must_use]
    pub fn is_retired(&self) -> bool {
        self.core.retired.load(Ordering::Acquire) || !self.core.active.load(Ordering::Acquire)
    }

    /// `plugin.reset`, a no-op once retired or poisoned. Never waits: while the main
    /// thread holds the instance the reset is owed, and the next block runs it
    /// first.
    pub fn reset(&mut self) {
        match self.core.roles.try_claim() {
            Ok(_claim) => self.reset_claimed(),
            Err(Refused::Held) => self.core.reset_owed.store(true, Ordering::Release),
            Err(Refused::Dead) => {}
        }
    }

    /// `plugin.reset` under a claim the caller holds.
    fn reset_claimed(&self) {
        self.core.reset_owed.store(false, Ordering::Release);
        if self.is_retired() {
            return;
        }
        // SAFETY: the instance is alive (not retired, claim held: `Plugin`'s
        // drop cannot destroy it meanwhile) and audio-side entries are
        // serialised by the claim.
        unsafe {
            if let Some(reset) = (*self.core.raw()).reset {
                reset(self.core.raw());
            }
        }
    }

    /// `plugin.stop_processing` if processing; a no-op once retired.
    ///
    /// Never waits: a recall runs this on the audio thread, and the main
    /// thread may hold the instance then (a parameter flush). The plugin is
    /// left processing in that case, and the next deactivation stops it under
    /// its own claim, as CLAP requires before `deactivate`.
    pub fn stop(&mut self) {
        let Ok(_claim) = self.core.roles.try_claim() else {
            return;
        };
        if self.is_retired() || !self.core.processing.swap(false, Ordering::Relaxed) {
            return;
        }
        // SAFETY: as `reset`; `stop_processing` follows the
        // `start_processing` the flag recorded.
        unsafe {
            if let Some(stop) = (*self.core.raw()).stop_processing {
                stop(self.core.raw());
            }
        }
    }

    /// Runs one block: starts processing if it is not, binds the buffers and
    /// calls `process`.
    ///
    /// Takes the audio claim for the whole call. Helpers in `call` serve the
    /// plugin's `request_exec` calls for exactly the span of the plugin's
    /// `process`.
    ///
    /// # Errors
    /// See [`ProcessError`]; every error but `PluginReturnedError` leaves the
    /// plugin uncalled.
    pub fn process(
        &mut self,
        call: ProcessCall<'_, '_>,
    ) -> Result<crate::ProcessStatus, ProcessError> {
        let ProcessCall {
            scratch,
            mut audio,
            input_ports,
            output_ports,
            frames,
            steady_time,
            transport,
            in_events,
            out_events,
            helpers,
        } = call;
        // A block of the wrong width is refused before anything else, so the
        // answer does not depend on the instance's state.
        if scratch.format() != audio.format() {
            return Err(ProcessError::FormatMismatch);
        }
        // Never waits on the main thread: a block it holds the instance for
        // is refused as `Busy`.
        let _claim = self
            .core
            .roles
            .try_claim()
            .map_err(|refused| match refused {
                Refused::Held => ProcessError::Busy,
                Refused::Dead => ProcessError::Poisoned,
            })?;
        if self.is_retired() {
            return Err(ProcessError::Retired);
        }
        if self.core.reset_owed.load(Ordering::Acquire) {
            self.reset_claimed();
        }
        if frames > self.core.max_frames.load(Ordering::Acquire) {
            return Err(ProcessError::BlockTooLarge);
        }
        if frames < crate::plugin::MIN_FRAMES {
            return Err(ProcessError::BlockTooSmall);
        }
        // The plugin indexes `audio_inputs`/`audio_outputs` by the ports it
        // declared and trusts the counts (`process.h`), so a layout that
        // differs from them is refused before the plugin is called.
        if input_ports != self.layout.inputs || output_ports != self.layout.outputs {
            return Err(ProcessError::PortsMismatch);
        }
        // The width is matched here, once per block, and only to bind the
        // typed slices into the scratch's port tables. Everything after is
        // width-independent: the tables are `clap_audio_buffer`s.
        let (input_bufs, output_bufs) = match (&mut scratch.pool, &mut audio) {
            (Pool::F32(typed), Planar::F32 { inputs, outputs }) => {
                typed.bind(
                    *inputs,
                    outputs,
                    input_ports,
                    output_ports,
                    &self.layout.pairs,
                    frames as usize,
                )?;
                typed.tables()
            }
            (Pool::F64(typed), Planar::F64 { inputs, outputs }) => {
                typed.bind(
                    *inputs,
                    outputs,
                    input_ports,
                    output_ports,
                    &self.layout.pairs,
                    frames as usize,
                )?;
                typed.tables()
            }
            // Unreachable: the widths were compared above.
            _ => return Err(ProcessError::FormatMismatch),
        };
        self.ensure_processing()?;

        let plugin = self.core.raw();
        // SAFETY: the instance is alive (above).
        let process_fn = unsafe { (*plugin).process };
        let status = match process_fn {
            None => CLAP_PROCESS_CONTINUE,
            Some(process_fn) => with_input(in_events, &self.core.panics, |in_raw| {
                with_output(out_events, &self.core.panics, |out_raw| {
                    let data = clap_process {
                        steady_time,
                        frames_count: frames,
                        transport: transport.map_or(ptr::null(), ptr::from_ref),
                        audio_inputs: input_bufs.as_ptr(),
                        audio_outputs: output_bufs.as_mut_ptr(),
                        audio_inputs_count: input_bufs.len() as u32,
                        audio_outputs_count: output_bufs.len() as u32,
                        in_events: in_raw,
                        out_events: out_raw,
                    };
                    // SAFETY: the plugin's own `process` with the instance and
                    // a `clap_process` whose every pointer is valid for the
                    // call: the tables were bound just above to `frames`-long
                    // channels (checked) that the caller's slices or the pad
                    // keep borrowed (`audio` is held to the end of this
                    // function); the lists are the stack lists built here; the
                    // transport is borrowed from the caller. The claim is held,
                    // so this is the only audio-side call.
                    let run = || unsafe { process_fn(plugin, &data) };
                    // The `exec` is this instance's own, read from its vtable.
                    match helpers.zip(self.core.thread_pool_exec()) {
                        Some((helpers, exec)) => {
                            PoolRequest::new(self.core.host_id(), helpers, plugin, exec).serve(run)
                        }
                        None => run(),
                    }
                })
            }),
        };

        if status == CLAP_PROCESS_ERROR {
            audio.silence_outputs();
            return Err(ProcessError::PluginReturnedError);
        }
        Ok(crate::ProcessStatus::from_raw(status))
    }

    /// Starts processing if it has not been, under the claim `process` holds.
    fn ensure_processing(&self) -> Result<(), ProcessError> {
        if self.core.processing.load(Ordering::Relaxed) {
            return Ok(());
        }
        // SAFETY: the instance is alive and the claim is held (the caller).
        let start = unsafe { (*self.core.raw()).start_processing };
        if let Some(start) = start {
            // SAFETY: as above; `start_processing` precedes `process`.
            if !unsafe { start(self.core.raw()) } {
                return Err(ProcessError::StartFailed);
            }
        }
        self.core.processing.store(true, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Typed::bind` over slice tables: the views a caller holds, built once.
    trait BindSlices<T: Width> {
        fn bind_slices(
            &mut self,
            inputs: &[&[T]],
            outputs: &mut [&mut [T]],
            input_ports: &[u32],
            output_ports: &[u32],
            frames: usize,
        ) -> Result<(), ProcessError> {
            self.bind_paired(inputs, outputs, input_ports, output_ports, &[], frames)
        }

        fn bind_paired(
            &mut self,
            inputs: &[&[T]],
            outputs: &mut [&mut [T]],
            input_ports: &[u32],
            output_ports: &[u32],
            pairs: &[InPlace],
            frames: usize,
        ) -> Result<(), ProcessError>;
    }

    impl<T: Width> BindSlices<T> for Typed<T> {
        fn bind_paired(
            &mut self,
            inputs: &[&[T]],
            outputs: &mut [&mut [T]],
            input_ports: &[u32],
            output_ports: &[u32],
            pairs: &[InPlace],
            frames: usize,
        ) -> Result<(), ProcessError> {
            let input = if inputs.is_empty() {
                Planes::default()
            } else {
                Planes::new(inputs).expect("equal planes")
            };
            let mut output = if outputs.is_empty() {
                PlanesMut::default()
            } else {
                PlanesMut::new(outputs).expect("equal planes")
            };
            self.bind(input, &mut output, input_ports, output_ports, pairs, frames)
        }
    }

    /// RT regression: once the scratch has been sized at activation, `bind`
    /// only reuses capacity, with no heap grow.
    #[test]
    fn bind_is_allocation_free() {
        // main + sidechain stereo in, stereo out
        let input_ports = [2, 2];
        let output_ports = [2];
        let max_frames = 512usize;
        let mut scratch = Typed::<f32>::new();
        scratch.resize_for(&input_ports, &output_ports, max_frames);

        // The caller provides 2 input channels and 2 outputs.
        let in_a = [0.0f32; 512];
        let in_b = [0.0f32; 512];
        let mut out_a = [0.0f32; 512];
        let mut out_b = [0.0f32; 512];
        let inputs: [&[f32]; 2] = [&in_a, &in_b];

        // Warm up: the first call primes the pointer and buffer tables.
        let mut outputs: [&mut [f32]; 2] = [&mut out_a, &mut out_b];
        scratch
            .bind_slices(
                &inputs,
                &mut outputs,
                &input_ports,
                &output_ports,
                max_frames,
            )
            .unwrap();

        assert_no_alloc::assert_no_alloc(|| {
            for _ in 0..10_000 {
                scratch
                    .bind_slices(
                        &inputs,
                        &mut outputs,
                        &input_ports,
                        &output_ports,
                        max_frames,
                    )
                    .unwrap();
            }
        });
    }

    /// A layout the scratch was not sized for is refused without allocating,
    /// even when the pad total alone would cover it: five input channels in
    /// a scratch sized for four would grow the pointer table on the audio
    /// thread.
    #[test]
    fn a_layout_the_scratch_was_not_sized_for_is_refused_without_allocating() {
        let mut scratch = Typed::<f32>::new();
        scratch.resize_for(&[2, 2], &[2], 512);
        let in_a = [0.0f32; 512];
        let in_b = [0.0f32; 512];
        let mut out_a = [0.0f32; 512];
        let mut out_b = [0.0f32; 512];
        let inputs: [&[f32]; 2] = [&in_a, &in_b];
        let mut outputs: [&mut [f32]; 2] = [&mut out_a, &mut out_b];
        assert_no_alloc::assert_no_alloc(|| {
            // 5 + 1 = 6 channels: within the pad total (6), past the input side (4).
            assert_eq!(
                scratch.bind_slices(&inputs, &mut outputs, &[5], &[1], 512),
                Err(ProcessError::LayoutMismatch)
            );
            // Three ports where two were sized for.
            assert_eq!(
                scratch.bind_slices(&inputs, &mut outputs, &[1, 1, 1], &[2], 512),
                Err(ProcessError::LayoutMismatch)
            );
        });
    }

    /// A caller that supplies fewer channels than the plugin expects (a mono
    /// caller on a stereo input) is padded from the preallocated pool: no
    /// allocation either, and the pad is silent.
    #[test]
    fn bind_with_pad_is_allocation_free_and_silent() {
        let input_ports = [4];
        let output_ports = [2];
        let max_frames = 256usize;
        let mut scratch = Typed::<f32>::new();
        scratch.resize_for(&input_ports, &output_ports, max_frames);
        for channel in &mut scratch.pad {
            channel.fill(1.0);
        }

        // The caller only provides 1 input channel and 1 output channel.
        let in_ch = [0.5f32; 256];
        let mut out_ch = [0.0f32; 256];
        let inputs: [&[f32]; 1] = [&in_ch];
        let mut outputs: [&mut [f32]; 1] = [&mut out_ch];

        scratch
            .bind_slices(
                &inputs,
                &mut outputs,
                &input_ports,
                &output_ports,
                max_frames,
            )
            .unwrap();
        assert_no_alloc::assert_no_alloc(|| {
            for _ in 0..1_000 {
                scratch
                    .bind_slices(
                        &inputs,
                        &mut outputs,
                        &input_ports,
                        &output_ports,
                        max_frames,
                    )
                    .unwrap();
            }
        });
        // Three padded input channels and one padded output channel, all
        // silent after the bind that follows a dirty pool.
        assert_eq!(scratch.input_ptrs.len(), 4);
        assert_eq!(scratch.output_ptrs.len(), 2);
        assert!(
            scratch
                .pad
                .iter()
                .take(4)
                .all(|c| c.iter().all(|&s| s == 0.0))
        );
    }

    /// A channel shorter than the block is refused before any pointer is
    /// taken: the plugin would write past it.
    #[test]
    fn a_channel_shorter_than_the_block_is_refused() {
        let ports = [1];
        let mut scratch = Typed::<f32>::new();
        scratch.resize_for(&ports, &ports, 64);
        let short = [0.0f32; 32];
        let mut out = [0.0f32; 64];
        let inputs: [&[f32]; 1] = [&short];
        let mut outputs: [&mut [f32]; 1] = [&mut out];
        assert_eq!(
            scratch.bind_slices(&inputs, &mut outputs, &ports, &ports, 64),
            Err(ProcessError::BufferTooShort)
        );
    }

    /// A block longer than the pad the scratch was sized for is refused when
    /// it needs a pad channel.
    #[test]
    fn a_block_longer_than_the_scratch_is_refused() {
        let ports = [2];
        let mut scratch = Typed::<f32>::new();
        scratch.resize_for(&ports, &ports, 16);
        let mut outputs: [&mut [f32]; 0] = [];
        assert_eq!(
            scratch.bind_slices(&[], &mut outputs, &ports, &ports, 64),
            Err(ProcessError::BlockTooLarge)
        );
    }

    /// The 64-bit kernel's `bind` holds the same contracts as the 32-bit one:
    /// no allocation on a steady block, a padded channel is silent, a layout it
    /// was not sized for or a short channel is refused.
    #[test]
    fn the_64bit_scratch_binds_like_the_32bit_one() {
        let input_ports = [4];
        let output_ports = [2];
        let mut scratch = Typed::<f64>::new();
        scratch.resize_for(&input_ports, &output_ports, 256);
        for channel in &mut scratch.pad {
            channel.fill(1.0);
        }
        let in_ch = [0.5f64; 256];
        let mut out_ch = [0.0f64; 256];
        let inputs: [&[f64]; 1] = [&in_ch];
        let mut outputs: [&mut [f64]; 1] = [&mut out_ch];
        scratch
            .bind_slices(&inputs, &mut outputs, &input_ports, &output_ports, 256)
            .unwrap();
        assert_no_alloc::assert_no_alloc(|| {
            for _ in 0..1_000 {
                scratch
                    .bind_slices(&inputs, &mut outputs, &input_ports, &output_ports, 256)
                    .unwrap();
            }
            assert_eq!(
                scratch.bind_slices(&inputs, &mut outputs, &[5], &[1], 256),
                Err(ProcessError::LayoutMismatch)
            );
        });
        assert!(
            scratch
                .pad
                .iter()
                .take(4)
                .all(|c| c.iter().all(|&s| s == 0.0))
        );

        let short = [0.0f64; 32];
        let short_in: [&[f64]; 1] = [&short];
        let mut one = [0.0f64; 256];
        let mut one_out: [&mut [f64]; 1] = [&mut one];
        let mut mono = Typed::<f64>::new();
        mono.resize_for(&[1], &[1], 256);
        assert_eq!(
            mono.bind_slices(&short_in, &mut one_out, &[1], &[1], 256),
            Err(ProcessError::BufferTooShort)
        );
    }

    /// `ports.silence#1`, `ports.unfed#1`: an input channel the caller did not
    /// supply is flagged constant on its port over a valid zeroed buffer, and
    /// a channel the caller did supply is not; an output is never flagged.
    #[test]
    fn only_an_unfed_input_channel_is_flagged_constant() {
        let (input_ports, output_ports) = ([2, 2], [2]);
        let mut scratch = Typed::<f32>::new();
        scratch.resize_for(&input_ports, &output_ports, 64);
        for channel in &mut scratch.pad {
            channel.fill(1.0);
        }
        // Three input channels fed of four: port 0 whole, port 1's first.
        let fed = [0.5f32; 64];
        let inputs: [&[f32]; 3] = [&fed, &fed, &fed];
        let (mut left, mut right) = ([0.0f32; 64], [0.0f32; 64]);
        let mut outputs: [&mut [f32]; 2] = [&mut left, &mut right];
        scratch
            .bind_slices(&inputs, &mut outputs, &input_ports, &output_ports, 64)
            .unwrap();
        let masks: Vec<u64> = scratch.input_bufs.iter().map(|b| b.constant_mask).collect();
        assert_eq!(masks, [0b00, 0b10]);
        assert!(scratch.output_bufs.iter().all(|b| b.constant_mask == 0));
        // SAFETY: the pointer table was bound for four channels of 64 frames.
        let unfed = unsafe { std::slice::from_raw_parts(scratch.input_ptrs[3], 64) };
        assert!(unfed.iter().all(|&s| s == 0.0));
    }

    /// `ports.inplace#1`: a pair's input channels name the output channels'
    /// buffers, which hold the caller's input (silence for an unfed channel)
    /// whatever the output held, and a fed channel is never flagged; an
    /// unpaired port keeps its own buffers.
    #[test]
    fn a_pair_shares_one_buffer_holding_the_callers_input() {
        let (input_ports, output_ports) = ([2, 1], [2, 1]);
        let pairs = [InPlace {
            input: 0,
            output: 0,
        }];
        let mut scratch = Typed::<f32>::new();
        scratch.resize_for(&input_ports, &output_ports, 64);
        let (a, b, c) = ([0.25f32; 64], [0.5f32; 64], [0.75f32; 64]);
        let inputs: [&[f32]; 3] = [&a, &b, &c];
        // The output holds a seed the plugin must never read as input.
        let (mut o0, mut o1, mut o2) = ([9.0f32; 64], [9.0f32; 64], [9.0f32; 64]);
        let mut outputs: [&mut [f32]; 3] = [&mut o0, &mut o1, &mut o2];
        scratch
            .bind_paired(
                &inputs,
                &mut outputs,
                &input_ports,
                &output_ports,
                &pairs,
                64,
            )
            .unwrap();
        assert_eq!(scratch.input_ptrs[..2], scratch.output_ptrs[..2]);
        assert_ne!(scratch.input_ptrs[2], scratch.output_ptrs[2]);
        assert!(scratch.input_bufs.iter().all(|b| b.constant_mask == 0));
        assert_eq!(o0, a);
        assert_eq!(o1, b);
        assert_eq!(o2, [9.0; 64], "an unpaired output is not touched");
    }

    /// A paired input the caller did not supply is silence in the shared
    /// buffer, not whatever the output held, and its channels are flagged
    /// constant.
    #[test]
    fn an_unfed_paired_input_is_silence_in_the_shared_buffer() {
        let ports = [2];
        let pairs = [InPlace {
            input: 0,
            output: 0,
        }];
        let mut scratch = Typed::<f64>::new();
        scratch.resize_for(&ports, &ports, 64);
        let (mut o0, mut o1) = ([9.0f64; 64], [9.0f64; 64]);
        let mut outputs: [&mut [f64]; 2] = [&mut o0, &mut o1];
        assert_no_alloc::assert_no_alloc(|| {
            scratch
                .bind_paired(&[], &mut outputs, &ports, &ports, &pairs, 64)
                .unwrap();
        });
        assert_eq!(o0, [0.0; 64]);
        assert_eq!(o1, [0.0; 64]);
        assert_eq!(scratch.input_bufs[0].constant_mask, 0b11);
    }

    /// A paired input of which the caller fed the first channel flags only
    /// the unfed one.
    #[test]
    fn only_the_unfed_channel_of_a_paired_input_is_flagged() {
        let ports = [2];
        let pairs = [InPlace {
            input: 0,
            output: 0,
        }];
        let mut scratch = Typed::<f32>::new();
        scratch.resize_for(&ports, &ports, 64);
        let fed = [0.5f32; 64];
        let inputs: [&[f32]; 1] = [&fed];
        let (mut o0, mut o1) = ([9.0f32; 64], [9.0f32; 64]);
        let mut outputs: [&mut [f32]; 2] = [&mut o0, &mut o1];
        scratch
            .bind_paired(&inputs, &mut outputs, &ports, &ports, &pairs, 64)
            .unwrap();
        assert_eq!(scratch.input_bufs[0].constant_mask, 0b10);
        assert_eq!(o0, fed);
        assert_eq!(o1, [0.0; 64]);
    }
}
