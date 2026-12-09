//! [`Lifecycle`] against a [`FakePlugin`]: the interpreter's contract without
//! a plugin.
//!
//! Most tests hold the Processor here (a local `Hand`). The lent-Processor
//! paths (a recall that answers `Lent`, a parked plan resumed by
//! `Event::Returned`) run with a threaded one, whose realtime end the test
//! polls itself (`Rig::threaded`).

use super::*;
use crate::Recovery;
use crate::fake::{Call, FakeLoaded, FakePlugin};
use crate::{
    AtomicRequestFlags, HostOp, MaxBlock, PluginError, PluginIo, PluginResult, PluginTail,
    ProcessContext, ProcessOutput, Processor, RenderMode, Request, Samples, Stage, taken,
};
use tutti_buffers::FloatWidth;
use tutti_buffers::InputOutput;
use tutti_units::Normalized;
use tutti_units::ParamId;

/// The test process's main thread: nextest runs each test in its own process,
/// so the claim always succeeds.
fn main() -> MainThreadMarker {
    tutti_fixtures::main_thread()
}

/// What the active controller reads of a parameter's value.
fn active_value(lifecycle: &Lifecycle<FakeLoaded>, id: ParamId) -> Option<f64> {
    let Lifecycle::Active { controller, .. } = lifecycle else {
        return None;
    };
    Control::parameter(Wraps::plugin(controller), main(), id).map(Normalized::get)
}

fn prepare(rate: f64) -> Prepare {
    Prepare::new(SampleRate::of(rate), MaxBlock::of(Samples::new(64)))
        .with_format(FloatWidth::F32)
        .with_mode(RenderMode::Realtime)
}

struct Rig {
    plugin: FakePlugin,
    lifecycle: Lifecycle<FakeLoaded>,
    state: State,
    hand: Hand<<FakeLoaded as Loaded>::Processor>,
    notices: Vec<Notice>,
}

impl Rig {
    fn new() -> Self {
        let (plugin, loaded) = FakePlugin::new();
        Self {
            plugin,
            lifecycle: Lifecycle::new(loaded),
            state: Lifecycle::<FakeLoaded>::initial_state(),
            hand: Hand::local(),
            notices: Vec::new(),
        }
    }

    /// A rig whose Processor goes to a realtime end the test holds.
    fn threaded() -> (
        Self,
        tutti_rt::Rt<<FakeLoaded as Loaded>::Processor, Recall>,
    ) {
        let (hand, rt) = Hand::threaded();
        (
            Self {
                hand,
                ..Self::new()
            },
            rt,
        )
    }

    fn drive(&mut self, event: Event) {
        let state = self.state.clone();
        let notices = &mut self.notices;
        self.state = self
            .lifecycle
            .drive(state, event, &mut self.hand, main(), |n| notices.push(n));
    }

    fn op(&mut self, op: HostOp) {
        self.drive(Event::Op(op));
    }

    /// Delivers what the plugin raised, then the idle pass.
    fn tick(&mut self) {
        let requests: Vec<_> = taken(self.plugin.request_flags()).collect();
        for request in requests {
            self.drive(Event::Request(request));
        }
        self.drive(Event::Tick);
    }

    fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    /// Renders one block of `frames` through the held Processor.
    fn render(&mut self, frames: usize) -> PluginResult<()> {
        let input = vec![0.0f32; frames];
        let mut left = vec![1.0f32; frames];
        let mut right = vec![1.0f32; frames];
        let inputs = [input.as_slice(), input.as_slice()];
        let mut outputs = [left.as_mut_slice(), right.as_mut_slice()];
        let ctx = ProcessContext::new();
        let mut out = ProcessOutput::default();
        let mut io = PluginIo {
            buffer: InputOutput::from_slices(Samples::new(inputs[0].len()), &inputs, &mut outputs)
                .expect("equal lengths"),
            ctx: &ctx,
            out: &mut out,
        };
        self.lifecycle
            .processor()
            .expect("the Processor is held")
            .process(&mut io)
    }
}

fn activations(calls: &[Call]) -> usize {
    calls
        .iter()
        .filter(|c| matches!(c, Call::Activate(..)))
        .count()
}

/// **An activation splits the plugin, reads latency, tail and layout, and
/// leaves the Processor in the seat.** The reads are the Controller's, after
/// `activate` and before anything renders.
#[test]
fn activation_splits_the_plugin_and_reads_its_figures() {
    let mut rig = Rig::new();
    rig.plugin.set_latency(Samples::new(32));
    rig.op(HostOp::Activate(prepare(48_000.0)));

    assert_eq!(rig.state.stage(), Stage::Active);
    assert!(matches!(rig.lifecycle, Lifecycle::Active { .. }));
    assert_eq!(
        rig.plugin.calls(),
        [
            Call::Activate(SampleRate::SR_48K, Samples::new(64)),
            Call::Latency,
            Call::Tail,
            Call::Wiring,
        ]
    );
    rig.render(64).unwrap();
    assert_eq!(rig.plugin.calls().last(), Some(&Call::Process(64)));
}

