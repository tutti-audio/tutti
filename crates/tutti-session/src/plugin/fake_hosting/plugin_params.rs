//! A hosted plugin's parameters through the session's views:
//! `Plugin::params`, `PluginParam`, `PluginParam::unit` and the host gesture over a parameter, over a
//! [`FakePlugin`] that declares its parameters (no `plugin-server`), loaded in
//! process and hosted at a node over `host`. A host write reaches the plugin
//! in a block of the node it shares the plugin with, which a test renders to
//! see what the plugin took.

use super::{host, load_fake_node};
use crate::Target;
use std::sync::Arc;

use crate::{
    AnyPlugin, Key, PluginChange, PluginEvent, PluginParamRefusal, Session, SessionEvent,
    SetRefusal, UnitError, ValueError, ValueErrorKind,
};
use tutti_buffers::ChannelLayout;
use tutti_graph_node::{ForkByClone, Node, NodeKey};
use tutti_node_contract::Direct;
use tutti_nodes::testing::Const;
use tutti_plugin_host::{PluginControls, PluginHandle, RefreshSink};
use tutti_plugin_types::fake::{Call, FakeLoaded, FakePlugin};
use tutti_plugin_types::{
    LinearRange, ParamFlags, ParamUnit, ParameterInfo, PlainMap, PluginRefresh, PluginTail,
};
use tutti_rt::Mutex;
use tutti_units::Normalized;
use tutti_units::ParamId;
use tutti_units::{Db, Hz, SampleRate, Samples, Seconds, Semitones};

const CUTOFF: ParamId = ParamId::new(1);
const LEVEL: ParamId = ParamId::new(2);
const MODE: ParamId = ParamId::new(3);
const LOCKED: ParamId = ParamId::new(4);
const TRANSPOSE: ParamId = ParamId::new(5);
const OPAQUE: ParamId = ParamId::new(6);

/// `cutoff` as the fake declares it: hertz over `20..=20000`, on a line.
fn cutoff_info() -> ParameterInfo {
    ParameterInfo::new(CUTOFF, "Cutoff")
        .with_plain_range(20.0, 20_000.0, 1_000.0)
        .with_plain_map(PlainMap::Linear(LinearRange::new(20.0, 20_000.0)))
        .with_measures(Some(ParamUnit::Hertz))
        .with_short_name("Cut")
        .with_group("Voices/Filter")
}

/// What a plugin declares: `cutoff` in hertz over `20..=20000`, `level` in
/// decibels over `-60..=12`, `mode` with no unit, a read-only `locked`,
/// `transpose` in whole semitones over `-12..=12`, and `opaque`, which declares
/// seconds but no map (the plugin defines it, as a VST3 parameter does).
fn declared() -> Vec<ParameterInfo> {
    vec![
        cutoff_info(),
        ParameterInfo::new(LEVEL, "Level")
            .with_plain_range(-60.0, 12.0, 0.0)
            .with_plain_map(PlainMap::Linear(LinearRange::new(-60.0, 12.0)))
            .with_measures(Some(ParamUnit::Decibels)),
        ParameterInfo::new(MODE, "Mode").with_normalized_default(0.0),
        ParameterInfo::new(TRANSPOSE, "Transpose")
            .with_plain_range(-12.0, 12.0, 0.0)
            .with_plain_map(PlainMap::Stepped(LinearRange::new(-12.0, 12.0)))
            .with_measures(Some(ParamUnit::Semitones)),
        ParameterInfo::new(OPAQUE, "Opaque")
            .with_plain_range(0.0, 10.0, 5.0)
            .with_measures(Some(ParamUnit::Seconds)),
        ParameterInfo::new(LOCKED, "Locked")
            .with_normalized_default(0.25)
            .with_flags(ParamFlags::READ_ONLY, ParamFlags::READ_ONLY),
    ]
}

/// A fake plugin that declares [`declared`] and holds the value of each, and
/// the loaded plugin to host. Plain values map linearly over the declared range.
pub(super) fn declaring() -> (FakePlugin, FakeLoaded) {
    let (fake, loaded) = FakePlugin::new();
    fake.declare_infos(declared());
    for (id, value) in [
        (CUTOFF, 0.5),
        (LEVEL, 0.25),
        (MODE, 0.0),
        (LOCKED, 0.25),
        (TRANSPOSE, 0.5),
        (OPAQUE, 0.5),
    ] {
        fake.set_value(id, Normalized::of(value));
    }
    (fake, loaded)
}

/// The plugin a test drives, and the node it renders it through: the knobs of
/// the [`FakePlugin`] (by `Deref`) and what the plugin took of the host's writes.
pub(super) struct Fake {
    plugin: FakePlugin,
    unit: Mutex<Direct<dyn Node>>,
    /// The handle the session hosts, for the ticks of the plugin's main thread.
    handle: PluginHandle,
}

impl std::ops::Deref for Fake {
    type Target = FakePlugin;

    fn deref(&self) -> &FakePlugin {
        &self.plugin
    }
}

impl Fake {
    /// A plugin that declares [`declared`], loaded for `s`, and its handle.
    fn load(s: &Session) -> (Self, PluginHandle) {
        Self::load_with(s, |_| {})
    }

    /// [`load`](Self::load), the plugin set up by `setup` before it is opened.
    fn load_with(s: &Session, setup: impl FnOnce(&FakePlugin)) -> (Self, PluginHandle) {
        let (plugin, loaded) = declaring();
        setup(&plugin);
        let (handle, unit) = load_fake_node(s, &loaded);
        (
            Self {
                plugin,
                unit: Mutex::new(unit),
                handle: handle.clone(),
            },
            handle,
        )
    }

    /// The plugin is lost, as a panic in a call into it makes it.
    fn lose(&self) {
        super::lose(&self.handle, &self.plugin, &mut self.unit.lock());
    }

    /// The plugin's main thread ticks: the host's gestures reach it.
    fn tick(&self) {
        self.handle.editor_idle(tutti_fixtures::main_thread());
    }

