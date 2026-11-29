//! A hosted plugin's parameters through the session's views:
//! `Plugin::params`, `PluginParam`, `PluginParam::unit` and the host gesture over a parameter, over a fake
//! backend that declares its parameters and records what the host sets (no
//! `plugin-server`), hosted at a node over `host`.

use super::host;
use std::collections::HashMap;
use std::sync::Arc;

use crate::{
    AnyPlugin, Key, PluginChange, PluginEvent, PluginParamRefusal, Session, SessionEvent,
    SetRefusal, UnitError, ValueError, ValueErrorKind,
};
use tutti_buffers::ChannelLayout;
use tutti_graph::{ForkByClone, NodeKey};
use tutti_nodes::testing::Const;
use tutti_plugin_host::{PluginControls, PluginHandle, RefreshSink};
use tutti_plugin_types::{
    Answer, AutomationMode, AutomationModeError, Health, InProcessCalls, LinearRange,
    MainThreadCalls, ParamAskError, ParamFlags, ParamUnit, ParameterCalls, ParameterInfo, PlainMap,
    PluginFailure, PluginRefresh, PluginTail, StateError,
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

/// The plugin: what it declares now, the value of each, and every value the
/// host set, in order. Plain values map linearly over the declared range.
#[derive(Default)]
pub(super) struct Fake {
    infos: Mutex<Vec<ParameterInfo>>,
    values: Mutex<HashMap<ParamId, Normalized>>,
    sets: Mutex<Vec<(ParamId, Normalized)>>,
    /// The host's gesture steps, as `edit` received them.
    edits: Mutex<Vec<tutti_plugin_types::ParamEdit>>,
    /// Writes the host made while `held`, which the plugin has not taken yet.
    held: std::sync::atomic::AtomicBool,
    pending: Mutex<Vec<(ParamId, Normalized)>>,
    /// The plugin is lost: a write is refused at the call.
    lost: std::sync::atomic::AtomicBool,
    /// The plugin is alive and did not answer in time: a write is refused at
    /// the call.
    unanswered: std::sync::atomic::AtomicBool,
    /// The plugin declares every parameter read-only now: a write is refused
    /// by name, as a plugin that flagged a parameter after the session read it.
    read_only: std::sync::atomic::AtomicBool,
    /// While set, a text question is held: its sender waits in `text_sender`.
    held_text: std::sync::atomic::AtomicBool,
    text_sender: Mutex<Option<tutti_plugin_types::AnswerSender<Result<String, ParamAskError>>>>,
    /// While set, a state load is held: its sender waits in `load_sender`.
    held_load: std::sync::atomic::AtomicBool,
    load_sender: Mutex<Option<tutti_plugin_types::AnswerSender<Result<(), StateError>>>>,
    /// The main-thread calls: [`NoRoute`](tutti_plugin_types::fake::NoRoute)'s unless a test
    /// routes them ([`Fake::routed`]).
    route: tutti_plugin_types::fake::Routed,
}

impl Fake {
    pub(super) fn new() -> Arc<Self> {
        Self::declaring(Self::default())
    }

    /// The fake whose main-thread calls answer through `route`.
    pub(super) fn routed(route: impl MainThreadCalls + 'static) -> Arc<Self> {
        Self::declaring(Self {
            route: tutti_plugin_types::fake::Routed::to(route),
            ..Self::default()
        })
    }

    fn declaring(fake: Self) -> Arc<Self> {
        let fake = Arc::new(fake);
        *fake.infos.lock() = declared();
        for (id, value) in [
            (CUTOFF, 0.5),
            (LEVEL, 0.25),
            (MODE, 0.0),
            (LOCKED, 0.25),
            (TRANSPOSE, 0.5),
            (OPAQUE, 0.5),
        ] {
            fake.values.lock().insert(id, Normalized::of(value));
        }
        fake
    }

    fn range(&self, id: ParamId) -> Option<(f64, f64)> {
        self.infos
            .lock()
            .iter()
            .find(|i| i.id() == id)
            .and_then(|i| i.bounds())
    }

    /// Makes the plugin take the writes held back, in order.
    fn take_held(&self) {
        self.held.store(false, std::sync::atomic::Ordering::SeqCst);
        for (id, value) in std::mem::take(&mut *self.pending.lock()) {
            self.take(id, value);
        }
    }

    fn take(&self, id: ParamId, value: Normalized) {
        self.values.lock().insert(id, value);
        self.sets.lock().push((id, value));
    }

    fn edits(&self) -> Vec<tutti_plugin_types::ParamEdit> {
        self.edits.lock().clone()
    }

    fn sets(&self) -> Vec<(ParamId, f64)> {
        self.sets
            .lock()
            .iter()
            .map(|&(id, v)| (id, v.get()))
            .collect()
    }
}

impl ParameterCalls for Fake {
    fn parameter_descriptors(
        &self,
    ) -> tutti_plugin_types::Answer<Result<Vec<ParameterInfo>, ParamAskError>> {
        tutti_plugin_types::Answer::ready(Ok(self.infos.lock().clone()))
    }
    fn parameter_value(
        &self,
        id: ParamId,
    ) -> tutti_plugin_types::Answer<Result<tutti_plugin_types::PluginValue, ParamAskError>> {
        tutti_plugin_types::Answer::ready(
            self.values
                .lock()
                .get(&id)
                .copied()
                .map(tutti_plugin_types::PluginValue::new)
                .ok_or(ParamAskError::Unsupported),
        )
    }

    fn set_parameter_value(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Result<(), tutti_plugin_types::ParamWriteError> {
        if self.lost.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(tutti_plugin_types::ParamWriteError::Lost(id));
        }
        if self.unanswered.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(tutti_plugin_types::ParamWriteError::Unanswered(id));
        }
        if !self.infos.lock().iter().any(|i| i.id() == id) {
            return Err(tutti_plugin_types::ParamWriteError::Undeclared(id));
        }
        if self.read_only.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(tutti_plugin_types::ParamWriteError::ReadOnly(id));
        }
        if self.held.load(std::sync::atomic::Ordering::SeqCst) {
            self.pending.lock().push((id, value));
        } else {
            self.take(id, value);
        }
        Ok(())
    }
    fn edit(
        &self,
        edit: tutti_plugin_types::ParamEdit,
        _: tutti_plugin_types::ParamRole,
    ) -> tutti_plugin_types::EditOutcome {
        self.edits.lock().push(edit);
        tutti_plugin_types::EditOutcome::Queued
    }
    fn parameter_plain(
        &self,
        id: ParamId,
        value: Normalized,
    ) -> Answer<Result<f64, ParamAskError>> {
        Answer::ready(
            self.range(id)
                .map(|(min, max)| min + (max - min) * value.get())
                .ok_or(ParamAskError::Unsupported),
        )
    }
    fn parameter_normalized(
        &self,
        id: ParamId,
        plain: f64,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        Answer::ready(
            self.range(id)
                .map(|(min, max)| Normalized::clamped((plain - min) / (max - min)))
                .ok_or(ParamAskError::Unsupported),
        )
    }
    /// A held question is in flight until the test answers or drops it
    /// (`hold_text`).
    fn parameter_text(
        &self,
        _id: ParamId,
        value: Normalized,
    ) -> Answer<Result<String, ParamAskError>> {
        if self.held_text.load(std::sync::atomic::Ordering::SeqCst) {
            let (tx, answer) = Answer::channel();
            *self.text_sender.lock() = Some(tx);
            return answer;
        }
        Answer::ready(Ok(format!("{:.2} units", value.get())))
    }
    fn parameter_value_from_text(
        &self,
        _id: ParamId,
        text: &str,
    ) -> Answer<Result<Normalized, ParamAskError>> {
        Answer::ready(
            text.strip_suffix(" units")
                .and_then(|figure| figure.parse().ok())
                .and_then(Normalized::new)
                .ok_or(ParamAskError::Unsupported),
        )
    }
}

