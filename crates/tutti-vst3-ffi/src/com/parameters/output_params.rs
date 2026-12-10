//! The output `IParameterChanges`: the list a plugin fills through
//! `addParameterData` and `addPoint` during one `process` call.
//!
//! The plugin's stamps and values are wire records: the list keeps each
//! point's `i32` stamp and `f64` value as the plugin wrote it, because the
//! plugin's call does not tell the list which block it is in. A stamp becomes
//! an [`Offset`] only in [`fill_changes`](OutputParameterChangesImpl::fill_changes),
//! against the [`Window`] the host handed that call; a stamp outside the
//! window is clamped to its first or last frame and counted in
//! [`points_outside_block`](OutputParameterChangesImpl::points_outside_block).
//!
//! The list and each queue sit in an [`AudioThreadCell`] and take every borrow
//! with `try_` (see [`super::param_changes`]): a plugin thread still inside a
//! call costs the host a refused, counted [`clear`](OutputParameterChangesImpl::clear)
//! or read, never a wait. The queues are built once and a block reuses the
//! first `live` of them, so nothing allocates after construction.

use super::{Busy, Lost};
use crate::guard::{In, Out};
use tutti_derive::OpaqueDebug;
use tutti_graph_node::Offset;
use tutti_plugin_types::{ParameterChanges, Window, replace_latest_by};
use tutti_rt::{AudioThreadCell, CappedVec, PanicTally, TallyWriter, tally};
use tutti_units::{Calls, Losses, Normalized, ParamId};
use vst3::Steinberg::Vst::{
    IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait, kNoParamId,
};
use vst3::Steinberg::{kInvalidArgument, kResultFalse, kResultOk, tresult};
use vst3::{Class, ComWrapper};

/// What one [`fill_changes`](OutputParameterChangesImpl::fill_changes) read did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "a refused read yields nothing"]
pub enum OutputRead {
    /// Every point the plugin emitted was appended.
    Delivered,
    /// A plugin thread held the list or a queue: no point was appended, and
    /// the list counted `busy` reads in [`busy`](OutputParameterChangesImpl::busy).
    Refused {
        /// The busy reads this call added to the list's count.
        busy: Calls,
    },
}

impl OutputRead {
    /// The busy reads this call added to the list's count: none when delivered.
    pub fn busy(self) -> Calls {
        match self {
            Self::Delivered => Calls::ZERO,
            Self::Refused { busy } => busy,
        }
    }
}

/// A point as the plugin wrote it. This is the COM ABI, where types stop: the
/// stamp is the plugin's `i32` frame and the value its `f64`, neither checked.
#[derive(Debug, Clone, Copy)]
struct WirePoint {
    stamp: i32,
    value: f64,
}

/// One parameter's points this block, in the order the plugin added them.
struct QueueState {
    param_id: ParamId,
    points: CappedVec<WirePoint>,
}

struct OutputParamValueQueue {
    state: AudioThreadCell<QueueState>,
    /// Points the plugin's `addPoint` took and could not keep whole. Atomic,
    /// beside `state`, so a COM entry that finds `state` borrowed still counts.
    evicted: Lost,
    /// Points the plugin's `addPoint` offered while the queue was held, which
    /// the queue never took.
    refused: Lost,
    /// Contains a panic in a method the plugin calls.
    panics: PanicTally,
}

impl Class for OutputParamValueQueue {
    type Interfaces = (IParamValueQueue,);
}

impl OutputParamValueQueue {
    /// An empty queue with room for exactly `room` points. Allocates.
    fn with_room(room: usize, panics: PanicTally) -> ComWrapper<Self> {
        ComWrapper::new(Self {
            state: AudioThreadCell::new(QueueState {
                param_id: ParamId::new(0),
                points: CappedVec::with_capacity(room),
            }),
            evicted: Lost::new(),
            refused: Lost::new(),
            panics,
        })
    }

    /// A hold on the queue as a plugin thread inside `addPoint` has one.
    #[cfg(test)]
    fn hold(&self) -> impl Sized + '_ {
        self.state.borrow_mut()
    }

    /// Whether the queue is the live one filed under `id`; `None` while
    /// another thread writes it, when the queue's id cannot be read.
    fn is_filed_under(&self, id: ParamId) -> Option<bool> {
        self.state.try_borrow().map(|s| s.param_id == id)
    }

    /// Empties the queue and files it under `id`; `None` while another thread
    /// reads or writes it.
    fn reset_for(&self, id: ParamId) -> Option<()> {
        let mut state = self.state.try_borrow_mut()?;
        state.param_id = id;
        state.points.clear();
        Some(())
    }

    /// Adds each point `place` gives a frame for to `out` under the queue's
    /// parameter, its value clamped to the unit interval; `None` while another
    /// thread writes the queue.
    fn append_to(
        &self,
        out: &mut ParameterChanges,
        mut place: impl FnMut(i32) -> Option<Offset>,
    ) -> Option<()> {
        let state = self.state.try_borrow()?;
        for point in state.points.iter() {
            if let Some(at) = place(point.stamp) {
                out.add_change(state.param_id, at, Normalized::clamped(point.value));
            }
        }
        Some(())
    }
}