    /// The gestures the plugin heard of the host so far, as they were drained.
    fn edits(&self) -> Vec<tutti_plugin_types::ParamEdit> {
        self.tick();
        self.plugin.gestures()
    }

    /// One block of the node: the plugin takes the writes the host made.
    fn render(&self) {
        self.unit.lock().block();
    }

    /// The values the plugin took of the host's writes so far, in order.
    fn took(&self) -> Vec<(ParamId, f64)> {
        self.plugin
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::BlockParam(id, value) => Some((id, value.get())),
                _ => None,
            })
            .collect()
    }

    /// [`took`](Self::took) after one block: what the plugin has of everything
    /// the host wrote.
    fn sets(&self) -> Vec<(ParamId, f64)> {
        self.render();
        self.took()
    }
}

/// [`session_keyed`] over a plugin that takes the host's gestures, as an Audio
/// Unit does.
fn gesturing() -> (Session, Key<AnyPlugin>, Arc<Fake>, RefreshSink) {
    session_keyed_with(FakePlugin::with_host_gestures)
}

/// A parameter the served plugin lists (`tutti_plugin::testing::PARAMS`).
const SERVED: ParamId = ParamId::new(tutti_plugin::testing::PARAMS[0]);

/// An offline session with a plugin served by the mock `plugin-server` at a
/// node, its parameters not yet read.
fn served_session() -> (Session, Key<AnyPlugin>, super::Served) {
    let served = super::Served::new();
    let mut s = Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .outputs(ChannelLayout::STEREO)
        .sample_rate(SampleRate::DEFAULT)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("an offline session builds");
    let node = s.graph.add(ForkByClone(Const::mono(0.0)));
    let key = super::host_served(
        &mut s,
        node,
        served.handle.clone(),
        tutti_plugin_types::PluginRef::file("fake.clap"),
    );
    s.commit();
    (s, key, served)
}

/// An offline session with the fake hosted at a node, its parameters not yet
/// read, and the sink the fake announces a rescan through.
fn session() -> (Session, NodeKey, Arc<Fake>, RefreshSink) {
    let (s, key, fake, refresh) = session_keyed();
    (s, key.erase(), fake, refresh)
}

/// [`session`], with the plugin's key.
fn session_keyed() -> (Session, Key<AnyPlugin>, Arc<Fake>, RefreshSink) {
    session_keyed_with(|_| {})
}

/// [`session_keyed`], the plugin set up by `setup` before it is opened.
fn session_keyed_with(
    setup: impl FnOnce(&FakePlugin),
) -> (Session, Key<AnyPlugin>, Arc<Fake>, RefreshSink) {
    let mut s = Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .outputs(ChannelLayout::STEREO)
        .sample_rate(SampleRate::DEFAULT)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("an offline session builds");
    let refresh = RefreshSink::default();
    let (fake, handle) = Fake::load_with(&s, setup);
    let handle = handle.refresh_sink(refresh.clone());
    let node = s.graph.add(ForkByClone(Const::mono(0.0)));
    let key = host(
        &mut s,
        node,
        handle,
        tutti_plugin_types::PluginRef::file("fake.clap"),
    );
    s.commit();
    (s, key, Arc::new(fake), refresh)
}

/// The plugin events among `events`.
fn plugin_events(events: Vec<SessionEvent<NodeKey>>) -> Vec<PluginEvent<NodeKey>> {
    events
        .into_iter()
        .filter_map(|event| match event {
            SessionEvent::Plugin(event) => Some(event),
            _ => None,
        })
        .collect()
}

/// An update that starts a parameter read, the wait for its task to end, and an update
/// that lands it; the plugin events both reported.
fn update(s: &mut Session) -> Vec<PluginEvent<NodeKey>> {
    let mut reported = plugin_events(super::update_raw(s, None));
    super::await_tasks(s);
    reported.extend(plugin_events(super::update_raw(s, None)));
    reported
}

/// A session whose parameters are read.
fn ready() -> (Session, NodeKey, Arc<Fake>, RefreshSink) {
    let (mut s, node, fake, refresh) = session();
    let _ = update(&mut s);
    (s, node, fake, refresh)
}

fn cutoff(s: &Session, node: NodeKey) -> crate::PluginParam<'_> {
    s.plugin_view(node).unwrap().params().get(CUTOFF).unwrap()
}

fn changes(events: Vec<PluginEvent<NodeKey>>) -> Vec<PluginChange> {
    events.into_iter().map(|e| e.change).collect()
}

/// **A parameter's short name and group path reach the app in the listing**
/// as the plugin declared them, and a parameter that declares neither reads
/// empty.
#[test]
fn a_listed_parameter_carries_its_short_name_and_group() {
    let (s, node, _, _) = ready();
    let params = s.plugin_view(node).unwrap().params();
    let cutoff = params.get(CUTOFF).unwrap().info();
    assert_eq!(
        (cutoff.short_name(), cutoff.group()),
        ("Cut", "Voices/Filter")
    );
    let level = params.get(LEVEL).unwrap().info();
    assert_eq!((level.short_name(), level.group()), ("", ""));
}

/// **`unit::<Db>` on a parameter that measures hertz is `UnitMismatch`**,
/// once, when the target is made; `unit::<Hz>` on it is accepted.
#[test]
fn a_unit_target_of_the_wrong_unit_is_a_mismatch() {
    let (s, node, _, _) = ready();
    let params = s.plugin_view(node).unwrap().params();
    let param = |id| params.get(id).unwrap();
    assert!(matches!(
        param(CUTOFF).unit::<Db>(),
        Err(UnitError::UnitMismatch { id, declared: ParamUnit::Hertz, .. }) if id == CUTOFF
    ));
    assert!(matches!(
        param(LEVEL).unit::<Hz>(),
        Err(UnitError::UnitMismatch {
            declared: ParamUnit::Decibels,
            ..
        })
    ));
    assert!(param(CUTOFF).unit::<Hz>().is_ok());
    assert!(param(LEVEL).unit::<Db>().is_ok());
}