impl InProcessCalls for Fake {
    tutti_plugin_types::no_parameter_rows!(bypassed, property_bypass, render_mode);
}

impl tutti_plugin_types::StateCalls for Fake {
    tutti_plugin_types::no_state_rows!(save, preset);

    /// A state of one byte `n` sets the cutoff to `n / 100`; a held load is in
    /// flight until the test answers or drops it (`held_load`).
    fn load_state(&self, state: &[u8]) -> Answer<Result<(), StateError>> {
        if self.held_load.load(std::sync::atomic::Ordering::SeqCst) {
            let (tx, answer) = Answer::channel();
            *self.load_sender.lock() = Some(tx);
            return answer;
        }
        let cutoff = Normalized::of(f64::from(state[0]) / 100.0);
        self.values.lock().insert(CUTOFF, cutoff);
        Answer::ready(Ok(()))
    }
}

impl MainThreadCalls for Fake {
    fn set_automation_mode(&self, _mode: AutomationMode) -> Result<(), AutomationModeError> {
        Err(AutomationModeError::Unsupported {
            format: "fake".into(),
        })
    }

    tutti_plugin_types::main_calls_via!(
        self.route;
        set_track_info, wiring, set_app_midi_map, arm_plugin_midi_learn, presets, current_preset,
        open_editor, open_floating_editor, set_editor_scale, editor_key, close_editor, editor_idle,
        editor_wakeups, editor_wake, set_editor_size, editor_capabilities,
        poll_editor_resize_request, dropped_parameter_events, refused_off_thread_calls,
        panicked_callbacks, log_lines_lost
    );
}

