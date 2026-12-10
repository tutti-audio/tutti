//! Automation at its frame: the points of a block, staged for the pre-render
//! notify that schedules them into the render in flight.
//!
//! `AudioUnitScheduleParameters` "is used to schedule intra-buffer changes to
//! the value of a parameter ... All of the parameter events must apply to the
//! current (and only apply to the current) audio unit render call, so the
//! events are scheduled as a part of the pre-render notification callback"
//! (`AUComponent.h`). So the block's points cannot be written from `render`
//! before it calls `AudioUnitRender`: they are staged here, and the notify the
//! activation installs ([`schedule_pending`]) hands them to the unit from inside
//! that call. A queue's points are linear breakpoints. A parameter the unit
//! flagged `kAudioUnitParameterFlag_CanRamp` gets each segment between two
//! points at different offsets as one ramped event (start value, end value,
//! start offset, duration in frames) and a step or a lone point as an
//! immediate event; any other parameter gets each point as an immediate event
//! at its frame, because the unit answers a ramped event on it without
//! applying a ramp.
//!
//! The points are staged once per block, at their block frames. A block cut into
//! pieces renders once per piece: [`Stage::arm`] names the piece's window before
//! each render, and the notify schedules the events that reach into it, each at
//! its offset counted from the window's start (a ramp that began before the
//! window starts at a negative offset, as the unit's ramp event allows).
//!
//! Both halves run on one thread, one after the other, inside a render; the
//! [`AudioThreadCell`] is the checked form of that, not a lock.

use std::sync::Arc;

use tutti_au_ffi::{ParamEvent, RenderNotification, RenderPhase, RenderUnit, ScheduleAddress};
use tutti_plugin_types::{ParameterQueue, Samples, Window};
use tutti_rt::{AudioThreadCell, CappedVec};

use crate::ranges::ParamBounds;
#[cfg(test)]
use tutti_plugin_types::fake::{at_frame, unit_value};

/// Events one block can stage across every parameter: past it a queue is
/// written at the block head instead (the last point), which costs timing and
/// never audio.
const EVENT_ROOM: usize = 4096;
/// Parameters one block can stage.
const RUN_ROOM: usize = 256;

/// How a parameter's points are scheduled, chosen from what its unit flagged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// The parameter is flagged `kAudioUnitParameterFlag_CanRamp`: a ramped
    /// event per segment.
    Ramped,
    /// The parameter is not: an immediate event per point.
    PerPoint,
}

impl Delivery {
    /// The delivery for a parameter that `can_ramp` or not.
    pub(crate) fn of(can_ramp: bool) -> Self {
        if can_ramp {
            Self::Ramped
        } else {
            Self::PerPoint
        }
    }
}

/// One block's staged automation.
pub(crate) struct Stage {
    /// Every staged event, queue after queue.
    events: CappedVec<ParamEvent>,
    /// `(parameter, end)`: the parameter whose events are `events[start..end]`,
    /// where `start` is the previous run's end.
    runs: CappedVec<(u32, usize)>,
    /// The value each staged parameter ends the block on, in plain units, for
    /// the listener notification after the render. Not cleared by the notify.
    ends: CappedVec<(u32, f32)>,
    /// The window the next render covers, set by [`arm`](Self::arm) and taken by
    /// the notify: a render the processor did not arm schedules nothing.
    window: Option<Window>,
    /// One run's events as the armed window sees them, rebased to its start.
    /// Capped at the room for the longest run the stage holds.
    scheduled: CappedVec<ParamEvent>,
}

/// The stage both halves of a render share.
pub(crate) type SharedStage = Arc<AudioThreadCell<Stage>>;

impl Stage {
    /// A stage with its whole room reserved, each collection capped at it.
    /// Allocates: build it off the audio thread.
    pub(crate) fn shared() -> SharedStage {
        Arc::new(AudioThreadCell::new(Self {
            events: CappedVec::with_capacity(EVENT_ROOM),
            runs: CappedVec::with_capacity(RUN_ROOM),
            ends: CappedVec::with_capacity(RUN_ROOM),
            window: None,
            scheduled: CappedVec::with_capacity(EVENT_ROOM),
        }))
    }

