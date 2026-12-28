//! What a patch keeps, builds, removes and wires.

use crate::TestSample;
use crate::support::session_builder;
use std::error::Error;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::support::{
    Add, AllPorts, Level, SPEAKERS, Salted, TestId, add, add_node, level, level_node, render_value,
    session,
};
use std::sync::mpsc;
use std::time::Duration;
use tutti_param::{Controls, Param};
use tutti_rt_lock::Mutex;
use tutti_session::NoControls;
use tutti_session::tutti_audio_device::TestDevice;
use tutti_session::tutti_buffers::ChannelMap;
use tutti_session::tutti_graph::{
    AudioOutput, Declaration, ErrorReporter, Io, Node, NodeKey, PrepareContext, PrepareError,
    Processor, Samples,
};
use tutti_session::tutti_timeline::{At, StopMode};
use tutti_session::web_time::Instant;
use tutti_session::{
    IntoPatch, Key, Patch, PatchError, Session, Speakers, TransportControls, Uncompared,
    UnknownNode, WorkError, node, wire,
};
use tutti_units::Gain;

#[test]
fn an_empty_session_is_silent() {
    let (_session, mut offline) = session();
    assert_eq!(render_value(&mut offline), 0.0);
}

#[test]
fn a_refused_patch_takes_back_only_its_own_changes() {
    let (session, mut offline) = session();
    let play = |id, value| (level_node(id, value), wire(level(id), Speakers));
    // Nothing is rendered in between: the first of these is on its way, and the second waits in the
    // graph.
    session.patch(play(1, 1.0)).unwrap();
    let second = session.patch(play(2, 2.0)).unwrap();
    let circle = (
        play(3, 4.0),
        add_node(1, 0.0),
        add_node(2, 0.0),
        [wire(add(1), add(2)), wire(add(2), add(1))],
    );
    assert!(session.patch(circle).is_err());
    let mut heard = 0.0;
    for _ in 0..3 {
        heard = render_value(&mut offline);
    }
    assert_eq!(heard, 2.0);
    assert!(second.applied.is_finished());
}

/// The node that was to be built again is the one that goes on.
#[test]
fn a_refused_patch_leaves_a_node_that_it_would_have_built_again() {
    let (session, mut offline) = session();
    session
        .patch((level_node(1, 1.0), wire(level(1), Speakers)))
        .unwrap();
    let level_then = session.controls(level(1)).unwrap().now().level.load();
    let circle = (
        (level_node(1, 2.0), wire(level(1), Speakers)),
        add_node(1, 0.0),
        add_node(2, 0.0),
        [wire(add(1), add(2)), wire(add(2), add(1))],
    );
    assert!(session.patch(circle).is_err());
    assert_eq!(render_value(&mut offline), 1.0);
    let level_now = session.controls(level(1)).unwrap().now().level.load();
    assert_eq!(level_now, level_then);
}

/// Puts out silence, and writes down the number it has in the graph.
struct Numbered(Keys);

type Keys = Arc<Mutex<Vec<Option<NodeKey>>>>;

struct Silence;

impl Node<TestSample> for Numbered {
    fn prepare(
        &mut self,
        context: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        self.0.lock().push(context.key());
        let mut declaration = Declaration::new();
        declaration.audio_output(ChannelMap::MONO);
        Ok((declaration, Box::new(Silence)))
    }
}

impl Processor<TestSample> for Silence {
    fn process(&mut self, _: &mut Io<'_, '_, TestSample>) {}
}

fn numbered_node(id: u32, keys: &Keys, version: u32) -> Patch<u32, TestSample> {
    let key: Key<NoControls> = Key::new(id);
    node(key, (Uncompared(Arc::clone(keys)), version), |settings| {
        (Numbered(Arc::clone(&(settings.0).0)), NoControls)
    })
}