impl Health for Fake {
    fn is_crashed(&self) -> bool {
        false
    }
    fn crash_cause(&self) -> Option<PluginFailure> {
        None
    }
    fn rate_refusal(&self) -> Option<tutti_plugin_types::RateRefusal> {
        None
    }
    fn block_counts(&self) -> tutti_plugin_types::PipelineCounts {
        tutti_plugin_types::PipelineCounts::default()
    }
    fn refused_edits(&self) -> u64 {
        0
    }

    fn terminate(&self, _reason: tutti_plugin_types::TerminationReason) {}
}

/// An offline session with the fake hosted at a node, its parameters not yet
/// read, and the sink the fake announces a rescan through.
fn session() -> (Session, NodeKey, Arc<Fake>, RefreshSink) {
    let (s, key, fake, refresh) = session_keyed();
    (s, key.erase(), fake, refresh)
}

/// [`session`], with the plugin's key.
fn session_keyed() -> (Session, Key<AnyPlugin>, Arc<Fake>, RefreshSink) {
    let fake = Fake::new();
    let refresh = RefreshSink::default();
    let handle = PluginHandle::in_process(
        fake.clone(),
        tutti_plugin_types::PluginDescriptor::new("", tutti_plugin_types::PluginClass::Unknown),
        Default::default(),
        Default::default(),
    )
    .refresh_sink(refresh.clone());
    let mut s = Session::builder()
        .outputs_floor(ChannelLayout::STEREO)
        .outputs(ChannelLayout::STEREO)
        .sample_rate(SampleRate::DEFAULT)
        .block_dates(crate::BlockDates::Frames)
        .build()
        .expect("an offline session builds");
    let node = s.graph().add(ForkByClone(Const::mono(0.0)));
    let key = host(
        &mut s,
        node,
        handle,
        tutti_plugin_types::PluginRef::file("fake.clap"),
    );
    s.commit();
    (s, key, fake, refresh)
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
        *fake.infos.lock() = vec![info];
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
    *fake.infos.lock() = vec![
        cutoff_info(),
        ParameterInfo::new(shape, "Shape").with_normalized_default(0.5),
    ];
    fake.values.lock().insert(CUTOFF, Normalized::of(0.75));
    fake.values.lock().insert(shape, Normalized::of(0.5));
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
    use tutti_fixtures::block_on;
    let (mut s, key, _, _) = session_keyed();
    let _ = update(&mut s);
    fn param(s: &Session, key: Key<AnyPlugin>, id: ParamId) -> crate::PluginParam<'_> {
        s.plugin_view(key).unwrap().params().get(id).unwrap()
    }
    assert_eq!(
        block_on(param(&s, key, LEVEL).plain()),
        Ok(-60.0 + 72.0 * 0.25)
    );

    s.set(key.param(LEVEL).to(Normalized::of(0.5))).unwrap();
    assert_eq!(param(&s, key, LEVEL).normalized(), Normalized::of(0.5));
    assert_eq!(block_on(param(&s, key, LEVEL).plain()), Ok(-24.0));
    assert_eq!(
        block_on(param(&s, key, LEVEL).text()),
        Ok("0.50 units".to_owned())
    );
    assert_eq!(
        block_on(param(&s, key, MODE).plain()),
        Err(crate::PeerError::Unsupported),
        "`mode` declares no plain range"
    );
}