/// **A block with no output channel reaches the Processor with its frames**: a
/// plugin with no audio output (MIDI-only, an analyzer) sees the block's length,
/// through `process_block` as the graph node calls it.
#[test]
fn a_block_with_no_output_channel_reaches_the_processor_with_its_frames() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    let ctx = ProcessContext::new();
    let mut out = ProcessOutput::default();
    let processor = rig.lifecycle.processor().expect("held");
    crate::process_block::<_, f32>(processor, &[], &mut [], Samples::new(96), &ctx, &mut out)
        .expect("a block with no channels renders");
    assert_eq!(rig.plugin.calls().last(), Some(&Call::Process(96)));
}

/// **`process_block` refuses channels of unequal length with `PluginError::Block`
/// and does not enter the Processor.**
#[test]
fn process_block_refuses_ragged_channels_without_entering_the_processor() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    let ctx = ProcessContext::new();
    let mut out = ProcessOutput::default();
    let (mut left, mut right) = ([0.0f32; 64], [0.0f32; 32]);
    let mut outputs = [&mut left[..], &mut right[..]];
    let processor = rig.lifecycle.processor().expect("held");
    let refused = crate::process_block::<_, f32>(
        processor,
        &[],
        &mut outputs,
        Samples::new(64),
        &ctx,
        &mut out,
    );
    assert!(matches!(refused, Err(PluginError::Block(_))), "{refused:?}");
    assert!(
        !rig.plugin
            .calls()
            .iter()
            .any(|c| matches!(c, Call::Process(_)))
    );
}

/// **A refused activation leaves `Refused` with the plugin intact and no half
/// pair; a later rate revives it.** The host is told once.
#[test]
fn a_refused_rate_leaves_the_plugin_loaded_and_a_later_rate_revives_it() {
    let mut rig = Rig::new();
    rig.plugin.refuse_rate(Some(SampleRate::SR_22K05));
    rig.op(HostOp::Activate(prepare(22_050.0)));

    assert!(matches!(
        rig.state.stage(),
        Stage::Refused { rate } if rate == SampleRate::SR_22K05
    ));
    assert!(matches!(rig.lifecycle, Lifecycle::Refused { .. }));
    assert!(rig.lifecycle.processor().is_none(), "no half pair");
    assert!(rig.lifecycle.driven().is_some(), "the plugin is intact");
    let notices = rig.take_notices();
    assert!(
        matches!(notices.as_slice(), [Notice::Refused { rate, .. }] if *rate == SampleRate::SR_22K05),
        "{notices:?}"
    );

    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert_eq!(rig.state.stage(), Stage::Active);
    rig.render(64).unwrap();
}

/// **A refusal that hands no plugin back poisons, after the host was told.**
#[test]
fn a_lost_plugin_poisons_and_the_refusal_is_still_told() {
    let mut rig = Rig::new();
    rig.plugin.refuse_rate(Some(SampleRate::SR_8K));
    rig.plugin.lose_plugin_on_refusal(true);
    rig.op(HostOp::Activate(prepare(8_000.0)));

    assert!(rig.lifecycle.is_poisoned());
    assert_eq!(rig.state.stage(), Stage::Poisoned);
    assert!(matches!(
        rig.take_notices().as_slice(),
        [Notice::Refused { .. }]
    ));
    assert!(rig.lifecycle.driven().is_none());
    assert!(rig.lifecycle.edit_passes().is_none());
    assert!(rig.lifecycle.writes().is_none());
}

/// **A panic in `activate` poisons the same way.**
#[test]
fn a_panic_in_activate_poisons() {
    let mut rig = Rig::new();
    rig.plugin.panic_in_activate(true);
    rig.op(HostOp::Activate(prepare(48_000.0)));

    assert!(rig.lifecycle.is_poisoned());
    assert_eq!(rig.state.stage(), Stage::Poisoned);
}

/// **A plugin that will not stop stays active with both halves, and the host
/// is told; the next deactivation takes.**
#[test]
fn stuck_restores_both_halves() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.plugin.stick_deactivations(1);
    rig.take_notices();

    rig.op(HostOp::Deactivate);
    assert_eq!(rig.state.stage(), Stage::Active);
    assert!(matches!(
        rig.take_notices().as_slice(),
        [Notice::Stuck { .. }]
    ));
    rig.render(64).unwrap();

    rig.op(HostOp::Deactivate);
    assert_eq!(rig.state.stage(), Stage::Loaded);
    assert!(matches!(rig.lifecycle, Lifecycle::Loaded(_)));
    assert_eq!(
        rig.plugin
            .calls()
            .iter()
            .filter(|c| **c == Call::Deactivate)
            .count(),
        1
    );
}

/// **A reconfigure deactivates then activates once, and re-reads.**
#[test]
fn a_reconfigure_is_one_deactivate_and_one_activate() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.plugin.clear_calls();

    rig.op(HostOp::Reconfigure(prepare(96_000.0)));
    assert_eq!(rig.state.stage(), Stage::Active);
    let calls = rig.plugin.calls();
    assert_eq!(
        calls,
        [
            Call::Deactivate,
            Call::Activate(SampleRate::SR_96K, Samples::new(64)),
            Call::Latency,
            Call::Tail,
            Call::Wiring,
        ]
    );
    rig.render(64).unwrap();
}