    /// Forgets the last block's staging.
    pub(crate) fn begin_block(&mut self) {
        self.events.clear();
        self.runs.clear();
        self.ends.clear();
        self.window = None;
    }

    /// Names the frames of the block the next render covers: its notify
    /// schedules the staged events that reach into them.
    pub(crate) fn arm(&mut self, window: Window) {
        self.window = Some(window);
    }

    /// Forgets the armed window, for a render that failed before its notify
    /// took it.
    pub(crate) fn disarm(&mut self) {
        self.window = None;
    }

    /// Stages `queue` for its parameter, in plain units. [`Delivery::Ramped`]
    /// gives a ramped event for each segment between two points at different
    /// offsets, and an immediate event for a lone point and for the value a
    /// step lands on; [`Delivery::PerPoint`] gives one immediate event per
    /// point at its frame. `false` when it does not fit, with nothing staged,
    /// for the caller to write the parameter at the head instead.
    pub(crate) fn stage(
        &mut self,
        queue: &ParameterQueue,
        bounds: ParamBounds,
        delivery: Delivery,
    ) -> bool {
        let points = queue.points.len();
        if points == 0 {
            return true;
        }
        if self.runs.is_full() || self.events.remaining() < points {
            return false;
        }
        let points = &queue.points[..];
        // `AudioUnitParameterEvent`'s buffer offsets are `i32`: the ABI's own type.
        let offset = |i: usize| i32::try_from(points[i].sample_offset.get()).unwrap_or(i32::MAX);
        let plain = |i: usize| bounds.word(points[i].value);
        for i in 0..points.len() {
            let next = i + 1;
            if delivery == Delivery::PerPoint {
                self.events.push(ParamEvent::Immediate {
                    buffer_offset: offset(i) as u32,
                    value: plain(i),
                });
            } else if next < points.len() && offset(next) > offset(i) {
                self.events.push(ParamEvent::Ramped {
                    start_buffer_offset: offset(i),
                    duration_frames: (offset(next) - offset(i)) as u32,
                    start_value: plain(i),
                    end_value: plain(next),
                });
            } else if next == points.len() && (i == 0 || offset(i - 1) == offset(i)) {
                self.events.push(ParamEvent::Immediate {
                    buffer_offset: offset(i) as u32,
                    value: plain(i),
                });
            }
        }
        let end = plain(points.len() - 1);
        let id = queue.param_id.get();
        self.runs.push((id, self.events.len()));
        self.ends.push((id, end));
        true
    }

    /// The parameters staged this block with the value each ends on.
    pub(crate) fn ends(&self) -> &[(u32, f32)] {
        &self.ends
    }

    /// Hands each staged parameter's events that reach into the armed window
    /// to `sink`, rebased to the window's start, and disarms: a render the
    /// processor did not arm schedules nothing. A parameter with no event in
    /// the window is not handed over.
    fn drain(&mut self, mut sink: impl FnMut(u32, &[ParamEvent])) {
        let Some(window) = self.window.take() else {
            return;
        };
        let mut start = 0;
        for &(id, end) in &self.runs {
            self.scheduled.clear();
            self.scheduled.extend(
                self.events[start..end]
                    .iter()
                    .filter_map(|&event| within(event, window)),
            );
            start = end;
            if !self.scheduled.is_empty() {
                sink(id, &self.scheduled);
            }
        }
    }

    /// How many events the next render would be offered: none until a window
    /// is armed, and none once the notify has taken it.
    #[cfg(test)]
    pub(crate) fn pending(&self) -> usize {
        self.window.map_or(0, |_| self.events.len())
    }
}

/// A block frame as the signed count a rebased offset is made from.
fn frame(frames: Samples) -> i64 {
    i64::try_from(frames.get()).unwrap_or(i64::MAX)
}