/// **A question in flight when its node is removed answers `Released`, never
/// `Disconnected`, whichever of the two teardowns comes first**: the removal
/// (the record's gate ends before its plugin drops) or the plugin letting go of
/// the question it held.
#[test]
fn a_question_in_flight_when_the_node_is_removed_is_released_in_either_order() {
    use std::sync::atomic::Ordering::SeqCst;
    use tutti_fixtures::block_on;
    for plugin_drops_first in [false, true] {
        let (mut s, key, fake, _) = session_keyed();
        let _ = update(&mut s);
        fake.held_text.store(true, SeqCst);
        let asked = s
            .plugin_view(key)
            .unwrap()
            .params()
            .get(CUTOFF)
            .unwrap()
            .text();
        let held = fake
            .text_sender
            .lock()
            .take()
            .expect("the question is held");
        if plugin_drops_first {
            drop(held);
            s.remove(key.erase()).unwrap();
        } else {
            s.remove(key.erase()).unwrap();
            drop(held);
        }
        assert_eq!(
            block_on(asked),
            Err(crate::PeerError::Released),
            "the plugin dropped first: {plugin_drops_first}"
        );
    }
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
    s.graph()
        .connect(key.output(0), crate::MainOutput::channel(0))
        .unwrap();
    let sources = s.graph().sources(crate::MainOutput::channel(0)).unwrap();
    assert_eq!(sources, [key.output(0)]);
}

/// **A value write to a lost plugin is counted as a refused write** in the
/// plugin's losses, once: the recovery that follows replaces the mirror with
/// the replacement's read, so the write is not kept anywhere.
#[test]
fn a_value_write_to_a_lost_plugin_is_counted_refused() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    let cutoff = cutoff(&s, key.erase()).unit::<Hz>().unwrap();
    fake.lost.store(true, std::sync::atomic::Ordering::SeqCst);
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

/// **A set reads back from the mirror before the plugin has it.** The plugin
/// holds the write back; `get` and the parameter's view answer the new
/// position, the plugin has taken nothing, and it takes the value when it
/// takes its writes.
#[test]
fn a_set_reads_back_from_the_mirror_before_the_plugin_has_it() {
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    fake.held.store(true, std::sync::atomic::Ordering::SeqCst);

    s.set(key.param(CUTOFF).to(Normalized::of(0.8))).unwrap();

    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.8));
    assert_eq!(cutoff(&s, key.erase()).normalized(), Normalized::of(0.8));
    assert!(fake.sets().is_empty(), "the plugin has not taken it");
    fake.take_held();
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
    let lp = s.graph().add(SvfFilterNode::<f32>::from(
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
    let _ = update(&mut s);
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.9));

    fake.values.lock().insert(CUTOFF, Normalized::of(0.1));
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