impl IParamValueQueueTrait for OutputParamValueQueue {
    /// `kNoParamId` while another thread is resetting the queue.
    unsafe fn getParameterId(&self) -> u32 {
        self.panics.run(kNoParamId, || {
            // The ABI's bare `ParamID`, which is where the opaque id leaves.
            self.state
                .try_borrow()
                .map_or(kNoParamId, |s| s.param_id.get())
        })
    }

    /// Zero while another thread is writing the queue.
    unsafe fn getPointCount(&self) -> i32 {
        self.panics.run(0, || {
            self.state
                .try_borrow()
                .map_or(0, |s| i32::try_from(s.points.len()).unwrap_or(i32::MAX))
        })
    }

    /// `kResultFalse` while another thread is writing the queue.
    unsafe fn getPoint(&self, index: i32, sample_offset: *mut i32, value: *mut f64) -> tresult {
        // SAFETY: COM out-parameters: each null or valid for this call.
        let (stamp_out, value_out) = unsafe { (Out::new(sample_offset), Out::new(value)) };
        self.panics.run(vst3::Steinberg::kInternalError, || {
            let Some(state) = self.state.try_borrow() else {
                return kResultFalse;
            };
            let Some(point) = usize::try_from(index)
                .ok()
                .and_then(|i| state.points.get(i))
            else {
                return kInvalidArgument;
            };
            stamp_out.set(point.stamp);
            value_out.set(point.value);
            kResultOk
        })
    }

    /// Keeps the plugin's point as written within the queue's room, `kResultOk`
    /// with its `index`. Past the room the queue keeps its latest point: one
    /// no earlier than the latest takes its place (`kResultOk` with that
    /// slot's `index`), an earlier one is dropped (`kResultFalse`, `index`
    /// untouched). Either way a point is lost, counted
    /// ([`points_dropped`](OutputParameterChangesImpl::points_dropped)).
    /// While another thread reads or writes the queue the point is refused,
    /// `kResultFalse`, and counted too. Never allocates.
    unsafe fn addPoint(&self, sample_offset: i32, value: f64, index: *mut i32) -> tresult {
        // SAFETY: a COM out-parameter: null or valid for this call.
        let index = unsafe { Out::new(index) };
        self.panics.run(vst3::Steinberg::kInternalError, || {
            let Some(mut state) = self.state.try_borrow_mut() else {
                self.refused.add(1);
                return kResultFalse;
            };
            let point = WirePoint {
                stamp: sample_offset,
                value,
            };
            let at = match state.points.push_within_capacity(point) {
                Ok(()) => Some(state.points.len() - 1),
                Err(point) => {
                    self.evicted.add(1);
                    replace_latest_by(state.points.as_mut_slice(), point, |p| p.stamp)
                }
            };
            match at {
                Some(i) => {
                    index.set(i32::try_from(i).unwrap_or(i32::MAX));
                    kResultOk
                }
                None => kResultFalse,
            }
        })
    }
}

/// The host's output `IParameterChanges`: a pool of preallocated queues the
/// plugin fills through `addParameterData` during one `process` call, which
/// the host reads back with [`fill_changes`](Self::fill_changes).
///
/// The host reaches the list only through [`clear`](Self::clear) and
/// [`fill_changes`](Self::fill_changes); both take `try_` borrows and count a
/// refusal in [`busy`](Self::busy).
#[derive(OpaqueDebug)]
pub struct OutputParameterChangesImpl {
    /// The count of live queues: what the plugin's `addParameterData` and the
    /// host's `clear` both change.
    live: AudioThreadCell<usize>,
    /// The pool of queues, built once and never resized. The first `live` are
    /// this block's.
    queues: Box<[ComWrapper<OutputParamValueQueue>]>,
    /// Calls to `addParameterData` the list refused: past its queues, or while
    /// another thread held it.
    refused: Lost,
    /// Calls the host skipped because a plugin thread held the list or one of
    /// its queues.
    busy: TallyWriter<Calls>,
    /// Points `fill_changes` read whose stamp was outside its window.
    outside: Lost,
    /// Contains a panic in a method the plugin calls.
    panics: PanicTally,
}

impl Class for OutputParameterChangesImpl {
    type Interfaces = (IParameterChanges,);
}