/// **`unit` on a parameter with no map is `NoUnit`**: one that declares no
/// unit, and one that declares a unit but whose map the plugin defines.
#[test]
fn a_unit_target_without_a_unit_or_a_map_is_no_unit() {
    let (s, node, _, _) = ready();
    let params = s.plugin_view(node).unwrap().params();
    assert_eq!(
        params.get(MODE).unwrap().unit::<Hz>(),
        Err(UnitError::NoUnit(MODE))
    );
    assert_eq!(
        params.get(OPAQUE).unwrap().unit::<Seconds>(),
        Err(UnitError::NoUnit(OPAQUE))
    );
}

/// The refusal of a value call as a `SetRefusal`, or a panic naming what it
/// did instead.
fn set_refusal(result: Result<(), ValueError<&'static str>>) -> SetRefusal {
    match result {
        Err(ValueError {
            kind: ValueErrorKind::Refused(refusal),
            ..
        }) => refusal,
        other => panic!("a refusal was expected: {other:?}"),
    }
}

/// **A unit write lands as the line says**: the fake's line over `20..=20000`
/// is the oracle (`Hz::new(10010)` is the middle, position `0.5`), `get` reads
/// the value back in hertz, and the position the plugin was given is the one the
/// line names.
#[test]
fn a_linear_unit_write_lands_the_position_the_line_names() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    let cutoff = cutoff(&s, key.erase()).unit::<Hz>().unwrap();
    // The fake started it at 0.5: 20 + 19980 / 2.
    assert_eq!(s.get(cutoff).unwrap(), Hz::new(10_010.0));

    s.set(cutoff.to(Hz::new(20.0 + 19_980.0 * 0.25))).unwrap();
    assert_eq!(fake.sets(), [(CUTOFF, 0.25)]);
    assert_eq!(s.get(cutoff).unwrap(), Hz::new(5_015.0), "read-your-writes");
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.25));
}

/// **A stepped unit write lands the position its step names**: a whole step
/// lands at `(step + 12) / 24`, and a value between two steps reads back as the
/// nearer one, the way the stepped map rounds.
#[test]
fn a_stepped_unit_write_reads_back_the_step_the_map_rounds_to() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    let transpose = s
        .plugin_view(key)
        .unwrap()
        .params()
        .get(TRANSPOSE)
        .unwrap()
        .unit::<Semitones>()
        .unwrap();
    s.set(transpose.to(Semitones::new(6.0))).unwrap();
    assert_eq!(fake.sets(), [(TRANSPOSE, 0.75)]);
    assert_eq!(s.get(transpose).unwrap(), Semitones::new(6.0));

    s.set(transpose.to(Semitones::new(-2.6))).unwrap();
    assert_eq!(
        fake.sets()[1],
        (TRANSPOSE, 0.375),
        "the plugin is sent the step's position"
    );
    assert_eq!(s.get(transpose).unwrap(), Semitones::new(-3.0));
}

/// **A unit write outside the declared range is `OutOfRange`, and a NaN or an
/// infinity is `NotFinite`**; nothing reaches the plugin.
#[test]
fn a_unit_write_outside_the_range_or_not_finite_is_refused() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    let cutoff = cutoff(&s, key.erase()).unit::<Hz>().unwrap();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            set_refusal(s.set(cutoff.to(Hz::new(bad)))),
            SetRefusal::NotFinite,
            "{bad}"
        );
    }
    for out in [30_000.0, 10.0] {
        assert_eq!(
            set_refusal(s.set(cutoff.to(Hz::new(out)))),
            SetRefusal::OutOfRange,
            "{out}"
        );
    }
    assert!(fake.sets().is_empty());
}

/// **The unit is read at every call, never kept by the target**: a rescan that
/// leaves `cutoff` without its unit refuses both the write and the read of a
/// target made before it with `NoUnit`, and a rescan that moves its unit to
/// decibels refuses them as a mismatch.
#[test]
fn a_rescan_that_removes_the_unit_refuses_a_unit_target_made_before_it() {
    let (mut s, key, fake, refresh) = session_keyed();
    let _ = update(&mut s);
    let cutoff = cutoff(&s, key.erase()).unit::<Hz>().unwrap();
    s.set(cutoff.to(Hz::new(100.0))).unwrap();
    let written = s.get(key.param(CUTOFF)).unwrap();

    let rescan = |s: &mut Session, info: ParameterInfo| {
        fake.declare_infos(vec![info]);
        refresh.fire(PluginRefresh::ParamTitles);
        let _ = update(s);
    };
    rescan(
        &mut s,
        ParameterInfo::new(CUTOFF, "Cutoff").with_normalized_default(0.5),
    );
    let unit = |refusal| SetRefusal::Plugin(PluginParamRefusal::Unit(refusal));
    assert_eq!(
        set_refusal(s.set(cutoff.to(Hz::new(200.0)))),
        unit(UnitError::NoUnit(CUTOFF))
    );
    assert_eq!(
        set_refusal(s.get(cutoff).map(drop)),
        unit(UnitError::NoUnit(CUTOFF))
    );
    assert_eq!(fake.sets().len(), 1, "the refused write reached nothing");
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), written);

    rescan(
        &mut s,
        cutoff_info()
            .with_plain_range(-60.0, 12.0, 0.0)
            .with_measures(Some(ParamUnit::Decibels)),
    );
    assert!(matches!(
        set_refusal(s.set(cutoff.to(Hz::new(200.0)))),
        SetRefusal::Plugin(PluginParamRefusal::Unit(UnitError::UnitMismatch {
            declared: ParamUnit::Decibels,
            ..
        }))
    ));
}

/// **An id the plugin does not declare is refused**, by `get`, and before the
/// parameters are read nothing resolves.
#[test]
fn an_unknown_id_is_refused_and_an_unread_plugin_resolves_nothing() {
    let (mut s, node, _, _) = session();
    let params = s.plugin_view(node).unwrap().params();
    assert!(!params.is_ready());
    assert!(matches!(
        params.get(CUTOFF),
        Err(PluginParamRefusal::NotRead)
    ));

    let _ = update(&mut s);
    let params = s.plugin_view(node).unwrap().params();
    assert!(params.is_ready());
    assert_eq!(params.len(), 6);
    let unknown = ParamId::new(99);
    assert!(matches!(
        params.get(unknown),
        Err(PluginParamRefusal::UnknownParam(id)) if id == unknown
    ));
}