/// The order of sums and of merged events is that of the numbers, so it does not depend on what
/// was patched before.
#[test]
fn a_node_has_the_number_of_its_id_whatever_was_patched_before() {
    let keys = Keys::default();
    let (first, _offline) = session_builder().offline().unwrap();
    first.patch(numbered_node(7, &keys, 0)).unwrap();
    // Built again, with the old one still running.
    first.patch(numbered_node(7, &keys, 1)).unwrap();
    let (second, _offline) = session_builder().offline().unwrap();
    let others = (
        numbered_node(1, &Keys::default(), 0),
        numbered_node(2, &Keys::default(), 0),
    );
    second.patch(others).unwrap();
    second.patch(numbered_node(7, &keys, 0)).unwrap();
    let keys = keys.lock();
    assert!(keys[0].is_some());
    assert_eq!(keys[..], [keys[0]; 3]);
}

/// An id that hashes like any other.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Alike(u32);

impl Hash for Alike {
    fn hash<H: Hasher>(&self, _: &mut H) {}
}

#[test]
fn two_ids_with_one_number_are_refused() {
    let (session, _offline) = session_builder().offline().unwrap();
    let silent = |id| {
        let key: Key<NoControls, Alike> = Key::new(Alike(id));
        node(key, (), |()| (Numbered(Keys::default()), NoControls))
    };
    session.patch(silent(1)).unwrap();
    // One takes the place of the other: they are not there at once.
    session.patch(silent(2)).unwrap();
    let refused = session.patch((silent(2), silent(3))).unwrap_err();
    assert!(matches!(
        refused,
        PatchError::SameNodeKey {
            first: Alike(2),
            second: Alike(3),
        }
    ));
    assert!(
        session
            .controls(Key::<NoControls, _>::new(Alike(2)))
            .is_ok()
    );
}

#[test]
fn wires_carry_sound_through_nodes_and_sum() {
    let (session, mut offline) = session();
    let patch = (
        level_node(1, 2.0),
        level_node(2, 3.0),
        add_node(1, 10.0),
        [wire(level(1), add(1)), wire(level(2), add(1))],
        wire(add(1), Speakers),
    );
    session.patch(patch).unwrap();
    assert_eq!(render_value(&mut offline), 15.0);
}

#[test]
fn a_wire_to_a_parameter_moves_it() {
    let (session, mut offline) = session();
    let patch = (
        level_node(1, 2.0),
        level_node(2, 3.0),
        wire(level(2), level(1).param(|node| &node.level)),
        wire(level(1), Speakers),
    );
    session.patch(patch).unwrap();
    assert_eq!(render_value(&mut offline), 5.0);
}

#[test]
fn a_wire_given_twice_is_one_wire() {
    let (session, mut offline) = session();
    let out = || wire(level(1), Speakers);
    session.patch((level_node(1, 2.0), out(), out())).unwrap();
    assert_eq!(render_value(&mut offline), 2.0);
}

#[test]
fn only_a_node_with_other_settings_is_built_again() {
    let (session, mut offline) = session();
    let builds = Arc::new(AtomicU32::new(0));
    let patch = |settings: &'static str| {
        let settings = (settings, Uncompared(Arc::clone(&builds)));
        let level_node = node(level(1), settings, |(_, builds)| {
            builds.0.fetch_add(1, Ordering::Relaxed);
            Level::new(2.0)
        });
        (level_node, wire(level(1), Speakers))
    };
    session.patch(patch("a")).unwrap();
    session.patch(patch("a")).unwrap();
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    session
        .controls(level(1))
        .unwrap()
        .now()
        .level
        .store(Gain::new(7.0));

    session.patch(patch("b")).unwrap();
    assert_eq!(builds.load(Ordering::Relaxed), 2);
    assert_eq!(
        render_value(&mut offline),
        7.0,
        "the value set by hand stays"
    );
}