/// **A latency the plugin announces restarts it once and reaches the host as a
/// notice; the restart's own re-read is not a second restart.**
#[test]
fn a_latency_change_restarts_once_and_is_announced() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.take_notices();

    rig.plugin.set_latency(Samples::new(128));
    Request::LatencyChanged.raise(rig.plugin.request_flags());
    rig.tick();

    assert_eq!(activations(&rig.plugin.calls()), 2);
    let notices = rig.take_notices();
    assert!(
        matches!(notices.as_slice(), [Notice::LatencyChanged(s)] if s.get() == 128),
        "{notices:?}"
    );
    rig.tick();
    assert_eq!(activations(&rig.plugin.calls()), 2, "nothing left to do");
}

/// **A tail that changes is re-read in place, without a restart.**
#[test]
fn a_tail_change_is_read_in_place() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.take_notices();

    rig.plugin.set_tail(Samples::new(500));
    Request::TailChanged.raise(rig.plugin.request_flags());
    rig.tick();

    assert_eq!(activations(&rig.plugin.calls()), 1);
    assert!(matches!(
        rig.take_notices().as_slice(),
        [Notice::TailChanged(PluginTail::Finite(s))] if s.get() == 500
    ));
}

/// **A failed rebuild leaves `Refused`, tells the host once, and the next
/// activation rebuilds before it activates.**
#[test]
fn a_failed_rebuild_is_refused_and_the_next_activation_rebuilds_first() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.take_notices();
    rig.plugin.fail_rebuild(true);
    Request::Reload.raise(rig.plugin.request_flags());
    rig.tick();

    assert!(matches!(rig.state.stage(), Stage::Refused { .. }));
    assert!(matches!(
        rig.take_notices().as_slice(),
        [Notice::Refused { .. }]
    ));
    assert!(matches!(
        rig.lifecycle,
        Lifecycle::Refused { rate: None, .. }
    ));

    // Refused again, the plugin stays `Refused` with no rate.
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(matches!(
        rig.lifecycle,
        Lifecycle::Refused { rate: None, .. }
    ));

    rig.plugin.fail_rebuild(false);
    rig.plugin.clear_calls();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    let calls = rig.plugin.calls();
    assert_eq!(calls[0], Call::Rebuild, "{calls:?}");
    assert!(matches!(calls[1], Call::Activate(..)));
    assert_eq!(rig.state.stage(), Stage::Active);
}

/// **A parameter set on an active plugin reaches the Processor once, at the
/// head of its next block, in order; on a loaded plugin it is applied now.**
#[test]
fn a_parameter_set_reaches_the_processor_at_the_next_block() {
    let mut rig = Rig::new();
    let (a, b) = (ParamId::new(3), ParamId::new(9));
    rig.plugin.declare(&[(a, false), (b, false)]);
    rig.lifecycle
        .writes()
        .unwrap()
        .set_parameter(main(), a, Normalized::of(0.5))
        .expect("a declared, writable parameter");
    assert_eq!(rig.plugin.calls(), [Call::SetParameter(a)]);
    rig.plugin.clear_calls();

    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert_eq!(
        active_value(&rig.lifecycle, a),
        Some(0.5),
        "values survive the split"
    );
    rig.plugin.clear_calls();
    rig.lifecycle
        .writes()
        .expect("the plugin is there")
        .set_parameter(main(), a, Normalized::of(0.25))
        .expect("a declared, writable parameter");
    rig.lifecycle
        .writes()
        .expect("the plugin is there")
        .set_parameter(main(), b, Normalized::of(0.75))
        .expect("a declared, writable parameter");
    rig.render(64).unwrap();
    rig.render(64).unwrap();
    assert_eq!(
        rig.plugin.calls(),
        [
            Call::SetParameter(a),
            Call::SetParameter(b),
            Call::Edit(a, Normalized::of(0.25)),
            Call::Edit(b, Normalized::of(0.75)),
            Call::Process(64),
            Call::Process(64),
        ]
    );
}

/// **After `Died` no effect reaches the plugin.**
///
/// The property is the core's (`Poisoned` absorbs every later event, tested
/// with `step`); this pins that `drive` then applies nothing.
#[test]
fn nothing_runs_after_died() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.drive(Event::Died);
    assert_eq!(rig.state.stage(), Stage::Poisoned);
    rig.op(HostOp::Reconfigure(prepare(44_100.0)));
    assert_eq!(rig.state.stage(), Stage::Poisoned);
    assert_eq!(
        activations(&rig.plugin.calls()),
        1,
        "nothing runs after Died"
    );
}

/// **A plugin lost while its refusal is rolled back is told once, by the
/// refusal.**
#[test]
fn a_plugin_lost_in_a_refused_reconfigure_is_told_by_the_refusal_alone() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.take_notices();
    rig.plugin.refuse_rate(Some(SampleRate::SR_22K05));
    rig.plugin.lose_plugin_on_refusal(true);
    rig.op(HostOp::Reconfigure(prepare(22_050.0)));

    assert!(rig.lifecycle.is_poisoned());
    let notices = rig.take_notices();
    assert!(
        matches!(
            notices.as_slice(),
            [Notice::Refused {
                recovery: Recovery::Inactive,
                ..
            }]
        ),
        "{notices:?}"
    );
}