/// **A rescan replaces what `params()` shows, and an id the plugin stopped
/// declaring is refused when it is resolved again.** The plugin announces a
/// rescan of its titles: until the read lands the old declarations stand, after
/// it the new ones do, together with their values. (A handle held across the
/// landing is a borrow error: see the module docs of `Params`.)
#[test]
fn a_rescan_replaces_the_declarations_and_the_values_with_them() {
    let (mut s, node, fake, refresh) = ready();
    assert!(s.plugin_view(node).unwrap().params().get(MODE).is_ok());

    // The plugin drops `mode` and gains `shape`, and moves `cutoff`.
    let shape = ParamId::new(7);
    fake.declare_infos(vec![
        cutoff_info(),
        ParameterInfo::new(shape, "Shape").with_normalized_default(0.5),
    ]);
    fake.set_value(CUTOFF, Normalized::of(0.75));
    fake.set_value(shape, Normalized::of(0.5));
    refresh.fire(PluginRefresh::ParamTitles);

    // The notice is heard by this update, which submits the read; the old
    // declarations stand until the read lands, in the next update.
    let mut events = plugin_events(super::update_raw(&mut s, None));
    assert!(
        s.plugin_view(node).unwrap().params().get(MODE).is_ok(),
        "not yet"
    );
    super::await_tasks(&s);
    events.extend(plugin_events(super::update_raw(&mut s, None)));
    assert!(
        changes(events)
            .iter()
            .any(|c| matches!(c, PluginChange::ParamTitlesChanged))
    );

    let params = s.plugin_view(node).unwrap().params();
    assert!(matches!(params.get(MODE), Err(PluginParamRefusal::UnknownParam(id)) if id == MODE));
    assert_eq!(params.get(shape).unwrap().normalized(), Normalized::of(0.5));
    assert_eq!(
        params.get(CUTOFF).unwrap().normalized(),
        Normalized::of(0.75),
        "the values are the rescan's"
    );
    assert_eq!(params.len(), 2);
}

/// **The text and the plain value come from the plugin**: the fake's line
/// is the oracle for the plain value, the text follows a write, and a plugin with
/// no map for a parameter answers `Unsupported`.
#[test]
fn text_and_plain_values_go_through_the_plugin() {
    let (mut s, key, fake, _) = session_keyed();
    fake.without_plain_map(MODE);
    let _ = update(&mut s);
    fn param(s: &Session, key: Key<AnyPlugin>, id: ParamId) -> crate::PluginParam<'_> {
        s.plugin_view(key).unwrap().params().get(id).unwrap()
    }
    assert_eq!(
        tutti_fixtures::block_on_between(param(&s, key, LEVEL).plain(), || s
            .plugins
            .run_main_work(Some(tutti_fixtures::main_thread()))),
        Ok(-60.0 + 72.0 * 0.25)
    );

    s.set(key.param(LEVEL).to(Normalized::of(0.5))).unwrap();
    assert_eq!(param(&s, key, LEVEL).normalized(), Normalized::of(0.5));
    assert_eq!(
        tutti_fixtures::block_on_between(param(&s, key, LEVEL).plain(), || s
            .plugins
            .run_main_work(Some(tutti_fixtures::main_thread()))),
        Ok(-24.0)
    );
    assert_eq!(
        tutti_fixtures::block_on_between(param(&s, key, LEVEL).text(), || s
            .plugins
            .run_main_work(Some(tutti_fixtures::main_thread()))),
        Ok("0.50 units".to_owned())
    );
    assert_eq!(
        tutti_fixtures::block_on_between(param(&s, key, MODE).plain(), || s
            .plugins
            .run_main_work(Some(tutti_fixtures::main_thread()))),
        Err(crate::PeerError::Unsupported),
        "`mode` declares no plain range"
    );
}

/// **A question in flight when its node is removed answers `Released`, never
/// `Disconnected`, whichever of the two teardowns comes first**: the removal
/// (the record's gate ends before its plugin drops) or the plugin's link ending
/// with the question held. The served plugin never answers a text question, so
/// it stays in flight.
#[test]
fn a_question_in_flight_when_the_node_is_removed_is_released_in_either_order() {
    use tutti_fixtures::block_on;
    for link_ends_first in [false, true] {
        let (mut s, key, served) = served_session();
        let _ = update(&mut s);
        let asked = s
            .plugin_view(key)
            .unwrap()
            .params()
            .get(SERVED)
            .unwrap()
            .text();
        if link_ends_first {
            drop(served);
            s.remove(key.erase()).unwrap();
        } else {
            s.remove(key.erase()).unwrap();
            drop(served);
        }
        assert_eq!(
            block_on(asked),
            Err(crate::PeerError::Released),
            "the link ended first: {link_ends_first}"
        );
    }
}

/// **A served read dropped mid-way leaves no trace: a later read gets its own
/// answers.** The question for the list is in flight (the server answers none),
/// the read is dropped, and once the server answers a second read of the same
/// plugin resolves to the list and the values it asks for itself.
#[test]
fn a_dropped_served_read_leaves_no_trace_and_a_later_read_gets_its_own_answers() {
    use std::future::IntoFuture;
    let served = super::Served::new();
    served.drop_link();
    let mut first = Box::pin(tutti_plugin_host::ParamRead::of(&served.handle).into_future());
    assert!(
        futures_lite::future::block_on(futures_lite::future::poll_once(&mut first)).is_none(),
        "the list is in flight"
    );
    drop(first);

    served.restore_link();
    let (mut mirror, second) = tutti_plugin_host::PluginParamValues::start(&served.handle);
    mirror
        .land(tutti_fixtures::block_on(second).expect("the second read ends with its own answers"));
    assert!(mirror.is_ready(), "the second read's values landed");
}