/// Replaces the plugin at `node` with `fake` as the node's plugin `plugin`, as
/// the graph's replace does: the record takes the new handle, the old one is
/// retired and the value table is told.
fn replace_with(s: &mut Session, node: NodeKey, fake: &Arc<Fake>, plugin: &str) {
    let handle = PluginHandle::in_process(
        fake.clone(),
        tutti_plugin_types::PluginDescriptor::new("", tutti_plugin_types::PluginClass::Unknown),
        Default::default(),
        Default::default(),
    );
    let (controls, _) =
        PluginControls::new(Samples::new(0), PluginTail::default(), SampleRate::SR_48K);
    let plugin = tutti_plugin_types::PluginRef::file(plugin);
    let hosted = s.graph.plugins.get_mut(&node).expect("a hosted plugin");
    let outgoing = hosted.replace_hosted(handle, (*controls).clone(), plugin);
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
    let again = Fake::new();
    replace_with(&mut s, key.erase(), &again, "fake.clap");

    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.5));
    s.set(key.param(CUTOFF).to(Normalized::of(0.3))).unwrap();
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.3));
    assert_eq!(again.sets(), [(CUTOFF, 0.3)], "the new handle took it");
    assert_eq!(
        refusal(s.set(key.param(LOCKED).to(Normalized::of(0.9)))),
        PluginParamRefusal::ReadOnly(LOCKED),
        "the carried declaration keeps its access"
    );

    again.values.lock().insert(LEVEL, Normalized::of(0.75));
    let _ = update(&mut s);
    assert_eq!(s.get(key.param(LEVEL)).unwrap(), Normalized::of(0.75));
    assert_eq!(s.get(key.param(CUTOFF)).unwrap(), Normalized::of(0.3));
}

/// **A replace by another plugin leaves no target until its read lands.**
#[test]
fn a_replace_by_another_plugin_has_no_target_until_its_read_lands() {
    let (mut s, key, _, _) = session_keyed();
    let _ = update(&mut s);
    let other = Fake::new();
    replace_with(&mut s, key.erase(), &other, "other.clap");

    assert!(no_such_target(
        s.set(key.param(CUTOFF).to(Normalized::of(0.3)))
    ));
    assert!(other.sets().is_empty());
    let _ = update(&mut s);
    s.set(key.param(CUTOFF).to(Normalized::of(0.3))).unwrap();
}