/// **A block through the Processor, and the edit drain at its head, neither
/// allocate nor lock.**
#[test]
fn the_processor_renders_without_allocating() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    let frames = 64;
    let input = vec![0.0f32; frames];
    let mut left = vec![0.0f32; frames];
    let mut right = vec![0.0f32; frames];
    let inputs = [input.as_slice(), input.as_slice()];
    let ctx = ProcessContext::new();
    let mut out = ProcessOutput::default();
    let processor = rig.lifecycle.processor().expect("held");
    let mut outputs = [left.as_mut_slice(), right.as_mut_slice()];
    let mut io = PluginIo {
        buffer: InputOutput::from_slices(Samples::new(inputs[0].len()), &inputs, &mut outputs)
            .expect("equal lengths"),
        ctx: &ctx,
        out: &mut out,
    };
    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..100 {
            processor.process(&mut io).unwrap();
        }
        processor.stop();
    });
    assert_eq!(
        rig.plugin
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::Process(_)))
            .count(),
        100
    );
}

/// **Requests raised on another thread, while the main thread takes, arrive
/// once each.**
#[test]
fn requests_raised_while_taking_arrive_once() {
    let flags = std::sync::Arc::new(AtomicRequestFlags::new());
    let raiser = {
        let flags = flags.clone();
        std::thread::spawn(move || {
            Request::Restart.raise(&flags);
            Request::TailChanged.raise(&flags);
        })
    };
    let mut got = Vec::new();
    while got.len() < 2 {
        got.extend(taken(&flags));
        std::thread::yield_now();
    }
    raiser.join().unwrap();
    got.extend(taken(&flags));
    got.sort_by_key(|r| format!("{r:?}"));
    assert_eq!(got, [Request::Restart, Request::TailChanged]);
}

/// **A panic in `deactivate` poisons and the death is stepped.**
#[test]
fn a_panic_in_deactivate_poisons() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.plugin.panic_in_deactivate(true);
    rig.op(HostOp::Deactivate);
    assert!(rig.lifecycle.is_poisoned());
    assert_eq!(rig.state.stage(), Stage::Poisoned);
}

/// **A panic in `rebuild` poisons.**
#[test]
fn a_panic_in_rebuild_poisons() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.plugin.panic_in_rebuild(true);
    Request::Reload.raise(rig.plugin.request_flags());
    rig.tick();
    assert!(rig.lifecycle.is_poisoned());
    assert_eq!(rig.state.stage(), Stage::Poisoned);
}

/// **A panic out of a read poisons, tells the host the plugin is lost, and the
/// `State` is not lost with the unwind.** `drive` takes the state by value, so
/// a panic that escaped would drop it; without the notice the lifecycle poisons
/// silently and the host keeps a plugin that renders nothing.
#[test]
fn a_panic_in_a_read_poisons_without_losing_the_state() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.take_notices();
    rig.plugin.panic_in_latency(true);
    rig.plugin.set_latency(Samples::new(8));
    Request::LatencyChanged.raise(rig.plugin.request_flags());
    rig.tick();
    assert!(rig.lifecycle.is_poisoned());
    assert_eq!(rig.state.stage(), Stage::Poisoned);
    let notices = rig.take_notices();
    assert!(
        notices.iter().any(|n| matches!(n, Notice::Lost { .. })),
        "{notices:?}"
    );
}

/// **A panic inside `guarded` poisons the lifecycle and answers `None`; a call
/// that returns leaves it as it was.**
#[test]
fn a_panic_inside_guarded_poisons_the_lifecycle() {
    let mut rig = Rig::new();
    assert_eq!(rig.lifecycle.guarded(|_| 7), Some(7));
    assert!(!rig.lifecycle.is_poisoned());

    let panicked: Option<()> = rig.lifecycle.guarded(|_| panic!("the plugin panicked"));
    assert!(panicked.is_none());
    assert!(rig.lifecycle.is_poisoned());
}

/// **A deactivation that is stuck, then a reconfigure, ends active at the new
/// rate once the plugin lets go.**
#[test]
fn stuck_then_reconfigure_settles_at_the_new_rate() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.plugin.stick_deactivations(1);
    rig.op(HostOp::Reconfigure(prepare(96_000.0)));
    assert_eq!(rig.state.stage(), Stage::Active);
    assert_eq!(
        rig.state.applied().map(|p| p.rate()),
        Some(SampleRate::SR_48K)
    );
    rig.op(HostOp::Reconfigure(prepare(96_000.0)));
    assert_eq!(rig.state.stage(), Stage::Active);
    assert_eq!(
        rig.state.applied().map(|p| p.rate()),
        Some(SampleRate::SR_96K)
    );
    rig.render(64).unwrap();
}