/// **A plugin's key names a parameter as the target the view gives**:
/// `key.param(id)` is `PluginParam::target`, so a write by either lands on the
/// same parameter.
#[test]
fn a_plugin_keys_param_is_the_target_the_view_gives() {
    let (mut s, key, _, _) = session_keyed();
    let _ = update(&mut s);
    assert_eq!(
        key.param(LEVEL),
        s.plugin_view(key)
            .unwrap()
            .params()
            .get(LEVEL)
            .unwrap()
            .target()
    );
}

/// **A hosted plugin's key wires like a native node's**: `connect` takes the
/// key of a hosted plugin (and its ports) and the main output, and the edge is in the
/// graph.
#[test]
fn a_hosted_plugin_key_wires_like_a_native_key() {
    let (mut s, key, _, _) = session_keyed();
    let _ = update(&mut s);
    s.graph
        .connect(key.output(0), crate::MainOutput::channel(0))
        .unwrap();
    let held = s.graph.held_delay(crate::ChannelEdge::new(
        key.output(0),
        crate::MainOutput::channel(0),
    ));
    assert_eq!(held, Some(None));
}

/// **A value write to a lost plugin is counted as a refused write** in the
/// plugin's losses, once: the recovery that follows replaces the mirror with
/// the replacement's read, so the write is not kept anywhere.
#[test]
fn a_value_write_to_a_lost_plugin_is_counted_refused() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    let cutoff = cutoff(&s, key.erase()).unit::<Hz>().unwrap();
    fake.lose();
    s.set(cutoff.to(Hz::new(5_015.0))).unwrap();
    assert_eq!(
        s.plugin_view(key.erase()).expect("hosted").losses(),
        tutti_units::Losses::refused(1)
    );
}

/// Whether `result` failed as `NoSuchTarget`, naming the target.
fn no_such_target(result: Result<(), ValueError<&'static str>>) -> bool {
    matches!(
        result,
        Err(ValueError {
            target: Some(_),
            kind: ValueErrorKind::NoSuchTarget,
            ..
        })
    )
}

/// The refusal a value call carries, or a panic naming what it did instead.
fn refusal(result: Result<(), ValueError<&'static str>>) -> PluginParamRefusal {
    match result {
        Err(ValueError {
            kind: ValueErrorKind::Refused(SetRefusal::Plugin(refusal)),
            ..
        }) => refusal,
        other => panic!("a plugin refusal was expected: {other:?}"),
    }
}

/// **A set reads back from the mirror before the plugin has it.** The write
/// waits for the plugin's next block; `get` and the parameter's view answer the
/// new position, the plugin has taken nothing, and it takes the value in its
/// next block.
#[test]
fn a_set_reads_back_from_the_mirror_before_the_plugin_has_it() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);

    s.set(key.param(CUTOFF).to(Normalized::of(0.8))).unwrap();

    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.8));
    assert_eq!(cutoff(&s, key.erase()).normalized(), Normalized::of(0.8));
    assert!(fake.took().is_empty(), "the plugin has not taken it");
    assert_eq!(fake.sets(), [(CUTOFF, 0.8)]);
}

/// **An id the plugin does not declare is no target, for `set` or `get`**: both
/// fail at the call with `NoSuchTarget` naming the target, and nothing reaches
/// the plugin.
#[test]
fn an_undeclared_id_is_no_target_for_set_or_get() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    let unknown = key.param(ParamId::new(99));
    assert!(no_such_target(s.set(unknown.to(Normalized::of(0.5)))));
    assert!(no_such_target(s.get(unknown).map(drop)));
    assert!(fake.sets().is_empty());
}

/// **A parameter is no target before the declaration is read**, for `set` or
/// `get`; once the read lands it is one.
#[test]
fn a_parameter_is_no_target_before_the_declaration_is_read() {
    let (mut s, key, fake, _) = session_keyed();
    assert!(no_such_target(
        s.set(key.param(CUTOFF).to(Normalized::of(0.5)))
    ));
    assert!(no_such_target(s.get(key.param(CUTOFF)).map(drop)));
    assert!(fake.sets().is_empty());
    let _ = update(&mut s);
    s.set(key.param(CUTOFF).to(Normalized::of(0.5))).unwrap();
    assert_eq!(fake.sets(), [(CUTOFF, 0.5)]);
}

/// **A write to a read-only parameter is refused**, and the mirror keeps its
/// value.
#[test]
fn a_read_only_parameter_is_refused() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    assert_eq!(
        refusal(s.set(key.param(LOCKED).to(Normalized::of(1.0)))),
        PluginParamRefusal::ReadOnly(LOCKED)
    );
    assert_eq!(s.get(key.param(LOCKED)).unwrap(), Normalized::of(0.25));
    assert!(fake.sets().is_empty());
}

/// **A batch over two plugin params and one native param is atomic**: a
/// refused third item lands nothing, and the same batch without it lands all.
#[test]
fn a_batch_over_plugin_and_native_params_lands_nothing_when_one_is_refused() {
    use tutti_nodes::{SvfFilterConfig, SvfFilterNode, SvfType};
    use tutti_units::Q;

    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    let lp = s.graph.add(SvfFilterNode::<f32>::from(
        SvfFilterConfig::new(ChannelLayout::MONO, SvfType::LowPass)
            .freq(Hz::new(800.0))
            .q(Q::new(0.707)),
    ));
    s.commit();

    let refused = s.set((
        key.param(CUTOFF).to(Normalized::of(0.1)),
        lp.cutoff().to(Hz::new(300.0)),
        key.param(LOCKED).to(Normalized::of(0.9)),
    ));
    let Err(error) = refused else {
        panic!("the read-only item refuses the batch");
    };
    assert_eq!(error.at, 2);
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.5));
    assert_eq!(s.get(lp.cutoff()).unwrap(), Hz::new(800.0));
    assert!(fake.sets().is_empty());

    s.set((
        key.param(CUTOFF).to(Normalized::of(0.1)),
        lp.cutoff().to(Hz::new(300.0)),
        key.param(LEVEL).to(Normalized::of(0.9)),
    ))
    .unwrap();
    assert_eq!(fake.sets(), [(CUTOFF, 0.1), (LEVEL, 0.9)]);
    assert_eq!(s.get(lp.cutoff()).unwrap(), Hz::new(300.0));
}