#[test]
fn a_first_value_that_follows_the_settings_is_taken_from_them() {
    let (session, mut offline) = session();
    let patch = |value| (level_node(1, value), wire(level(1), Speakers));
    session.patch(patch(2.0)).unwrap();
    let controls = session.controls(level(1)).unwrap();
    controls.now().level.store(Gain::new(7.0));
    controls.now().trim.store(Gain::new(0.5));

    session.patch(patch(3.0)).unwrap();
    assert_eq!(
        render_value(&mut offline),
        3.5,
        "a new level, and the trim as it was"
    );
}

/// The settings do not say which of them it is.
#[test]
fn another_way_to_build_a_node_with_the_same_settings_is_noticed() {
    let (session, mut offline) = session();
    for (is_loud, value) in [(false, 2.0), (true, 9.0), (false, 2.0)] {
        let one = if is_loud {
            node(level(1), (), |()| Level::new(9.0))
        } else {
            node(level(1), (), |()| Level::new(2.0))
        };
        session.patch((one, wire(level(1), Speakers))).unwrap();
        assert_eq!(render_value(&mut offline), value);
    }
}

#[test]
fn a_node_left_out_is_removed() {
    let (session, mut offline) = session();
    let one = |id, value| (level_node(id, value), wire(level(id), Speakers));
    session.patch((one(1, 2.0), one(2, 3.0))).unwrap();
    assert_eq!(render_value(&mut offline), 5.0);

    session.patch(one(2, 3.0)).unwrap();
    assert_eq!(render_value(&mut offline), 3.0);
    let missing = session.controls(level(1)).err();
    assert_eq!(missing, Some(UnknownNode(*level(1).id())));
}

#[test]
fn nodes_with_the_same_id_and_other_controls_are_two_nodes() {
    let (session, _offline) = session();
    session
        .patch((level_node(1, 2.0), add_node(1, 3.0)))
        .unwrap();
    assert_eq!(
        session.controls(level(1)).unwrap().now().level.load().get(),
        2.0
    );
    assert_eq!(
        session.controls(add(1)).unwrap().now().amount.load().get(),
        3.0
    );
}

#[test]
fn the_direction_of_a_wire_can_be_turned_around() {
    let (session, mut offline) = session();
    let chain = |first: u32, last: u32| {
        (
            (level_node(1, 1.0), wire(level(1), add(first))),
            (add_node(1, 10.0), add_node(2, 20.0)),
            wire(add(first), add(last)),
            wire(add(last), Speakers),
        )
    };
    session.patch(chain(1, 2)).unwrap();
    assert_eq!(render_value(&mut offline), 31.0);
    session.patch(chain(2, 1)).unwrap();
    assert_eq!(render_value(&mut offline), 31.0);
}

#[test]
fn parts_can_be_collected_and_left_out() {
    let (session, mut offline) = session();
    let tracks = (1..=3).map(|id| (level_node(id, 1.0), wire(level(id), Speakers)));
    let metronome: Option<Patch<TestId, TestSample>> = None;
    session
        .patch((
            tracks.collect::<Patch<_, TestSample>>(),
            metronome.into_patch(),
        ))
        .unwrap();
    assert_eq!(render_value(&mut offline), 3.0);
}

#[test]
fn ports_in_place_are_counted_first() {
    const MIXED: Key<NoControls, TestId> = Key::new(TestId::Other(9));
    let listen = |output: usize| {
        let (session, mut offline) = session();
        let patch = (
            (level_node(1, 2.0), level_node(2, 3.0)),
            node(MIXED, (), |()| (AllPorts, NoControls)),
            [wire(level(1), MIXED), wire(level(2), MIXED.input(1))],
            wire(MIXED.output(output), Speakers),
        );
        session.patch(patch).unwrap();
        render_value(&mut offline)
    };
    assert_eq!(listen(0), 5.0);
    assert_eq!(listen(1), 30.0);
}