/// **Writes to one parameter before a block arrive as its latest value, once;
/// a block with nothing new sends nothing.**
#[test]
fn writes_before_a_block_arrive_as_the_latest_value_per_parameter() {
    let mut rig = Rig::new();
    let (a, b) = (ParamId::new(1), ParamId::new(2));
    rig.plugin.declare(&[(a, false), (b, false)]);
    rig.op(HostOp::Activate(prepare(48_000.0)));
    for (id, value) in [(a, 0.1), (b, 0.2), (b, 0.9)] {
        rig.lifecycle
            .writes()
            .expect("the plugin is there")
            .set_parameter(main(), id, Normalized::of(value))
            .expect("a declared, writable parameter");
    }
    rig.plugin.clear_calls();
    rig.render(64).unwrap();
    assert_eq!(
        rig.plugin.calls(),
        [
            Call::Edit(a, Normalized::of(0.1)),
            Call::Edit(b, Normalized::of(0.9)),
            Call::Process(64)
        ]
    );
    assert_eq!(active_value(&rig.lifecycle, b), Some(0.9));
    rig.tick();
    rig.plugin.clear_calls();
    rig.render(64).unwrap();
    assert_eq!(
        rig.plugin.calls(),
        [Call::Process(64)],
        "nothing left to send"
    );
}

/// **A VST3 mapping change reaches the plugin as one rebuild and is told to
/// the host once, and a note-expression change is one notice.**
#[test]
fn a_mapping_change_rebuilds_the_mapping_once() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.take_notices();
    rig.plugin.clear_calls();
    Request::MidiCcAssignmentChanged.raise(rig.plugin.request_flags());
    Request::NoteExpressionChanged.raise(rig.plugin.request_flags());
    rig.tick();
    rig.tick();
    assert_eq!(rig.plugin.calls(), [Call::RebuildMidiMapping]);
    assert!(matches!(
        rig.take_notices().as_slice(),
        [Notice::MidiMapChanged, Notice::NoteExpressionChanged]
    ));
}

/// **A panic in a transition is told once, by `Refused`.**
#[test]
fn a_panic_in_a_transition_is_not_told_twice() {
    let mut rig = Rig::new();
    rig.plugin.panic_in_activate(true);
    rig.op(HostOp::Activate(prepare(48_000.0)));
    let notices = rig.take_notices();
    assert!(rig.lifecycle.is_poisoned());
    assert!(notices.iter().any(|n| matches!(n, Notice::Refused { .. })));
    assert!(!notices.iter().any(|n| matches!(n, Notice::Lost { .. })));
}

/// A new realtime end, named as the Processor's way.
fn install(rig: &mut Rig) -> tutti_rt::Rt<<FakeLoaded as Loaded>::Processor, Recall> {
    let (successor, rt) = Successor::new();
    rig.hand.install(successor);
    rt
}

/// The realtime end's poll between blocks, with `stop` as its last step.
fn poll(rt: &mut tutti_rt::Rt<<FakeLoaded as Loaded>::Processor, Recall>) -> bool {
    rt.poll(Processor::stop).is_some()
}

/// **With a threaded hand an activation lends the Processor, and a rate change
/// recalls it, parks, and resumes when the realtime thread returns it.** The
/// realtime end stops it before it hands it back; the next tick collects it,
/// rejoins, activates at the new rate and lends again.
#[test]
fn a_rate_change_recalls_the_lent_processor_and_lends_the_new_one() {
    let (mut rig, mut rt) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(rig.lifecycle.processor().is_none(), "lent at activation");
    assert!(poll(&mut rt), "the realtime end takes it");

    rig.op(HostOp::Reconfigure(prepare(44_100.0)));
    assert!(rig.state.is_parked(), "waits for the Processor");
    assert!(!rig.plugin.calls().contains(&Call::Deactivate));

    assert!(!poll(&mut rt), "returned");
    assert_eq!(rig.plugin.calls().last(), Some(&Call::Stop));
    rig.tick();
    assert!(!rig.state.is_parked());
    let calls = rig.plugin.calls();
    assert!(calls.contains(&Call::Deactivate));
    assert!(calls.contains(&Call::Activate(SampleRate::SR_44K1, Samples::new(64))));
    assert_eq!(activations(&calls), 2);
    assert!(poll(&mut rt), "the new Processor reaches the realtime end");
}

/// **The realtime end reads why the Processor is away: a plugin's own request
/// is a restart, a rate change is not, and the lend that gives it back clears
/// the reason.**
///
/// Spec: tutti.life.restart#2
#[test]
fn the_realtime_end_reads_why_the_processor_is_away() {
    let (mut rig, mut rt) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(poll(&mut rt), "the realtime end takes it");
    assert_eq!(rt.away(), None);

    rig.op(HostOp::Reconfigure(prepare(44_100.0)));
    assert!(!poll(&mut rt), "returned");
    assert_eq!(rt.away(), Some(Recall::Rate), "a rate change is no restart");
    rig.tick();
    assert_eq!(rt.away(), None, "lent at the new rate");
    assert!(poll(&mut rt));

    rig.plugin.set_latency(Samples::new(128));
    Request::LatencyChanged.raise(rig.plugin.request_flags());
    for request in taken(rig.plugin.request_flags()).collect::<Vec<_>>() {
        rig.drive(Event::Request(request));
    }
    rig.drive(Event::Tick);
    assert!(rig.state.is_parked());
    assert!(!poll(&mut rt), "returned");
    assert_eq!(rt.away(), Some(Recall::Restart), "the plugin's own request");
    rig.tick();
    assert_eq!(rt.away(), None, "lent again");
    assert!(poll(&mut rt));
}