/// **A load that moves the plugin's values drops the writes made before it**:
/// the host wrote `0.9`, the plugin's restored state holds `0.1`, and once the
/// re-read lands `get` answers the plugin's value, not the earlier write.
#[test]
fn a_state_load_replaces_the_values_written_before_it() {
    let (mut s, key, fake, refresh) = session_keyed();
    let _ = update(&mut s);
    s.set(key.param(CUTOFF).to(Normalized::of(0.9))).unwrap();
    fake.render();
    let _ = update(&mut s);
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.9));

    fake.set_value(CUTOFF, Normalized::of(0.1));
    refresh.fire(PluginRefresh::ParamValues);
    let _ = update(&mut s);
    let _ = update(&mut s);
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.1));
}

/// **A plugin whose format has no automation mode has no target for it**;
/// the fake declares no `AUTOMATION_STATE`.
#[test]
fn a_plugin_without_automation_state_has_no_automation_mode_target() {
    let (s, node, _, _) = ready();
    assert_eq!(s.plugin_view(node).unwrap().automation_mode(), None);
}

/// Replaces the plugin at `node` with `handle` as the node's plugin `plugin`, as
/// the graph's replace does: the record takes the new handle, the old one is
/// retired and the value table is told.
fn replace_with(s: &mut Session, node: NodeKey, handle: PluginHandle, plugin: &str) {
    let (controls, _) =
        PluginControls::new(Samples::new(0), PluginTail::default(), SampleRate::SR_48K);
    let plugin = tutti_plugin_types::PluginRef::file(plugin);
    let hosted = s.graph.plugins.get_mut(&node).expect("a hosted plugin");
    let outgoing = hosted.replace(
        handle,
        (*controls).clone(),
        plugin,
        crate::plugin::Hosted::InProcess,
    );
    outgoing.retire().settle(node, &mut s.graph.graveyard);
    s.graph.provide_plugin(node);
}

/// **A replace by the same plugin keeps its parameters targets until the new
/// read lands**: a set made in between is taken by the new handle and `get`
/// reads it back, and the read that lands then replaces the carried values.
#[test]
fn a_replace_by_the_same_plugin_keeps_its_parameters_settable_until_the_read_lands() {
    let (mut s, key, _, _) = session_keyed();
    let _ = update(&mut s);
    let (again, handle) = Fake::load(&s);
    replace_with(&mut s, key.erase(), handle, "fake.clap");

    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.5));
    s.set(key.param(CUTOFF).to(Normalized::of(0.3))).unwrap();
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.3));
    assert_eq!(again.sets(), [(CUTOFF, 0.3)], "the new handle took it");
    assert_eq!(
        refusal(s.set(key.param(LOCKED).to(Normalized::of(0.9)))),
        PluginParamRefusal::ReadOnly(LOCKED),
        "the carried declaration keeps its access"
    );

    again.set_value(LEVEL, Normalized::of(0.75));
    let _ = update(&mut s);
    assert_eq!(s.get(key.param(LEVEL)).unwrap(), Normalized::of(0.75));
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.3));
}

/// **A replace by another plugin leaves no target until its read lands.**
#[test]
fn a_replace_by_another_plugin_has_no_target_until_its_read_lands() {
    let (mut s, key, _, _) = session_keyed();
    let _ = update(&mut s);
    let (other, handle) = Fake::load(&s);
    replace_with(&mut s, key.erase(), handle, "other.clap");

    assert!(no_such_target(
        s.set(key.param(CUTOFF).to(Normalized::of(0.3)))
    ));
    assert!(other.sets().is_empty());
    let _ = update(&mut s);
    s.set(key.param(CUTOFF).to(Normalized::of(0.3))).unwrap();
}

/// **A write to a parameter a rescan dropped is refused by name**: the plugin
/// lists one parameter fewer and announces it; a write of the dropped one before
/// the session reads the list again is told once as undeclared, reaches the
/// plugin as nothing and is no loss. That the parameter is then no target is
/// `a_write_to_a_parameter_the_plugin_cannot_take_is_refused_by_name_and_then_no_target`'s:
/// a served plugin's announcement reaches the host's table, not the session's
/// list.
#[test]
fn a_write_to_a_parameter_a_rescan_dropped_is_refused_by_name() {
    let (mut s, key, served) = served_session();
    let _ = update(&mut s);
    let refused = |s: &Session| s.plugin_view(key).unwrap().losses().refused;

    served.drop_parameter(SERVED);
    s.set(key.param(SERVED).to(Normalized::of(0.8))).unwrap();
    assert_eq!(
        changes(update(&mut s))
            .iter()
            .filter(|c| matches!(c, PluginChange::ParamUndeclared { id } if *id == SERVED))
            .count(),
        1,
        "the refusal is told once, by name"
    );
    assert!(
        !changes(update(&mut s))
            .iter()
            .any(|c| matches!(c, PluginChange::ParamUndeclared { .. })),
        "and not again"
    );
    assert_eq!(refused(&s), 0, "a refusal by name is not a loss");
    assert!(
        written(&served).iter().all(|(id, _)| *id != SERVED),
        "the plugin was sent nothing of it"
    );
}