impl OutputParameterChangesImpl {
    /// An empty list of `queues` queues of `room` points each. A panic in a
    /// method the plugin calls on the list or a queue is contained by
    /// `panics`. Allocates; call it off the audio thread with every queue a
    /// block can carry.
    pub fn with_queues(queues: usize, room: usize, panics: PanicTally) -> ComWrapper<Self> {
        ComWrapper::new(Self {
            live: AudioThreadCell::new(0),
            queues: (0..queues)
                .map(|_| OutputParamValueQueue::with_room(room, panics.clone()))
                .collect(),
            refused: Lost::new(),
            busy: tally::<Calls>().writer(),
            outside: Lost::new(),
            panics,
        })
    }

    /// Empties the list for the next block: the queues stay in the pool, so
    /// this frees nothing and never allocates.
    ///
    /// # Errors
    ///
    /// [`Busy`], counted in [`busy`](Self::busy), while a plugin thread is
    /// inside a call on the list; the list is left as it was.
    pub fn clear(&self) -> Result<(), Busy> {
        let Some(mut live) = self.live.try_borrow_mut() else {
            self.busy.add(Calls::new(1));
            return Err(Busy);
        };
        *live = 0;
        Ok(())
    }

    /// The calls the host skipped because a plugin thread held the list
    /// or one of its queues ([`clear`](Self::clear),
    /// [`fill_changes`](Self::fill_changes)).
    pub fn busy(&self) -> Calls {
        self.busy.get()
    }

    /// Points lost to the room since the list was built, by kind: the
    /// plugin's `addPoint` past a queue's room is [`Losses::evicted`] (the
    /// queue took the call and had no room), and each `addParameterData` or
    /// `addPoint` refused, past the queues or while a queue was held, is
    /// [`Losses::refused`] (the list never took it). Zero while the plugin
    /// stays within the room the list was built for. A stamp outside the
    /// block is no loss of this kind
    /// ([`points_outside_block`](Self::points_outside_block)).
    pub fn points_dropped(&self) -> Losses {
        let evicted: u64 = self.queues.iter().map(|q| q.evicted.get()).sum();
        let refused: u64 = self.queues.iter().map(|q| q.refused.get()).sum();
        Losses::evicted(evicted) + Losses::refused(refused + self.refused.get())
    }

    /// Points read by [`fill_changes`](Self::fill_changes) whose stamp was
    /// outside the window (negative, or at or past its length), each placed on
    /// the window's nearest frame, or dropped when the window has none. Each is
    /// [`Losses::late`].
    pub fn points_outside_block(&self) -> Losses {
        Losses::late(self.outside.get())
    }

    /// Appends the plugin's emitted parameter changes to a caller-supplied
    /// pooled [`ParameterChanges`], each stamp a frame of `window` and each
    /// point placed on that frame of the block. A negative stamp lands on the
    /// window's first frame and one at or past its length on its last, counted
    /// in [`points_outside_block`](Self::points_outside_block); a window with
    /// no frame drops its points, counted the same way. Values are clamped to
    /// the unit interval.
    ///
    /// The caller clears `out` once per block, so a block rendered in several
    /// calls collects every call's points in order, and for an `out` built
    /// [`ParameterChanges::reserved`] this never allocates.
    ///
    /// While a plugin thread is inside the list or one of its queues the read
    /// is [`OutputRead::Refused`], counted once in [`busy`](Self::busy): `out`
    /// keeps what it held before the call
    /// ([`ParameterChanges::append_all_or_none`]).
    #[must_use = "a refused read yields nothing"]
    pub fn fill_changes(&self, out: &mut ParameterChanges, window: Window) -> OutputRead {
        let mut outside = 0;
        let read = out.append_all_or_none(|out| {
            let Some(live) = self.live.try_borrow() else {
                self.busy.add(Calls::new(1));
                return None;
            };
            for queue in self.queues.iter().take(*live) {
                let read = queue.append_to(out, |stamp| Self::place(window, stamp, &mut outside));
                if read.is_none() {
                    self.busy.add(Calls::new(1));
                    return None;
                }
            }
            Some(())
        });
        // Counted once the read is whole: a refused read is made again.
        if read.is_some() {
            self.outside.add(outside);
        }
        match read {
            Some(()) => OutputRead::Delivered,
            None => OutputRead::Refused {
                busy: Calls::new(1),
            },
        }
    }

    /// The frame of the block `stamp` names in `window`, clamped to its first
    /// or last frame (and counted in `outside`) when it is outside; `None`
    /// for a window with no frame.
    fn place(window: Window, stamp: i32, outside: &mut u64) -> Option<Offset> {
        window.block_offset(stamp).or_else(|| {
            *outside += 1;
            let edge = if stamp < 0 {
                0
            } else {
                i32::try_from(window.len.get().saturating_sub(1)).unwrap_or(i32::MAX)
            };
            window.block_offset(edge)
        })
    }