/// **The reason follows the plan wherever the Processor is**: a restart turned
/// into a rate change is read as one by the realtime end before it polls, after
/// it returned the Processor, and a reason told after the lend changes nothing.
/// A local hand has no realtime end to tell and keeps its Processor.
///
/// Spec: tutti.life.restart#1, tutti.life.counter#1
#[test]
fn a_restart_turned_into_a_rate_change_is_read_as_one_wherever_the_processor_is() {
    let latency_restart = |rig: &mut Rig| {
        rig.plugin.set_latency(Samples::new(128));
        Request::LatencyChanged.raise(rig.plugin.request_flags());
        for request in taken(rig.plugin.request_flags()).collect::<Vec<_>>() {
            rig.drive(Event::Request(request));
        }
        rig.drive(Event::Tick);
    };
    for returned_first in [false, true] {
        let (mut rig, mut rt) = Rig::threaded();
        rig.op(HostOp::Activate(prepare(48_000.0)));
        assert!(poll(&mut rt));
        latency_restart(&mut rig);
        assert!(rig.state.is_parked());
        if returned_first {
            assert!(!poll(&mut rt), "returned");
            assert_eq!(rt.away(), Some(Recall::Restart), "the restart's");
        }
        rig.op(HostOp::Reconfigure(prepare(44_100.0)));
        assert!(!poll(&mut rt), "returned");
        assert_eq!(
            rt.away(),
            Some(Recall::Rate),
            "a rate change, returned first: {returned_first}"
        );
        rig.tick();
        assert_eq!(rt.away(), None, "lent again");
        rig.hand.relabel(Recall::Restart);
        assert_eq!(
            rt.away(),
            None,
            "a reason after the lend marks nothing away"
        );
        assert!(poll(&mut rt));
    }

    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    let reply = rig
        .lifecycle
        .apply(Effect::Reason(Recall::Restart), &mut rig.hand, main());
    assert!(matches!(reply, Reply::Done));
    assert!(
        rig.lifecycle.processor().is_some(),
        "a local hand keeps its Processor"
    );
}

/// **An offer the realtime end never took, whose end is gone, is withdrawn on a
/// tick**: the Processor is held again, and the plugin is not lost.
#[test]
fn an_offer_a_gone_end_never_took_is_withdrawn() {
    let (mut rig, rt) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(rig.lifecycle.processor().is_none(), "lent at activation");
    drop(rt);
    rig.tick();
    assert!(rig.lifecycle.processor().is_some(), "withdrawn");
    assert!(!rig.lifecycle.is_poisoned());
    assert!(
        !rig.take_notices()
            .iter()
            .any(|n| matches!(n, Notice::Lost { .. }))
    );
}

/// **A restart that loses the plugin leaves its reason standing**: no
/// Processor is lent again, so the realtime end keeps reading a restart.
#[test]
fn a_restart_that_poisons_leaves_the_processor_away_for_a_restart() {
    let (mut rig, mut rt) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(poll(&mut rt));
    rig.plugin.panic_in_deactivate(true);
    Request::Restart.raise(rig.plugin.request_flags());
    for request in taken(rig.plugin.request_flags()).collect::<Vec<_>>() {
        rig.drive(Event::Request(request));
    }
    rig.drive(Event::Tick);
    assert!(!poll(&mut rt), "returned");
    rig.tick();
    assert!(rig.lifecycle.is_poisoned());
    assert_eq!(rt.away(), Some(Recall::Restart));
}

/// **A recall before the realtime thread took the Processor withdraws it at
/// once:** the plan runs in the same drive, with no tick and no stop.
#[test]
fn a_recall_before_the_realtime_thread_took_it_is_immediate() {
    let (mut rig, mut rt) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    rig.op(HostOp::Reconfigure(prepare(44_100.0)));
    assert!(!rig.state.is_parked());
    let calls = rig.plugin.calls();
    assert_eq!(activations(&calls), 2);
    assert!(
        !calls.contains(&Call::Stop),
        "it never reached the realtime end"
    );
    assert!(poll(&mut rt), "the new one is lent");
}

/// **A lend the handoff refuses keeps the Processor here and is offered again
/// on a tick.** A recall raised with nothing lent refuses the next lend until
/// the realtime end clears it.
#[test]
fn a_refused_lend_is_offered_again_on_a_tick() {
    let (mut rig, mut rt) = Rig::threaded();
    // A stale recall: nothing is lent, so the realtime end clears it at its
    // next poll, and until then a lend is refused.
    assert!(
        rig.hand
            .end
            .as_mut()
            .unwrap()
            .recall(Recall::Rate)
            .is_none()
    );
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(rig.lifecycle.processor().is_some(), "refused, kept here");
    assert!(!poll(&mut rt), "nothing lent; the stale recall is cleared");
    rig.tick();
    assert!(rig.lifecycle.processor().is_none(), "offered again");
    assert!(poll(&mut rt));
}