/// **A write to a parameter the plugin cannot take is refused by name, and the
/// re-read makes the id no target.** The plugin gains `extra` after it was
/// activated and the session reads the new list, so the write passes the
/// session's check; the plugin's edit table, made at its activation, does not
/// hold `extra` and refuses it, the next phase reports it as `ParamUndeclared`
/// once, the write is given up (nothing is owed), and once the plugin drops
/// `extra` and the read lands, `set` fails with `NoSuchTarget`.
#[test]
fn a_write_to_a_parameter_the_plugin_cannot_take_is_refused_by_name_and_then_no_target() {
    let (mut s, key, fake, refresh) = session_keyed();
    let _ = update(&mut s);
    let refused = |s: &Session| s.plugin_view(key).unwrap().losses().refused;
    assert_eq!(refused(&s), 0);

    let extra = ParamId::new(7);
    let mut gained = declared();
    gained.push(ParameterInfo::new(extra, "Extra").with_normalized_default(0.5));
    fake.declare_infos(gained);
    fake.set_value(extra, Normalized::of(0.5));
    refresh.fire(PluginRefresh::ParamTitles);
    let _ = update(&mut s);

    s.set(key.param(extra).to(Normalized::of(0.8))).unwrap();
    assert!(fake.sets().is_empty(), "the plugin took nothing");
    assert_eq!(
        changes(update(&mut s))
            .iter()
            .filter(|c| matches!(c, PluginChange::ParamUndeclared { id } if *id == extra))
            .count(),
        1,
        "the refusal is told once, by name"
    );
    assert!(
        !changes(update(&mut s))
            .iter()
            .any(|c| matches!(c, PluginChange::ParamUndeclared { .. })),
        "and not again"
    );
    assert_eq!(refused(&s), 0, "a refusal by name is not a loss");

    fake.declare_infos(declared());
    refresh.fire(PluginRefresh::ParamTitles);
    let _ = update(&mut s);
    assert!(no_such_target(
        s.set(key.param(extra).to(Normalized::of(0.8)))
    ));
}

/// **A declared initial the plugin no longer lists after a rescan is counted and
/// not written**: the one it still lists joins the batch. A later write of the
/// dropped id is no target.
#[test]
fn a_declared_initial_a_rescan_dropped_is_counted_and_not_written() {
    let (mut s, key, fake, refresh) = session_keyed();
    let _ = update(&mut s);
    fake.declare_infos(vec![
        ParameterInfo::new(MODE, "Mode").with_normalized_default(0.0),
    ]);
    refresh.fire(PluginRefresh::ParamTitles);
    let _ = update(&mut s);
    let unlisted = |s: &Session| {
        s.plugin_view(key)
            .unwrap()
            .diagnostics()
            .unlisted_initials()
    };
    assert_eq!(unlisted(&s), tutti_units::Calls::ZERO);

    let mut batch = Vec::new();
    let initials = [(CUTOFF, Normalized::of(0.8)), (MODE, Normalized::of(0.5))];
    s.graph.plugins[&key.erase()].write_initials(key.erase(), &initials, &mut batch);

    assert_eq!(
        batch.len(),
        1,
        "only the parameter the plugin lists is written"
    );
    assert_eq!(unlisted(&s), tutti_units::Calls::new(1));
    assert!(fake.sets().is_empty(), "nothing reached the plugin yet");
}

/// The writes the served plugin was made, as a save of its state states them
/// beside the bytes: the host's newest write of each parameter no block has
/// applied.
fn written(served: &super::Served) -> Vec<(ParamId, f64)> {
    let saved = tutti_fixtures::block_on(
        served
            .handle
            .save_state(tutti_plugin_types::StateUse::Project),
    )
    .expect("the served plugin answers")
    .expect("the served plugin saves");
    saved
        .pending
        .into_iter()
        .map(|(id, value)| (id, value.get()))
        .collect()
}

/// **A write the plugin did not answer for is owed, and sent again at the next
/// phase, newest value only.** Two writes to one parameter while the host's
/// table of the plugin's parameters is read again are one send of the later
/// value once the plugin answers.
#[test]
fn an_unanswered_write_is_owed_and_sent_again_at_the_next_phase() {
    let (mut s, key, served) = served_session();
    let _ = update(&mut s);
    served.drop_link();
    s.set(key.param(SERVED).to(Normalized::of(0.8))).unwrap();
    s.set(key.param(SERVED).to(Normalized::of(0.9))).unwrap();
    let _ = update(&mut s);
    assert!(
        !written(&served).iter().any(|(id, _)| *id == SERVED),
        "the plugin still gives no answer"
    );

    served.restore_link();
    let _ = update(&mut s);
    let _ = update(&mut s);
    // A save states what the plugin was sent: the newest value, whatever the
    // phases between did.
    let sent: Vec<_> = written(&served)
        .into_iter()
        .filter(|(id, _)| *id == SERVED)
        .collect();
    assert_eq!(sent, [(SERVED, 0.9)], "the newest");
    assert_eq!(s.plugin_view(key).unwrap().losses().refused, 0);
}

/// **What is owed belongs to the plugin it was written for**: a replace ends the
/// epoch, so the successor is sent nothing.
#[test]
fn an_owed_write_is_not_sent_to_the_replacement() {
    let (mut s, key, served) = served_session();
    let _ = update(&mut s);
    served.drop_link();
    s.set(key.param(SERVED).to(Normalized::of(0.8))).unwrap();
    let again = super::Served::new();
    replace_with(&mut s, key.erase(), again.handle.clone(), "fake.clap");
    let _ = update(&mut s);
    assert!(
        written(&again).iter().all(|(id, _)| *id != SERVED),
        "the old plugin's owed write died with it"
    );
}

/// **One plugin parameter named in two value types in one batch is refused**:
/// a position write and a hertz write to `cutoff`, in either order, fail at the
/// second item with `MixedValueTypes` and land nothing; two writes in one type
/// stay last-wins, landing the analytic position of the last.
#[test]
fn a_batch_naming_one_parameter_in_two_units_is_refused() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    let hz = cutoff(&s, key.erase()).unit::<Hz>().unwrap();
    let position = key.param(CUTOFF);

    let Err(error) = s.set((position.to(Normalized::of(0.1)), hz.to(Hz::new(5_015.0)))) else {
        panic!("a mixed pair is refused");
    };
    assert_eq!(
        (error.at, error.kind),
        (1, ValueErrorKind::Refused(SetRefusal::MixedValueTypes))
    );
    let Err(error) = s.set((hz.to(Hz::new(5_015.0)), position.to(Normalized::of(0.1)))) else {
        panic!("a mixed pair is refused in the other order");
    };
    assert_eq!(error.at, 1);
    assert_eq!(s.get(position).unwrap(), Normalized::of(0.5));
    assert!(fake.sets().is_empty(), "a refused batch lands nothing");

    s.set((
        hz.to(Hz::new(100.0)),
        hz.to(Hz::new(20.0 + 19_980.0 * 0.75)),
    ))
    .unwrap();
    assert_eq!(fake.sets(), [(CUTOFF, 0.75)]);
}