#[test]
fn what_a_patch_calls_may_read_the_session() {
    #[derive(Clone)]
    struct Reads(Session<TestId, TestSample>);

    impl PartialEq for Reads {
        fn eq(&self, _: &Self) -> bool {
            self.0.controls(level(1)).is_ok()
        }
    }

    let (session, mut offline) = session();
    let patch = || {
        let build = |reads: &Reads| {
            let _ = reads.0.controls(level(1));
            let _ = reads.0.values();
            Level::new(2.0)
        };
        (
            node(level(1), Reads(session.clone()), build),
            wire(level(1), Speakers),
        )
    };
    session.patch(patch()).unwrap();
    session.patch(patch()).unwrap();
    assert_eq!(render_value(&mut offline), 2.0);
}

#[test]
fn a_value_set_while_a_patch_is_made_is_kept() {
    let (session, mut offline) = session();
    session
        .patch((
            node(level(1), 'a', |_| Level::new(2.0)),
            wire(level(1), Speakers),
        ))
        .unwrap();
    let handle = session.clone();
    // The second node is built after the first, which has taken over its value by then.
    let sets = |handle: &Uncompared<Session<TestId, TestSample>>| {
        let controls = handle.0.controls(level(1)).unwrap();
        controls.now().level.store(Gain::new(7.0));
        Level::new(0.0)
    };
    session
        .patch((
            node(level(1), 'b', |_| Level::new(2.0)),
            node(level(2), Uncompared(handle), sets),
            wire(level(1), Speakers),
        ))
        .unwrap();
    assert_eq!(render_value(&mut offline), 7.0);
}

/// The controls of the old node would not fit the key.
#[test]
fn an_id_can_change_to_another_kind_of_node() {
    let (session, mut offline) = session();
    let first = Key::new(TestId::Other(1));
    let second = Key::new(TestId::Other(1));
    let one = node(first, (), |()| Level::new(2.0));
    session.patch((one, wire(first, Speakers))).unwrap();
    assert_eq!(render_value(&mut offline), 2.0);

    let other = node(second, (), |()| Add::new(3.0));
    session.patch((other, wire(second, Speakers))).unwrap();
    assert_eq!(render_value(&mut offline), 3.0);
    assert!(session.controls(second).is_ok());
    let missing = session.controls(first).err();
    assert_eq!(missing, Some(UnknownNode(TestId::Other(1))));
}

/// A parameter with the same name in another kind of node is another parameter.
#[test]
fn another_kind_of_node_starts_with_its_own_values() {
    #[derive(Clone, Controls)]
    struct Other {
        level: Param<Gain>,
    }
    let (session, _offline) = session();
    session.patch(level_node(1, 2.0)).unwrap();
    let controls = session.controls(level(1)).unwrap();
    controls.now().level.store(Gain::new(7.0));
    let key: Key<Other, TestId> = Key::new(TestId::Level(1));
    let other = node(key, 2.0, |_| {
        let (node, controls) = Level::new(2.0);
        let level = controls.level;
        (node, Other { level })
    });
    session.patch(other).unwrap();
    assert_eq!(session.controls(key).unwrap().now().level.load().get(), 2.0);
}

#[test]
fn a_kept_node_has_its_number_when_an_equal_id_hashes_another_way() {
    let (session, _offline) = session_builder().offline().unwrap();
    let silent = |name, salt| {
        let key: Key<NoControls, Salted> = Key::new(Salted { name, salt });
        node(key, (), |()| (Numbered(Keys::default()), NoControls))
    };
    session.patch(silent(1, 10)).unwrap();
    session.patch(silent(1, 20)).unwrap();
    // The new node would get the number that the kept one has had from the start.
    let refused = session.patch((silent(1, 20), silent(2, 10))).unwrap_err();
    assert!(
        matches!(
            &refused,
            PatchError::SameNodeKey { first, second } if first.name == 1 && second.name == 2
        ),
        "{refused:?}"
    );
    // And the number that the hash of the kept one now gives is free.
    session.patch((silent(1, 20), silent(2, 20))).unwrap();
}