/// **A write to a parameter the plugin dropped is refused by name, and the
/// re-read makes the id no target.** The plugin drops `cutoff` and the session
/// has not read the new list yet, so the write passes the session's check; the
/// plugin refuses it, the next phase reports it as `ParamUndeclared` once, the
/// write is given up (nothing is owed), and after the read lands `set` fails
/// with `NoSuchTarget`.
#[test]
fn a_write_to_a_parameter_a_rescan_dropped_is_refused_by_name_and_then_no_target() {
    let (mut s, key, fake, refresh) = session_keyed();
    let _ = update(&mut s);
    let refused = |s: &Session| s.plugin_view(key).unwrap().losses().refused;
    assert_eq!(refused(&s), 0);

    *fake.infos.lock() = vec![ParameterInfo::new(MODE, "Mode").with_normalized_default(0.0)];
    s.set(key.param(CUTOFF).to(Normalized::of(0.8))).unwrap();
    assert!(fake.sets().is_empty(), "the plugin took nothing");
    assert_eq!(
        changes(update(&mut s))
            .iter()
            .filter(|c| matches!(c, PluginChange::ParamUndeclared { id } if *id == CUTOFF))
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

    refresh.fire(PluginRefresh::ParamTitles);
    let _ = update(&mut s);
    assert!(no_such_target(
        s.set(key.param(CUTOFF).to(Normalized::of(0.8)))
    ));
}

/// **A declared initial the plugin no longer lists after a rescan is counted and
/// not written**: the one it still lists joins the batch. A later write of the
/// dropped id is no target.
#[test]
fn a_declared_initial_a_rescan_dropped_is_counted_and_not_written() {
    let (mut s, key, fake, refresh) = session_keyed();
    let _ = update(&mut s);
    *fake.infos.lock() = vec![ParameterInfo::new(MODE, "Mode").with_normalized_default(0.0)];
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

/// **A write the plugin did not answer for is owed, and sent again at the next
/// phase, newest value only.** Two writes to one parameter while the plugin
/// gives no answer are one send of the later value once it answers; a phase
/// that finds nothing owed sends nothing.
#[test]
fn an_unanswered_write_is_owed_and_sent_again_at_the_next_phase() {
    use std::sync::atomic::Ordering::SeqCst;
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    fake.unanswered.store(true, SeqCst);
    s.set(key.param(CUTOFF).to(Normalized::of(0.8))).unwrap();
    s.set(key.param(CUTOFF).to(Normalized::of(0.9))).unwrap();
    let _ = update(&mut s);
    assert!(fake.sets().is_empty(), "the plugin still gives no answer");

    fake.unanswered.store(false, SeqCst);
    let _ = update(&mut s);
    assert_eq!(fake.sets(), [(CUTOFF, 0.9)], "the newest, once");
    let _ = update(&mut s);
    assert_eq!(fake.sets(), [(CUTOFF, 0.9)], "nothing is owed any more");
    assert_eq!(s.plugin_view(key).unwrap().losses().refused, 0);
}

/// **A write the plugin refuses as read-only is told by name and given up**:
/// it is not sent again at the next phase.
#[test]
fn a_read_only_refusal_raises_its_notice_and_is_not_sent_again() {
    use std::sync::atomic::Ordering::SeqCst;
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    fake.read_only.store(true, SeqCst);
    s.set(key.param(CUTOFF).to(Normalized::of(0.8))).unwrap();
    let told = changes(update(&mut s));
    assert!(
        told.iter()
            .any(|c| matches!(c, PluginChange::ParamReadOnly { id } if *id == CUTOFF)),
        "{told:?}"
    );
    fake.read_only.store(false, SeqCst);
    let _ = update(&mut s);
    assert!(fake.sets().is_empty(), "the refused write is not owed");
}

/// **What is owed belongs to the plugin it was written for**: a replace ends the
/// epoch, so the successor is sent nothing.
#[test]
fn an_owed_write_is_not_sent_to_the_replacement() {
    use std::sync::atomic::Ordering::SeqCst;
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    fake.unanswered.store(true, SeqCst);
    s.set(key.param(CUTOFF).to(Normalized::of(0.8))).unwrap();
    let again = Fake::new();
    replace_with(&mut s, key.erase(), &again, "fake.clap");
    let _ = update(&mut s);
    assert!(
        again.sets().is_empty(),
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

    *fake.infos.lock() = vec![
        cutoff_info()
            .with_plain_range(100.0, 200.0, 100.0)
            .with_plain_map(PlainMap::Linear(LinearRange::new(100.0, 200.0))),
    ];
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
    let (mut s, key, fake, _) = session_keyed();
    let _ = update(&mut s);
    {
        let mut drag = s.gesture(key.param(CUTOFF)).unwrap();
        assert_eq!(fake.edits(), [ParamEdit::Begin(CUTOFF)], "begin at open");
        drag.set(Normalized::of(0.25)).unwrap();
        drag.set(Normalized::of(0.75)).unwrap();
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
    let (mut s, key, fake, _) = session_keyed();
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
    let (mut s, key, fake, _) = session_keyed();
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
fn restoring(s: &Session, key: Key<AnyPlugin>, byte: u8) -> crate::RestoreState {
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
    use tutti_fixtures::block_on;
    let (mut s, key, _, _) = session_keyed();
    let _ = update(&mut s);
    assert_eq!(cutoff(&s, key.erase()).normalized(), Normalized::of(0.5));

    assert_eq!(block_on(restoring(&s, key, 75)), Ok(()));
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

/// **A restore in flight when its node is removed answers `Released`, never
/// `Disconnected`, whichever of the two teardowns comes first**, as a question
/// does.
#[test]
fn a_restore_in_flight_when_the_node_is_removed_is_released_in_either_order() {
    use std::sync::atomic::Ordering::SeqCst;
    use tutti_fixtures::block_on;
    for plugin_drops_first in [false, true] {
        let (mut s, key, fake, _) = session_keyed();
        let _ = update(&mut s);
        fake.held_load.store(true, SeqCst);
        let asked = restoring(&s, key, 75);
        let held = fake.load_sender.lock().take().expect("the load is held");
        if plugin_drops_first {
            drop(held);
            s.remove(key.erase()).unwrap();
        } else {
            s.remove(key.erase()).unwrap();
            drop(held);
        }
        assert_eq!(
            block_on(asked),
            Err(crate::PeerError::Released),
            "the plugin dropped first: {plugin_drops_first}"
        );
    }
}