/// **A rescan to another range with the unit kept moves a target made before it
/// to the new map once the re-read lands**: `150 Hz` on `100..=200` is position
/// `0.5`.
#[test]
fn a_rescan_to_another_range_converts_a_target_made_before_it_with_the_new_map() {
    let (mut s, key, fake, refresh) = session_keyed();
    let _ = update(&mut s);
    let cutoff = cutoff(&s, key.erase()).unit::<Hz>().unwrap();

    fake.declare_infos(vec![
        cutoff_info()
            .with_plain_range(100.0, 200.0, 100.0)
            .with_plain_map(PlainMap::Linear(LinearRange::new(100.0, 200.0))),
    ]);
    refresh.fire(PluginRefresh::ParamTitles);
    let _ = update(&mut s);

    s.set(cutoff.to(Hz::new(150.0))).unwrap();
    assert_eq!(fake.sets(), [(CUTOFF, 0.5)]);
    assert_eq!(s.get(cutoff).unwrap(), Hz::new(150.0));
}

/// **A host gesture over a plugin parameter tells the plugin the hold, the values
/// and the release, in order, and the session's feed stays empty**: begin at
/// open, each value as it is written, end at drop. A plugin parameter is not
/// watchable, so nothing lands for a watcher.
#[test]
fn a_gesture_over_a_plugin_parameter_tells_the_plugin_begin_values_end() {
    use tutti_plugin_types::ParamEdit;
    let (mut s, key, fake, _) = gesturing();
    let _ = update(&mut s);
    {
        let mut drag = s.gesture(key.param(CUTOFF)).unwrap();
        assert_eq!(fake.edits(), [ParamEdit::Begin(CUTOFF)], "begin at open");
        drag.set(Normalized::of(0.25)).unwrap();
        assert_eq!(fake.sets(), [(CUTOFF, 0.25)]);
        let _ = fake.edits();
        drag.set(Normalized::of(0.75)).unwrap();
        let _ = fake.edits();
    }
    assert_eq!(
        fake.edits(),
        [
            ParamEdit::Begin(CUTOFF),
            ParamEdit::change(CUTOFF, Normalized::of(0.25)),
            ParamEdit::change(CUTOFF, Normalized::of(0.75)),
            ParamEdit::End(CUTOFF),
        ]
    );
    assert_eq!(fake.sets(), [(CUTOFF, 0.25), (CUTOFF, 0.75)]);
    assert!(
        changes(update(&mut s)).is_empty(),
        "the host's own gesture is not the plugin's: no gesture notice, no change"
    );
}

/// **A click (a gesture that moved nothing) still reaches the plugin as begin
/// and end**, and the session reports nothing.
#[test]
fn a_click_on_a_plugin_parameter_reaches_the_plugin_as_begin_and_end() {
    use tutti_plugin_types::ParamEdit;
    let (mut s, key, fake, _) = gesturing();
    let _ = update(&mut s);
    drop(s.gesture(key.param(CUTOFF)).unwrap());
    assert_eq!(
        fake.edits(),
        [ParamEdit::Begin(CUTOFF), ParamEdit::End(CUTOFF)]
    );
    assert!(fake.sets().is_empty());
    assert!(changes(update(&mut s)).is_empty());
}

/// **A plugin removed mid-gesture hears no end**: the hold dies with the entry.
#[test]
fn a_gesture_over_a_removed_plugin_sends_no_end() {
    use tutti_plugin_types::ParamEdit;
    let (mut s, key, fake, _) = gesturing();
    let _ = update(&mut s);
    let drag = s.gesture(key.param(CUTOFF)).unwrap();
    s.remove(key.erase()).unwrap();
    drop(drag);
    assert_eq!(fake.edits(), [ParamEdit::Begin(CUTOFF)]);
}

/// **A gesture on a parameter the plugin does not declare is refused at open**,
/// by name, and tells the plugin nothing.
#[test]
fn a_gesture_on_an_undeclared_parameter_is_refused_at_open() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    let refused = s.gesture(key.param(ParamId::new(999)));
    assert!(matches!(refused, Err(ref e) if e.kind == ValueErrorKind::NoSuchTarget));
    assert!(fake.edits().is_empty());
}

/// The restore of the one-byte state `byte` into the plugin at `key`.
fn restoring(
    s: &Session,
    key: Key<AnyPlugin>,
    byte: u8,
) -> crate::PluginCall<(), tutti_plugin_types::StateError> {
    let hosted = s.graph.plugins.get(&key.erase()).unwrap();
    let saved = crate::Saved::new(crate::PeerState::of_plugin(
        tutti_plugin_types::PluginRef::file("fake.clap"),
        vec![byte],
    ));
    s.restoring(key.erase(), hosted, saved)
        .expect("its own state")
}

/// **A restored state moves the session's mirror at the update after the
/// future resolves, not before**: the read that comes first is the old value,
/// the landing note brings the plugin's parameters in at the next update.
#[test]
fn a_restored_state_moves_the_mirror_at_the_next_update() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    assert_eq!(cutoff(&s, key.erase()).normalized(), Normalized::of(0.5));

    // The restored plugin holds the state's value: the fake derives none
    // from the bytes it is given.
    fake.set_value(CUTOFF, Normalized::of(0.75));
    assert_eq!(
        tutti_fixtures::block_on_between(restoring(&s, key, 75), || s
            .plugins
            .run_main_work(Some(tutti_fixtures::main_thread()))),
        Ok(())
    );
    assert_eq!(
        cutoff(&s, key.erase()).normalized(),
        Normalized::of(0.5),
        "read before the update, the mirror is the old one"
    );
    let _ = update(&mut s);
    assert_eq!(
        cutoff(&s, key.erase()).normalized(),
        Normalized::of(0.75),
        "the update after the future resolved read the plugin again"
    );
}