/// `event` as `window` sees it, its offset counted from the window's start, or
/// `None` when it does not reach into the window: an immediate event is in it
/// at its frame, a ramp from its first frame to its last.
fn within(event: ParamEvent, window: Window) -> Option<ParamEvent> {
    let from = frame(window.start);
    let to = frame(window.start + window.len);
    match event {
        ParamEvent::Immediate {
            buffer_offset,
            value,
        } => {
            let at = i64::from(buffer_offset);
            (from..to).contains(&at).then(|| ParamEvent::Immediate {
                buffer_offset: u32::try_from(at - from).unwrap_or(0),
                value,
            })
        }
        ParamEvent::Ramped {
            start_buffer_offset,
            duration_frames,
            start_value,
            end_value,
        } => {
            let first = i64::from(start_buffer_offset);
            let last = first + i64::from(duration_frames);
            (first < to && last > from).then(|| ParamEvent::Ramped {
                // Negative when the ramp began in an earlier window.
                start_buffer_offset: i32::try_from(first - from).unwrap_or(i32::MIN),
                duration_frames,
                start_value,
                end_value,
            })
        }
    }
}

/// The render notify's body: on the pre-render half, schedule what the
/// processor staged for this render.
pub(crate) fn schedule_pending(
    stage: &SharedStage,
    unit: &RenderUnit,
    notification: &RenderNotification,
) {
    if notification.phase != RenderPhase::Pre {
        return;
    }
    if let Some(mut stage) = stage.try_borrow_mut() {
        stage.drain(|id, events| {
            // The unit's refusal has nowhere to go: the audio thread cannot act
            // on it, and the parameter keeps the value it had.
            let _ = tutti_au_ffi::schedule(unit, id, ScheduleAddress::GLOBAL, events);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti_units::ParamId;

    fn queue(id: u32, points: &[(i32, f64)]) -> ParameterQueue {
        let mut queue = ParameterQueue::with_capacity(ParamId::new(id), points.len());
        for &(offset, value) in points {
            assert!(queue.add_point(at_frame(offset), unit_value(value)));
        }
        queue
    }

    fn window(start: usize, len: usize) -> Window {
        Window {
            start: Samples::new(start),
            len: Samples::new(len),
        }
    }

    /// What a render over `window` is offered.
    fn drained_in(stage: &mut Stage, window: Window) -> Vec<(u32, Vec<ParamEvent>)> {
        stage.arm(window);
        let mut runs = Vec::new();
        stage.drain(|id, events| runs.push((id, events.to_vec())));
        runs
    }

    /// What a render over the whole of a 1 024 frame block is offered.
    fn drained(stage: &mut Stage) -> Vec<(u32, Vec<ParamEvent>)> {
        drained_in(stage, window(0, 1_024))
    }

    /// A rampable parameter: a segment between two points at different offsets
    /// is one ramped event with its start and end values in the AU's plain
    /// units, its start offset and its length in frames; a lone point is an
    /// immediate event. Two parameters keep their own runs.
    ///
    /// Spec: tutti.params.au#4
    #[test]
    fn a_rampable_segment_is_a_ramp_and_a_lone_point_is_immediate() {
        let stage = Stage::shared();
        let mut stage = stage.borrow_mut();
        let bounds = ParamBounds {
            min: 0.0,
            max: 100.0,
        };
        assert!(stage.stage(
            &queue(7, &[(3, 0.5), (25, 0.75), (30, 0.25)]),
            bounds,
            Delivery::Ramped
        ));
        assert!(stage.stage(&queue(9, &[(4, 0.25)]), bounds, Delivery::Ramped));

        assert_eq!(
            drained(&mut stage),
            [
                (
                    7,
                    vec![
                        ParamEvent::Ramped {
                            start_buffer_offset: 3,
                            duration_frames: 22,
                            start_value: 50.0,
                            end_value: 75.0
                        },
                        ParamEvent::Ramped {
                            start_buffer_offset: 25,
                            duration_frames: 5,
                            start_value: 75.0,
                            end_value: 25.0
                        },
                    ]
                ),
                (
                    9,
                    vec![ParamEvent::Immediate {
                        buffer_offset: 4,
                        value: 25.0
                    }]
                ),
            ]
        );
        assert_eq!(stage.ends(), [(7, 25.0), (9, 25.0)]);
        let mut again = Vec::new();
        stage.drain(|id, events| again.push((id, events.to_vec())));
        assert!(again.is_empty(), "a render schedules once");
    }

    /// A render the processor did not arm schedules nothing, and a window sees
    /// only the events that reach into it, counted from its start: a ramp that
    /// began in an earlier window continues at a negative offset with its whole
    /// length and its own start value, and an immediate event is in the one
    /// window that holds its frame.
    #[test]
    fn a_window_sees_the_events_that_reach_into_it_from_its_start() {
        let stage = Stage::shared();
        let mut stage = stage.borrow_mut();
        let bounds = ParamBounds {
            min: 0.0,
            max: 100.0,
        };
        assert!(stage.stage(
            &queue(7, &[(3, 0.5), (25, 0.75), (30, 0.25)]),
            bounds,
            Delivery::Ramped
        ));
        assert!(stage.stage(&queue(9, &[(20, 0.25)]), bounds, Delivery::Ramped));

        let mut none = Vec::new();
        stage.drain(|id, events| none.push((id, events.to_vec())));
        assert!(none.is_empty(), "no window armed, nothing scheduled");

        assert_eq!(
            drained_in(&mut stage, window(0, 16)),
            [(
                7,
                vec![ParamEvent::Ramped {
                    start_buffer_offset: 3,
                    duration_frames: 22,
                    start_value: 50.0,
                    end_value: 75.0
                }]
            )]
        );
        assert_eq!(
            drained_in(&mut stage, window(16, 16)),
            [
                (
                    7,
                    vec![
                        ParamEvent::Ramped {
                            start_buffer_offset: -13,
                            duration_frames: 22,
                            start_value: 50.0,
                            end_value: 75.0
                        },
                        ParamEvent::Ramped {
                            start_buffer_offset: 9,
                            duration_frames: 5,
                            start_value: 75.0,
                            end_value: 25.0
                        },
                    ]
                ),
                (
                    9,
                    vec![ParamEvent::Immediate {
                        buffer_offset: 4,
                        value: 25.0
                    }]
                ),
            ]
        );
        assert!(drained_in(&mut stage, window(32, 16)).is_empty());
    }

    /// A render that fails before its notify runs leaves a window armed: after
    /// [`Stage::disarm`] the stage offers nothing to the next render.
    #[test]
    fn a_disarmed_stage_schedules_nothing() {
        let stage = Stage::shared();
        let mut stage = stage.borrow_mut();
        let bounds = ParamBounds { min: 0.0, max: 1.0 };
        assert!(stage.stage(&queue(1, &[(4, 0.5)]), bounds, Delivery::Ramped));
        stage.arm(window(0, 16));
        assert_eq!(stage.pending(), 1);
        stage.disarm();
        assert_eq!(stage.pending(), 0);
        let mut offered = Vec::new();
        stage.drain(|id, events| offered.push((id, events.to_vec())));
        assert!(offered.is_empty());
    }

    /// Two points at one offset are a step: the later value lands there as an
    /// immediate event, and a ramp that follows starts from it.
    #[test]
    fn two_points_at_one_offset_are_a_step() {
        let stage = Stage::shared();
        let mut stage = stage.borrow_mut();
        let bounds = ParamBounds { min: 0.0, max: 1.0 };
        assert!(stage.stage(
            &queue(1, &[(0, 0.0), (10, 0.5), (10, 1.0)]),
            bounds,
            Delivery::Ramped
        ));
        assert!(stage.stage(
            &queue(2, &[(10, 0.25), (10, 0.5), (30, 1.0)]),
            bounds,
            Delivery::Ramped
        ));
        assert_eq!(
            drained(&mut stage),
            [
                (
                    1,
                    vec![
                        ParamEvent::Ramped {
                            start_buffer_offset: 0,
                            duration_frames: 10,
                            start_value: 0.0,
                            end_value: 0.5
                        },
                        ParamEvent::Immediate {
                            buffer_offset: 10,
                            value: 1.0
                        },
                    ]
                ),
                (
                    2,
                    vec![ParamEvent::Ramped {
                        start_buffer_offset: 10,
                        duration_frames: 20,
                        start_value: 0.5,
                        end_value: 1.0
                    }]
                ),
            ]
        );
    }

    /// A queue that does not fit stages nothing at all, so the caller writes
    /// its parameter at the head instead of half of its points landing.
    #[test]
    fn a_queue_that_does_not_fit_stages_nothing() {
        let stage = Stage::shared();
        let mut stage = stage.borrow_mut();
        let bounds = ParamBounds { min: 0.0, max: 1.0 };
        let mut too_many = ParameterQueue::with_capacity(ParamId::new(1), EVENT_ROOM + 1);
        for offset in 0..=EVENT_ROOM as i32 {
            assert!(too_many.add_point(at_frame(offset), unit_value(0.5)));
        }
        assert!(!stage.stage(&too_many, bounds, Delivery::Ramped));
        assert!(drained(&mut stage).is_empty());
        assert!(stage.ends().is_empty());
    }

    const PLAIN: ParamBounds = ParamBounds {
        min: 0.0,
        max: 100.0,
    };

    fn immediate(buffer_offset: u32, value: f32) -> ParamEvent {
        ParamEvent::Immediate {
            buffer_offset,
            value,
        }
    }

    /// A parameter without `kAudioUnitParameterFlag_CanRamp` gets each point as
    /// an immediate event at its frame, in the AU's plain units, and ends on
    /// the last point.
    ///
    /// Spec: tutti.params.au#4, tutti.params.deliver#7
    #[test]
    fn a_parameter_that_cannot_ramp_gets_each_point_at_its_frame() {
        let stage = Stage::shared();
        let mut stage = stage.borrow_mut();
        let points = [(3, 0.5), (25, 0.75), (30, 0.25)];
        assert!(stage.stage(&queue(7, &points), PLAIN, Delivery::PerPoint));
        assert_eq!(
            drained(&mut stage),
            [(
                7,
                vec![immediate(3, 50.0), immediate(25, 75.0), immediate(30, 25.0)]
            )]
        );
        assert_eq!(stage.ends(), [(7, 25.0)]);
    }

    /// Each per-point immediate event is in the one window that holds its frame.
    ///
    /// Spec: tutti.params.deliver#7
    #[test]
    fn a_per_point_event_is_in_the_one_window_holding_its_frame() {
        let stage = Stage::shared();
        let mut stage = stage.borrow_mut();
        let points = [(3, 0.5), (25, 0.75), (30, 0.25)];
        assert!(stage.stage(&queue(7, &points), PLAIN, Delivery::PerPoint));
        assert_eq!(
            drained_in(&mut stage, window(0, 16)),
            [(7, vec![immediate(3, 50.0)])]
        );
        assert_eq!(
            drained_in(&mut stage, window(16, 16)),
            [(7, vec![immediate(9, 75.0), immediate(14, 25.0)])]
        );
        assert!(drained_in(&mut stage, window(32, 16)).is_empty());
    }

    /// Points at one frame stay in queue order as immediate events.
    ///
    /// Spec: tutti.params.deliver#7
    #[test]
    fn per_point_events_at_one_frame_keep_queue_order() {
        let stage = Stage::shared();
        let mut stage = stage.borrow_mut();
        let points = [(10, 0.25), (10, 0.5), (10, 1.0)];
        assert!(stage.stage(&queue(1, &points), PLAIN, Delivery::PerPoint));
        assert_eq!(
            drained(&mut stage),
            [(
                1,
                vec![
                    immediate(10, 25.0),
                    immediate(10, 50.0),
                    immediate(10, 100.0)
                ]
            )]
        );
    }

    /// A queue too big for the room stages nothing under either delivery.
    #[test]
    fn a_per_point_queue_that_does_not_fit_stages_nothing() {
        let stage = Stage::shared();
        let mut stage = stage.borrow_mut();
        let mut too_many = ParameterQueue::with_capacity(ParamId::new(1), EVENT_ROOM + 1);
        for offset in 0..=EVENT_ROOM as i32 {
            assert!(too_many.add_point(at_frame(offset), unit_value(0.5)));
        }
        assert!(!stage.stage(&too_many, PLAIN, Delivery::PerPoint));
        assert!(drained(&mut stage).is_empty());
        assert!(stage.ends().is_empty());
    }
}