/// An error that sets a flag when it is dropped.
#[derive(Debug)]
struct FlagOnDrop(Arc<AtomicBool>);

impl fmt::Display for FlagOnDrop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a test error")
    }
}

impl Error for FlagOnDrop {}

impl Drop for FlagOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Reports one error, in the first block it runs in.
struct Reports(Arc<AtomicBool>);

struct ReportsProcessor {
    out: AudioOutput,
    reporter: ErrorReporter,
    error: Option<WorkError>,
}

impl Node<TestSample> for Reports {
    fn prepare(
        &mut self,
        context: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let out = declaration.audio_output(ChannelMap::MONO);
        let processor = ReportsProcessor {
            out,
            reporter: context.error_reporter(),
            error: Some(WorkError::new(FlagOnDrop(self.0.clone()))),
        };
        Ok((declaration, Box::new(processor)))
    }
}

impl Processor<TestSample> for ReportsProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        if let Some(error) = self.error.take() {
            self.reporter.report(error);
        }
        io.audio_output(self.out).plane_mut(0).fill(0.0);
    }
}

/// Offline no thread takes what the nodes report, so a render takes it after its last block.
#[test]
fn what_a_node_reports_in_the_last_block_is_told_by_the_render() {
    const REPORTS: Key<NoControls, TestId> = Key::new(TestId::Other(7));
    let (session, mut offline) = session();
    let mut events = session.events();
    let is_dropped = Arc::new(AtomicBool::new(false));
    session
        .patch((reports_node(REPORTS, &is_dropped), wire(REPORTS, Speakers)))
        .unwrap();
    offline.render(Samples::new(64), |_| {});
    let event = events.try_next();
    assert!(
        matches!(
            &event,
            Some(tutti_session::Event::NodeFailed { id: Some(id), error, .. })
                if *id == TestId::Other(7) && error.to_string() == "a test error"
        ),
        "{event:?}"
    );
    drop((session, offline, events, event));
    assert!(is_dropped.load(Ordering::SeqCst));
}

/// A node that reports an error in its first block, which sets `flag` when it is dropped.
pub(crate) fn reports_node<Id: tutti_session::NodeId>(
    key: Key<NoControls, Id>,
    flag: &Arc<AtomicBool>,
) -> Patch<Id, TestSample> {
    node(key, Uncompared(flag.clone()), |flag| {
        (Reports(flag.0.clone()), NoControls)
    })
}

/// A node whose processor reads and moves the transport when it is dropped, as an app's may.
struct UsesTransport(TransportControls);

struct UsesTransportProcessor {
    transport: TransportControls,
    out: AudioOutput,
}

impl Drop for UsesTransportProcessor {
    fn drop(&mut self) {
        let _ = (self.transport.position(), self.transport.tempo());
        let _ = self.transport.play(At::NextBlock);
        let _ = self.transport.stop(StopMode::Pause, At::NextBlock);
    }
}

impl Node<TestSample> for UsesTransport {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        let mut declaration = Declaration::new();
        let out = declaration.audio_output(SPEAKERS);
        let transport = self.0.clone();
        Ok((
            declaration,
            Box::new(UsesTransportProcessor { transport, out }),
        ))
    }
}

impl Processor<TestSample> for UsesTransportProcessor {
    fn process(&mut self, io: &mut Io<'_, '_, TestSample>) {
        io.audio_output(self.out).plane_mut(0).fill(0.0);
    }
}

fn uses_transport(transport: TransportControls) -> Patch<TestId, TestSample> {
    const KEY: Key<NoControls, TestId> = Key::new(TestId::Other(8));
    node(KEY, Uncompared(transport), |transport| {
        (UsesTransport(transport.0.clone()), NoControls)
    })
}