/// **A restart of a Processor already held here tells the realtime end the restart's
/// reason**, in place of a stale one a refused lend left: it never reads a missing or an
/// earlier reason while the plugin restarts.
///
/// Spec: tutti.life.restart#2, tutti.life.counter#1
#[test]
fn a_restart_of_a_held_processor_overwrites_a_stale_reason() {
    let (mut rig, mut rt) = Rig::threaded();
    assert!(
        rig.hand
            .end
            .as_mut()
            .unwrap()
            .recall(Recall::Rate)
            .is_none()
    );
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(rig.lifecycle.processor().is_some(), "refused, kept here");
    assert_eq!(rt.away(), Some(Recall::Rate), "the stale reason");

    rig.plugin.set_latency(Samples::new(128));
    Request::LatencyChanged.raise(rig.plugin.request_flags());
    rig.tick();
    assert_eq!(rt.away(), Some(Recall::Restart), "the restart's reason");
    assert!(!poll(&mut rt), "nothing lent; the recall is cleared");
    rig.tick();
    assert_eq!(rt.away(), None, "lent after the restart");
    assert!(poll(&mut rt));
}

/// **An `install` moves the Processor to the new realtime end at the restart
/// that follows, and leaves the old end empty.** The old end stops and returns
/// it at its poll, the tick restarts the plugin, and the new Processor is lent
/// to the end `install` named: the old end holds none, so dropping it frees
/// nothing.
#[test]
fn an_install_lends_the_restarted_processor_to_the_new_end() {
    let (mut rig, mut old) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(poll(&mut old), "the old end holds the Processor");

    let mut new = install(&mut rig);
    assert!(rig.hand.pending());
    rig.op(HostOp::Reconfigure(prepare(44_100.0)));
    assert!(rig.state.is_parked(), "waits for the old end to return it");
    assert!(rig.hand.pending(), "the Processor has not moved yet");
    assert!(!poll(&mut new), "nothing is lent to the new end yet");

    assert!(!poll(&mut old), "the old end hands it back");
    assert_eq!(rig.plugin.calls().last(), Some(&Call::Stop));
    rig.tick();
    assert!(!rig.hand.pending(), "lent through the new end");
    assert!(old.held().is_none(), "the old end holds none");
    assert!(!poll(&mut old), "and is lent none");
    assert!(poll(&mut new), "the restarted Processor is in the new end");
    assert_eq!(activations(&rig.plugin.calls()), 2);
}

/// **A second `install` before the Processor moves replaces the first:** the
/// end the first call returned is never lent to, and the Processor goes to the
/// second.
#[test]
fn a_second_install_replaces_the_first() {
    let (mut rig, mut old) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(poll(&mut old));
    let mut first = install(&mut rig);
    let mut second = install(&mut rig);
    rig.op(HostOp::Reconfigure(prepare(44_100.0)));
    assert!(!poll(&mut old));
    rig.tick();
    rig.tick();
    assert!(!poll(&mut first), "the replaced end is never lent to");
    assert!(first.held().is_none());
    assert!(poll(&mut second), "the Processor went to the last end");
}

/// **A Processor held on the main thread moves at the next lend:** a local
/// hand, whose Processor stays in the seat, becomes a threaded one when
/// `install` is called, and the next tick lends to the end it returned.
#[test]
fn an_install_of_a_held_processor_lends_to_the_new_end_on_the_next_tick() {
    let mut rig = Rig::new();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(rig.lifecycle.processor().is_some(), "held: a local hand");
    let mut new = install(&mut rig);
    rig.tick();
    assert!(!rig.hand.pending());
    assert!(rig.lifecycle.processor().is_none(), "lent");
    assert!(poll(&mut new));
}

/// **A relend moves the Processor with no deactivation and no activation:**
/// the plugin keeps running, the old end returns the Processor at its poll and
/// the same Processor is lent to the new end.
#[test]
fn a_relend_moves_the_processor_without_restarting_the_plugin() {
    let (mut rig, mut old) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(poll(&mut old));
    let mut new = install(&mut rig);
    rig.op(HostOp::Relend);
    assert!(rig.state.is_parked(), "waits for the old end to return it");
    assert!(!poll(&mut old), "the old end hands it back");
    rig.tick();
    assert!(!rig.hand.pending());
    assert!(poll(&mut new), "lent to the new end");
    assert!(old.held().is_none());
    let calls = rig.plugin.calls();
    assert_eq!(activations(&calls), 1, "no second activation");
    assert!(!calls.contains(&Call::Deactivate), "no deactivation");
}

/// **A realtime end dropped while it holds the Processor hands it back as it
/// was, and the main thread stops it and lends it to the successor.** The old
/// end never ran `stop` (a drop only hands back); the tick that collects the
/// Processor does, and the relend completes with no further action.
#[test]
fn a_dropped_end_hands_the_processor_back_and_the_tick_stops_and_relends_it() {
    let (mut rig, mut old) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(poll(&mut old));
    let mut new = install(&mut rig);
    rig.op(HostOp::Relend);
    drop(old);
    assert!(
        !rig.plugin.calls().contains(&Call::Stop),
        "the drop stops nothing"
    );
    rig.tick();
    assert_eq!(
        rig.plugin
            .calls()
            .iter()
            .filter(|c| **c == Call::Stop)
            .count(),
        1,
        "the main thread stopped it once"
    );
    assert!(poll(&mut new), "lent to the successor");
    assert!(rig.take_notices().is_empty(), "nothing is reported");
}