    /// A hold on the list as a plugin thread inside `addParameterData` has one.
    #[cfg(test)]
    pub(crate) fn hold_list(&self) -> impl Sized + '_ {
        self.live.borrow_mut()
    }

    /// A hold on queue `index` as a plugin thread inside `addPoint` has one.
    #[cfg(test)]
    pub(crate) fn hold_queue(&self, index: usize) -> impl Sized + '_ {
        self.queues[index].hold()
    }

    /// How many queues are live this block.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        *self.live.borrow()
    }
}

/// Every entry point takes its borrow with `try_`: a plugin thread that reads
/// the list while another of its threads adds to it gets the method's failure
/// value (zero, null), where a panicking borrow would unwind into the plugin's
/// C++ frame and abort the process.
impl IParameterChangesTrait for OutputParameterChangesImpl {
    /// Zero while another thread is adding to the list.
    unsafe fn getParameterCount(&self) -> i32 {
        self.panics.run(0, || {
            self.live
                .try_borrow()
                .map_or(0, |live| i32::try_from(*live).unwrap_or(i32::MAX))
        })
    }

    /// Null while another thread is adding to the list.
    unsafe fn getParameterData(&self, index: i32) -> *mut IParamValueQueue {
        self.panics.run(std::ptr::null_mut(), || {
            let Some(live) = self.live.try_borrow() else {
                return std::ptr::null_mut();
            };
            let queue = usize::try_from(index)
                .ok()
                .filter(|&i| i < *live)
                .and_then(|i| self.queues.get(i));
            // Borrowed pointer: VST3 plugins do not release queues returned here.
            queue
                .and_then(|q| q.as_com_ref::<IParamValueQueue>())
                .map_or(std::ptr::null_mut(), |r| r.as_ptr())
        })
    }

    /// The queue for `id` this block: the live one already filed under `id`,
    /// or the next of the list's queues, emptied for it, with its `index`.
    /// Past the list's queues it returns null, the failure the SDK's samples
    /// check for, counted in [`points_dropped`](OutputParameterChangesImpl::points_dropped);
    /// it never allocates. It also returns null, counted, while another
    /// thread reads or adds to the list or holds a live queue, whose id it
    /// cannot read, or the queue it would reuse.
    unsafe fn addParameterData(&self, id: *const u32, index: *mut i32) -> *mut IParamValueQueue {
        // SAFETY: a COM out-parameter: null or valid for this call.
        let index = unsafe { Out::new(index) };
        // SAFETY: a COM in-parameter: null or valid for this call.
        let id = unsafe { In::new(id) };
        self.panics.run(std::ptr::null_mut(), || {
            let Some(param_id) = id.read().map(ParamId::new) else {
                return std::ptr::null_mut();
            };
            let Some(mut live) = self.live.try_borrow_mut() else {
                self.refused.add(1);
                return std::ptr::null_mut();
            };
            // A held queue's id is unreadable, so the call is refused: it may be
            // the queue for `param_id`, and a second one would split its points.
            let mut filed = None;
            for (at, queue) in self.queues[..*live].iter().enumerate() {
                match queue.is_filed_under(param_id) {
                    Some(true) => {
                        filed = Some(at);
                        break;
                    }
                    Some(false) => {}
                    None => {
                        self.refused.add(1);
                        return std::ptr::null_mut();
                    }
                }
            }
            let at = match filed {
                Some(at) => at,
                None => {
                    let Some(free) = self.queues.get(*live) else {
                        self.refused.add(1);
                        return std::ptr::null_mut();
                    };
                    if free.reset_for(param_id).is_none() {
                        self.refused.add(1);
                        return std::ptr::null_mut();
                    }
                    *live += 1;
                    *live - 1
                }
            };
            index.set(i32::try_from(at).unwrap_or(i32::MAX));
            self.queues[at]
                .as_com_ref::<IParamValueQueue>()
                .map_or(std::ptr::null_mut(), |r| r.as_ptr())
        })
    }
}

/// Raw `IParameterChanges*` for `ProcessData`'s output slot, or null if the
/// wrapper can't expose the interface.
pub(crate) fn output_param_changes_ptr(
    changes: &ComWrapper<OutputParameterChangesImpl>,
) -> *mut IParameterChanges {
    changes
        .as_com_ref::<IParameterChanges>()
        .map_or(std::ptr::null_mut(), |r| r.as_ptr())
}

#[cfg(test)]
mod tests;