/// Runs `test` on a thread, and fails if it does not end: a lock that is taken twice waits for
/// ever.
#[track_caller]
fn assert_ends(test: impl FnOnce() + Send + 'static) {
    let (ended, end) = mpsc::channel();
    std::thread::spawn(move || {
        test();
        let _ = ended.send(());
    });
    end.recv_timeout(Duration::from_secs(60))
        .expect("the test ends, and does not panic");
}

/// The graph that had the processor was not taken: the patch that replaces it drops it.
#[test]
fn a_processor_that_uses_the_transport_in_its_drop_can_be_replaced() {
    assert_ends(|| {
        let (session, mut offline) = session();
        offline.render(Samples::new(64), |_| {});
        session.patch(uses_transport(session.transport())).unwrap();
        session.patch(Patch::new()).unwrap();
    });
}

/// The renderer gives the graph that had the processor back, and the next patch drops it, before
/// the driver has had a turn.
#[test]
fn a_processor_that_uses_the_transport_in_its_drop_can_come_back_to_a_patch() {
    assert_ends(|| {
        let speakers = TestDevice::new("speakers").with_channels(ChannelMap::MONO);
        let plugged = speakers.clone();
        let builder = crate::support::session_builder().speakers(ChannelMap::MONO);
        let builder = builder.output_devices(move || vec![plugged.clone()]);
        let (session, mut driver) = builder.build::<TestId>().unwrap();
        for _ in 0..5 {
            driver.poll(Instant::now());
            speakers.render(512);
        }
        session.patch(uses_transport(session.transport())).unwrap();
        for _ in 0..3 {
            speakers.render(512);
            driver.poll(Instant::now());
        }
        session.patch(Patch::new()).unwrap();
        for _ in 0..3 {
            speakers.render(512);
        }
        session.patch(level_node(1, 0.0)).unwrap();
        session.patch(Patch::new()).unwrap();
    });
}

/// The renderer takes graphs while patches replace them, at moments that are left to chance: a
/// graph that was taken while the next one was built is followed, not replaced.
///
/// It runs on a device, whose renderer waits for no lock of the session. The renders are a few
/// hundred microseconds apart, about as long as a graph takes to build, so of the 300 patches many
/// have their graph before them taken while they build.
#[test]
fn patches_while_the_renderer_runs_all_apply() {
    assert_ends(|| {
        let device = TestDevice::new("speakers").with_channels(ChannelMap::MONO);
        let plugged_in = device.clone();
        let builder = session_builder().speakers(ChannelMap::MONO);
        let builder = builder.output_devices(move || [plugged_in.clone()]);
        let (session, mut driver) = builder.build::<TestId>().unwrap();
        let mut now = Instant::now();
        let mut turn = move || {
            driver.poll(now).unwrap();
            now += Duration::from_millis(1);
        };
        for _ in 0..10 {
            turn();
            device.render(512);
        }
        // Silent, and there so that building the graph takes a while.
        for id in 100..400 {
            session.patch(level_node(id, 0.0)).unwrap();
        }
        let is_done = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&is_done);
        let speakers = device.clone();
        let renders = std::thread::spawn(move || {
            let mut pause = 0;
            while !done.load(Ordering::SeqCst) {
                speakers.render(64);
                pause = (pause + 137) % 1_000;
                std::thread::sleep(Duration::from_micros(pause));
            }
        });
        let applied: Vec<_> = (0..300)
            .map(|patch| {
                let value = f64::from(patch % 7 + 1);
                let tone = (
                    level_node(patch % 7, value),
                    wire(level(patch % 7), Speakers),
                );
                session.patch(tone).unwrap().applied
            })
            .collect();
        is_done.store(true, Ordering::SeqCst);
        renders.join().unwrap();
        let mut heard = Vec::new();
        for _ in 0..8 {
            turn();
            heard = device.render(64).expect("the speakers play");
        }
        turn();
        assert_eq!(heard.last(), Some(&(f64::from(299 % 7 + 1) as f32)));
        for applied in applied {
            applied.wait().unwrap();
        }
    });
}