/// **A realtime end that is gone without the Processor leaves the plugin
/// lost, once.** The end took the Processor and destroyed it
/// ([`take_held`](tutti_rt::Rt::take_held)); nothing will come home, so the
/// tick reports the loss rather than waiting.
#[test]
fn an_end_gone_without_the_processor_is_a_lost_plugin() {
    let (mut rig, mut rt) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(poll(&mut rt));
    drop(rt.take_held());
    drop(rt);
    rig.tick();
    assert!(rig.lifecycle.is_poisoned());
    let lost = rig
        .take_notices()
        .into_iter()
        .filter(|n| matches!(n, Notice::Lost { .. }))
        .count();
    assert_eq!(lost, 1, "reported once");
}

/// **A relend of a plugin that is not active does nothing:** nothing is
/// recalled, parked or lent, and the successor stays pending.
#[test]
fn a_relend_of_a_plugin_that_is_not_active_does_nothing() {
    let mut rig = Rig::new();
    let _new = install(&mut rig);
    rig.op(HostOp::Relend);
    assert!(!rig.state.is_parked());
    assert!(rig.plugin.calls().is_empty());
    assert!(rig.hand.pending(), "the successor stays pending");
}

/// **A relend raised while an activation is in flight does not displace
/// it:** the activation lends at its end, to the successor.
#[test]
fn a_relend_during_an_activation_is_left_to_the_activation() {
    let (mut rig, mut old) = Rig::threaded();
    rig.op(HostOp::Activate(prepare(48_000.0)));
    assert!(poll(&mut old));
    let mut new = install(&mut rig);
    rig.op(HostOp::Reconfigure(prepare(44_100.0)));
    rig.op(HostOp::Relend);
    assert!(!poll(&mut old));
    rig.tick();
    assert!(poll(&mut new), "the reconfigure's lend went to the new end");
    assert_eq!(activations(&rig.plugin.calls()), 2);
}

/// **A plugin its shell activated itself is in the state a driven activation
/// leaves, with its Processor lent.** `adopt` steps the pure core with the
/// replies an activation gets, so the stage, the `Prepare`, the latency, the
/// tail and the layout are what `drive` records, and the Processor is on the
/// realtime thread's end, not in the seat.
#[test]
fn an_adopted_plugin_is_in_the_state_a_driven_activation_leaves() {
    let mut driven = Rig::new();
    driven.plugin.set_latency(Samples::new(32));
    driven.op(HostOp::Activate(prepare(48_000.0)));

    let (plugin, loaded) = FakePlugin::new();
    plugin.set_latency(Samples::new(32));
    let wiring = Driven::wiring(&loaded, main());
    let Ok(activation) = loaded.activate(main(), prepare(48_000.0)) else {
        panic!("the fake activates");
    };
    let (mut hand, mut rt) = Hand::threaded();
    let (lifecycle, state) =
        Lifecycle::<FakeLoaded>::adopt(activation, prepare(48_000.0), &wiring, &mut hand);

    assert_eq!(state.stage(), driven.state.stage());
    assert_eq!(state.applied(), driven.state.applied());
    assert_eq!(state.latency(), Some(Samples::new(32)));
    assert_eq!(state.latency(), driven.state.latency());
    assert_eq!(state.tail(), driven.state.tail());
    assert!(state.tail().is_some());
    assert_eq!(state.layout(), driven.state.layout());
    assert!(state.layout().is_some());
    assert!(state.is_quiet(), "no plan is left under way");
    assert!(matches!(
        lifecycle,
        Lifecycle::Active {
            seat: Seat::Lent,
            ..
        }
    ));
    assert!(
        rt.poll(Processor::stop).is_some(),
        "lent to the realtime end"
    );
}

/// **A render mode told to a plugin that has none is refused**, as a served
/// plugin's server refuses it: the plugin did not take the mode, so the applied
/// `Prepare` and the wanted one stand as they were, the host is told which mode
/// was refused, and the plugin keeps rendering. (The reconcile never asks a
/// plugin whose support is `Unsupported`; this is the answer when the control's
/// support and its answer disagree.)
#[test]
fn a_mode_told_to_a_plugin_with_no_mode_is_refused_and_the_state_stands() {
    let mut rig = Rig::new();
    let prepared = prepare(48_000.0);
    rig.op(HostOp::Activate(prepared));
    rig.take_notices();
    rig.op(HostOp::SetMode(RenderMode::Offline));
    assert_eq!(
        rig.state.applied(),
        Some(prepared),
        "the applied mode stands"
    );
    assert_eq!(rig.state.wanted(), Some(prepared), "the want is given up");
    assert!(
        matches!(
            rig.take_notices().as_slice(),
            [Notice::ModeRefused {
                mode: RenderMode::Offline
            }]
        ),
        "the host is told the mode was not taken"
    );
    assert!(rig.state.renders());
}
