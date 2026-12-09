//! The reference CLAP plugin loaded in this process and through a
//! `plugin-server`, so a case states a rule once and runs against both.
//!
//! [`in_both_hostings!`] expands one case body into a test per hosting. The
//! body drives a [`HostedProbe`], which loads the plugin one way, renders it as
//! the only node of a graph and collects what its handle reports
//! ([`PluginInvalidation`]). What only a served plugin has (the handle's status
//! of a refusal, the bridge's dropout count) is read through methods that say
//! so and answer `None` in process.
//!
//! The cases here: **a plugin that refuses the graph's rate is rolled back to
//! the rate it had, silent, reported, and retried; a rate it takes clears it**,
//! and **a render mode it refuses is reported and leaves a muted node muted,
//! while one it takes is applied where it runs, with no restart.**
//! A plugin's `has_editor` is what it answered when it loaded: present with a
//! `clap.gui`, absent without one.
//!
//! Needs `cargo build -p tutti-plugin-server` first.

#![cfg(feature = "clap")]

use crate::clap_probe::{self, ProbeEnv, Rig, load_probe, render};
use tutti_fixtures::main_thread;

use std::sync::Arc;
use std::time::Duration;
use tutti_platform::Instant;
use tutti_rt::Mutex;

use tutti_buffers::{ChannelLayout, MaxBlock};
use tutti_clap_host::ClapLoaded;
use tutti_clap_test_plugin::{ClapProbe, ClapSwitch, GuiMode};
use tutti_graph::{GraphBuilder, Renderer};
use tutti_graph_node::Prepare;
use tutti_plugin_host::{PluginHandle, PluginSignal, PluginStatus, Subscription};
use tutti_plugin_types::RenderMode;
use tutti_plugin_types::{PluginInvalidation, RateRefusalCause};
use tutti_units::{SampleRate, Samples};

const BLOCK: usize = 64;
/// The rate the plugin is loaded at, and accepts.
const LOAD_RATE: f64 = 48_000.0;
/// The rate the probe refuses.
const REFUSED_RATE: f64 = 96_000.0;
/// Another rate the probe accepts.
const OTHER_RATE: f64 = 44_100.0;
/// A hang guard on waiting for the plugin to report: generous, never a speed.
const REPORT_TIMEOUT: Duration = Duration::from_secs(60);

/// How the plugin is hosted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hosting {
    /// Loaded into this process.
    InProcess,
    /// Served by a `plugin-server` process.
    OutOfProcess,
}

/// What the plugin does with a render mode it is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Render {
    /// It takes realtime and offline.
    Takes,
    /// It has `clap.render` and refuses offline.
    RefusesOffline,
    /// It has no `clap.render`: its rendering does not depend on the mode.
    Absent,
    /// It takes the mode and has no automatable parameter.
    NoAutomatable,
}

/// What each hosting holds to render and to tear down.
enum Stage {
    /// The node alone in a graph; the probe lifts the refusal it armed.
    Local {
        renderer: Renderer,
        probe: ClapProbe,
        controls: tutti_plugin_host::NodeControls,
    },
    /// The served node in a rig; the environment ends with it.
    Served { rig: Rig, _env: ProbeEnv },
}

/// The lifecycle's pump and its question, which a session's update asks of
/// every hosted plugin: the plugin's own handle ticks an in-process one and not
/// a served one, so the rebinder ticks both.
struct Pump {
    tick: Box<dyn Fn() + Send>,
    rebindable: Box<dyn Fn() -> bool + Send>,
}

impl Pump {
    fn of<L>(rebinder: tutti_plugin_host::Rebinder<L, f32>) -> Self
    where
        L: tutti_plugin_types::Loaded + 'static,
        L::Processor: 'static,
    {
        let ticker = rebinder.clone();
        Self {
            tick: Box::new(move || ticker.tick(main_thread())),
            rebindable: Box::new(move || rebinder.prepare().is_ok()),
        }
    }
}

/// The reference plugin loaded one way, as the only node of a graph, with its
/// handle's invalidations collected.
pub(crate) struct HostedProbe {
    stage: Stage,
    pump: Pump,
    handle: PluginHandle,
    seen: Arc<Mutex<Vec<PluginInvalidation>>>,
    _subscription: Subscription,
}

impl Drop for HostedProbe {
    fn drop(&mut self) {
        if let Stage::Local { probe, .. } = &self.stage {
            probe.set_activate_refusal(u64::MAX);
            probe.set(ClapSwitch::RefuseOffline, 0);
            probe.set(ClapSwitch::NoAutomatable, 0);
            probe.set(ClapSwitch::RenderExtension, 1);
            probe.set_gui_mode(GuiMode::Absent);
        }
    }
}

impl HostedProbe {
    /// Loads the plugin at `rate`, hosted as `hosting`, refusing an activation
    /// at `refused_hz`, taking the render mode as `render` says, and writing its
    /// tag to every output. The caller holds `machine_lock`: the
    /// refusal is process-wide, and the served one rides in the environment.
    pub(crate) fn load(
        hosting: Hosting,
        rate: f64,
        refused_hz: f64,
        render: Render,
        gui: GuiMode,
    ) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = {
            let seen = Arc::clone(&seen);
            move |signal| {
                if let PluginSignal::Invalidate(e) = signal {
                    seen.lock().push(e);
                }
            }
        };
        let (stage, pump, handle, subscription) = match hosting {
            Hosting::InProcess => {
                let probe = ClapProbe::open(
                    &tutti_fixtures::cdylib("tutti_clap_test_plugin", "tutti-clap-test-plugin"),
                    tutti_fixtures::clap_probe(),
                );
                probe.set(ClapSwitch::RenderMode, render::TAG_ONLY);
                // Read once, when the plugin loads.
                probe.set_gui_mode(gui);
                probe.set_activate_refusal(refused_hz.to_bits());
                probe.set(
                    ClapSwitch::RefuseOffline,
                    u32::from(render == Render::RefusesOffline),
                );
                probe.set(
                    ClapSwitch::NoAutomatable,
                    u32::from(render == Render::NoAutomatable),
                );
                // Read once, when the plugin loads.
                probe.set(
                    ClapSwitch::RenderExtension,
                    u32::from(render != Render::Absent),
                );
                let (client, handle) = tutti_plugin_host::load_client::<ClapLoaded, f32>(
                    main_thread(),
                    &tutti_fixtures::pumped_work(),
                    &tutti_plugin_types::PluginRef::file(tutti_fixtures::clap_probe()),
                    SampleRate::of(rate),
                )
                .expect("the reference plugin loads in process");
                let subscription = handle.subscribe(record);
                let pump = Pump::of(client.rebinder(tempo()));
                let mut graph =
                    GraphBuilder::new(ChannelLayout::EMPTY, ChannelLayout::from_count(2));
                let (key, controls) = graph.add_with_controls(client.bind(tempo()));
                graph.pipe_output(key);
                let renderer = graph
                    .renderer(prepare(rate))
                    .expect("a one-plugin graph compiles");
                (
                    Stage::Local {
                        renderer,
                        probe,
                        controls,
                    },
                    pump,
                    handle,
                    subscription,
                )
            }
            Hosting::OutOfProcess => {
                let mut env = ProbeEnv::new()
                    .render_mode(render::TAG_ONLY)
                    .gui_mode(gui)
                    .refuse_rate(refused_hz);
                match render {
                    Render::Takes => {}
                    Render::NoAutomatable => env = env.no_automatable(),
                    Render::RefusesOffline => env = env.refuse_offline(),
                    Render::Absent => env = env.without_render(),
                }
                let loaded = load_probe(rate);
                let handle = loaded.handle.clone();
                let subscription = handle.subscribe(record);
                let bound = loaded.client.bind(tempo());
                let pump = Pump::of(bound.rebinder());
                let rig = Rig::new(bound, rate, BLOCK);
                (Stage::Served { rig, _env: env }, pump, handle, subscription)
            }
        };
        Self {
            stage,
            pump,
            handle,
            seen,
            _subscription: subscription,
        }
    }

    /// The graph moves to `rate`; the node hears of it at the next block.
    pub(crate) fn reprepare(&mut self, rate: f64) {
        let editor = match &mut self.stage {
            Stage::Local { renderer, .. } => renderer.editor_mut(),
            Stage::Served { rig, .. } => rig.renderer().editor_mut(),
        };
        editor
            .reprepare(prepare(rate))
            .expect("the graph re-prepares");
    }

    /// Renders one block, waiting for the server's answer to it when the
    /// plugin is served and alive (the pipeline never waits for one itself).
    fn block(&mut self) -> Vec<f32> {
        // A session's update ticks the plugin's lifecycle between blocks.
        (self.pump.tick)();
        let out = match &mut self.stage {
            Stage::Local { renderer, .. } => renderer.render(BLOCK),
            Stage::Served { rig, .. } => {
                let out = rig.run(BLOCK, |_, _| 0.0);
                let handle = &self.handle;
                clap_probe::await_answer_or(
                    &rig.controls,
                    "the server's answer, or the plugin to stop being alive",
                    || !handle.status().is_alive(),
                );
                out
            }
        };
        out.into_iter().flatten().collect()
    }

    /// Renders until two consecutive blocks carry the plugin's sound.
    fn renders_live(&mut self) -> bool {
        let deadline = Instant::now() + REPORT_TIMEOUT;
        let mut live = 0;
        while Instant::now() < deadline {
            live = if self.block().iter().any(|&s| s != 0.0) {
                live + 1
            } else {
                0
            };
            if live >= 2 {
                return true;
            }
        }
        false
    }

    /// The bridge's count of chunks collected unanswered: served only.
    fn missed(&self) -> Option<tutti_units::Chunks> {
        match &self.stage {
            Stage::Served { rig, .. } => Some(rig.controls.chunk_outcomes().missed),
            Stage::Local { .. } => None,
        }
    }

    /// Asserts the next blocks are silent (the node mutes a plugin that does
    /// not run at the graph's rate) and, served, that the silence is
    /// deliberate: no chunk was collected unanswered.
    fn assert_silent(&mut self, what: &str) {
        let missed = self.missed();
        for block in 0..4 {
            assert!(
                self.block().iter().all(|&s| s == 0.0),
                "{what}: block {block} is silent, not the plugin at the wrong rate"
            );
        }
        assert_eq!(self.missed(), missed, "{what}: silence is not a dropout");
    }

    /// Renders until the handle has reported `n` invalidations `want`
    /// accepts, and returns them.
    ///
    /// # Panics
    ///
    /// If they do not arrive within the hang guard.
    fn wait_for(
        &mut self,
        what: &str,
        n: usize,
        want: fn(&PluginInvalidation) -> bool,
    ) -> Vec<PluginInvalidation> {
        let deadline = Instant::now() + REPORT_TIMEOUT;
        loop {
            self.idle();
            let found: Vec<_> = self
                .seen
                .lock()
                .iter()
                .filter(|e| want(e))
                .cloned()
                .collect();
            if found.len() >= n {
                return found;
            }
            assert!(Instant::now() < deadline, "{n} {what} never reported");
            let _ = self.block();
        }
    }

    /// Everything the handle has reported so far, in order.
    fn invalidations(&self) -> Vec<PluginInvalidation> {
        self.idle();
        self.seen.lock().clone()
    }

    /// What a session's update does for the plugin: its handle's idle pass and
    /// its lifecycle's pump.
    fn idle(&self) {
        self.handle.editor_idle(main_thread());
        (self.pump.tick)();
    }

    /// Whether the plugin has a Processor to move to a successor node: not
    /// while a refusal stands in its lifecycle.
    fn rebindable(&self) -> bool {
        self.idle();
        (self.pump.rebindable)()
    }

    /// The app tells the plugin its render mode, as a session does; whether it
    /// took it.
    fn announce(&self, mode: RenderMode) -> bool {
        self.handle.announce_render_mode(mode)
    }

    /// The `param-indication.set_automation` calls the plugin has received: in
    /// process only (a served plugin counts in its own process).
    fn indication_calls(&self) -> Option<u32> {
        match &self.stage {
            Stage::Local { probe, .. } => Some(probe.indication_calls()),
            Stage::Served { .. } => None,
        }
    }

    /// How many times the plugin accepted an activation: in process only (a
    /// served plugin counts in its own process).
    fn activations(&self) -> Option<u32> {
        match &self.stage {
            Stage::Local { probe, .. } => Some(probe.activation_count()),
            Stage::Served { .. } => None,
        }
    }

    /// The changes of rate and render mode the plugin has refused, as the
    /// node's controls count them: the same figure in either hosting.
    fn refused_settings(&self) -> u64 {
        match &self.stage {
            Stage::Local { controls, .. } => controls.refused_settings(),
            Stage::Served { rig, .. } => rig.controls.refused_settings(),
        }
    }

    /// The handle's status of a refusal: served only (an in-process handle
    /// reports a refusal through its invalidations alone).
    fn status(&self) -> Option<PluginStatus> {
        matches!(self.stage, Stage::Served { .. }).then(|| self.handle.status())
    }

    /// Drops the probe and the plugin it holds; a served one under a hang
    /// guard, since a refused plugin's teardown must return.
    fn dropped(self) {
        if matches!(self.stage, Stage::Local { .. }) {
            return drop(self);
        }
        let (done, returned) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(self);
            let _ = done.send(());
        });
        returned
            .recv_timeout(REPORT_TIMEOUT)
            .expect("dropping a refused plugin never returned");
    }
}

fn prepare(rate: f64) -> Prepare {
    Prepare::new(SampleRate::of(rate), MaxBlock::of(Samples::new(BLOCK)))
}

fn tempo() -> tutti_timeline::TempoReader {
    tutti_timeline::TempoReader::constant(tutti_units::Bpm::of(120.0)).expect("a tempo")
}

/// Runs a case body against the plugin loaded in this process and through a
/// `plugin-server`: a test for each, named `<case>::in_process` and
/// `<case>::out_of_process`, with the body's `$probe` a [`HostedProbe`] loaded
/// at `$rate` that refuses an activation at `$refused`, taking the render mode
/// as `$render` says and presenting the `clap.gui` shape `$gui` (the plugin has
/// none when a case names no `gui`).
macro_rules! in_both_hostings {
    (
        $case:ident,
        rate = $rate:expr,
        refusing = $refused:expr,
        render = $render:expr,
        |$probe:ident| $body:block
    ) => {
        in_both_hostings! {
            $case,
            rate = $rate,
            refusing = $refused,
            render = $render,
            gui = GuiMode::Absent,
            |$probe| $body
        }
    };
    (
        $case:ident,
        rate = $rate:expr,
        refusing = $refused:expr,
        render = $render:expr,
        gui = $gui:expr,
        |$probe:ident| $body:block
    ) => {
        mod $case {
            use super::*;

            fn run($probe: &mut HostedProbe) $body

            #[test]
            fn in_process() {
                let _lock = tutti_fixtures::machine_lock();
                let mut probe = HostedProbe::load(Hosting::InProcess, $rate, $refused, $render, $gui);
                run(&mut probe);
                probe.dropped();
            }

            #[test]
            fn out_of_process() {
                let _lock = tutti_fixtures::machine_lock();
                let mut probe = HostedProbe::load(Hosting::OutOfProcess, $rate, $refused, $render, $gui);
                run(&mut probe);
                probe.dropped();
            }
        }
    };
}

fn is_refusal(e: &PluginInvalidation) -> bool {
    matches!(e, PluginInvalidation::RateRefused(_))
}

fn is_restored(e: &PluginInvalidation) -> bool {
    matches!(e, PluginInvalidation::RateRestored)
}

/// The refusal names `rate` and says the plugin runs again at `running`.
fn refused_at(e: &PluginInvalidation, rate: f64, running: f64) -> bool {
    matches!(
        e,
        PluginInvalidation::RateRefused(r) if r.rate.get() == rate
            && matches!(r.cause, RateRefusalCause::RolledBack { running: now, .. } if now.get() == running)
    )
}

in_both_hostings! {
    a_refused_rate_is_rolled_back_silent_reported_retried_and_cleared_by_a_rate_it_takes,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::Takes,
    |probe| {
        assert!(probe.renders_live(), "the plugin renders at {LOAD_RATE}");
        assert!(probe.rebindable(), "a plugin that runs has a Processor to move");

        // The graph moves to a rate the plugin refuses.
        probe.reprepare(REFUSED_RATE);
        let refusals = probe.wait_for("refused rate", 1, is_refusal);
        assert!(refused_at(&refusals[0], REFUSED_RATE, LOAD_RATE), "{refusals:?}");
        if let Some(status) = probe.status() {
            assert!(
                matches!(&status, PluginStatus::RateRefused(r) if r.rate.get() == REFUSED_RATE),
                "{status:?}"
            );
        }
        assert!(!probe.handle.status().is_dead() && !probe.handle.is_crashed());
        // Running at the old rate under a graph at the new one would sound
        // pitch-shifted: the node stays silent.
        probe.assert_silent("refused");
        // The lifecycle holds the refusal the plugin answered, served or not:
        // there is no Processor at the graph's rate to move.
        assert!(!probe.rebindable(), "the refusal is in the lifecycle");

        // Asked again at the same rate: refused again, announced again.
        probe.reprepare(REFUSED_RATE);
        let refusals = probe.wait_for("refused rate", 2, is_refusal);
        assert_eq!(refusals.len(), 2, "the second ask is refused and announced too");
        probe.assert_silent("refused again");

        // A rate the plugin takes brings it back, announced once.
        probe.reprepare(OTHER_RATE);
        probe.wait_for("restored rate", 1, is_restored);
        assert!(probe.renders_live(), "the plugin renders again");
        assert!(probe.rebindable(), "the taken rate clears the lifecycle's refusal");
        if let Some(status) = probe.status() {
            assert!(status.is_alive(), "the error clears: {status:?}");
        }

        // Refused once more: it runs at the rate it last took.
        probe.reprepare(REFUSED_RATE);
        let refusals = probe.wait_for("refused rate", 3, is_refusal);
        assert!(refused_at(&refusals[2], REFUSED_RATE, OTHER_RATE), "{refusals:?}");
        if let Some(status) = probe.status() {
            assert!(
                matches!(&status, PluginStatus::RateRefused(r) if r.rate.get() == REFUSED_RATE),
                "{status:?}"
            );
        }
        let reports = probe.invalidations();
        assert_eq!(reports.iter().filter(|e| is_restored(e)).count(), 1, "{reports:?}");
        // Each of the three refusals the handle reported is one refused setting.
        assert_eq!(probe.refused_settings(), 3, "rate refusals counted");
    }
}

fn is_mode_refused(e: &PluginInvalidation) -> bool {
    matches!(e, PluginInvalidation::RenderModeNotApplied { .. })
}

in_both_hostings! {
    a_refused_mode_is_reported_and_a_muted_node_stays_muted,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::RefusesOffline,
    |probe| {
        assert!(probe.renders_live(), "the plugin renders at {LOAD_RATE}");

        // The graph moves to a rate the plugin refuses: muted.
        probe.reprepare(REFUSED_RATE);
        probe.wait_for("refused rate", 1, is_refusal);
        probe.assert_silent("refused");
        assert!(!probe.rebindable(), "the refusal is in the lifecycle");

        // The app asks for a mode the plugin refuses: told, and the node is
        // no more rendering than it was.
        // The ask is accepted at once, off the main thread, in either hosting;
        // whether the plugin took the mode is what the report says.
        assert!(probe.announce(RenderMode::Offline), "the ask is accepted");
        let refused = probe.wait_for("refused mode", 1, is_mode_refused);
        assert!(
            matches!(refused[0], PluginInvalidation::RenderModeNotApplied { mode: RenderMode::Offline }),
            "{refused:?}"
        );
        probe.assert_silent("a mode the plugin refused");
        assert!(!probe.rebindable(), "the mode left the refusal in place");
        // Reported once, by the node's lifecycle, in either hosting: the
        // passes after it report nothing more of it.
        let reports = probe.invalidations();
        assert_eq!(reports.iter().filter(|e| is_mode_refused(e)).count(), 1, "{reports:?}");
        assert_eq!(probe.refused_settings(), 2, "the mode counted where it was reported");

        // A rate it takes brings it back, once, in the mode it had.
        probe.reprepare(OTHER_RATE);
        probe.wait_for("restored rate", 1, is_restored);
        assert!(probe.renders_live(), "the plugin renders again");
        assert!(probe.rebindable(), "the taken rate clears the refusal");
        let reports = probe.invalidations();
        assert_eq!(reports.iter().filter(|e| is_mode_refused(e)).count(), 1, "{reports:?}");
        assert_eq!(reports.iter().filter(|e| is_restored(e)).count(), 1, "{reports:?}");
        // The refused rate and the refused mode: one setting each.
        assert_eq!(probe.refused_settings(), 2, "rate and mode refusals counted");
    }
}

in_both_hostings! {
    a_declined_mode_asked_off_the_main_thread_before_any_pump_is_accepted_and_reported_once,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::RefusesOffline,
    |probe| {
        // Nothing has pumped the plugin yet: the ask returns on its own, in
        // either hosting, and the report comes with the pumps that follow.
        assert!(probe.announce(RenderMode::Offline), "accepted before any pump");
        let refused = probe.wait_for("refused mode", 1, is_mode_refused);
        assert!(
            matches!(refused[0], PluginInvalidation::RenderModeNotApplied { mode: RenderMode::Offline }),
            "{refused:?}"
        );
        let reports = probe.invalidations();
        assert_eq!(reports.iter().filter(|e| is_mode_refused(e)).count(), 1, "{reports:?}");
        assert_eq!(probe.refused_settings(), 1, "the mode counted once");
    }
}

in_both_hostings! {
    a_live_mode_the_plugin_takes_is_applied_without_a_restart,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::Takes,
    |probe| {
        assert!(probe.renders_live(), "the plugin renders at {LOAD_RATE}");
        let activations = probe.activations();

        assert!(probe.announce(RenderMode::Offline), "the plugin takes the mode");
        assert!(probe.announce(RenderMode::Realtime), "and the mode it had");
        // The plugin answers each; nothing is refused or reported, and the
        // plugin keeps rendering as it did.
        for _ in 0..8 {
            assert!(probe.renders_live(), "the plugin renders through the mode");
            assert!(probe.rebindable(), "the plugin runs");
        }
        let reports = probe.invalidations();
        assert!(
            reports.iter().all(|e| !is_refusal(e) && !is_mode_refused(e)),
            "{reports:?}"
        );
        assert_eq!(probe.activations(), activations, "the plugin was not restarted");
    }
}

in_both_hostings! {
    a_plugin_with_no_render_mode_is_never_told_one_and_reports_no_refusal,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::Absent,
    |probe| {
        assert!(probe.renders_live(), "the plugin renders at {LOAD_RATE}");
        let activations = probe.activations();

        // It has no mode to take: the app is told it did not, and the plugin
        // is neither told nor restarted, nor reported refusing a mode it never
        // had, in either hosting.
        assert!(!probe.announce(RenderMode::Offline), "there is no mode to take");
        for _ in 0..8 {
            assert!(probe.renders_live(), "the plugin renders as it did");
            assert!(probe.rebindable(), "the plugin runs");
        }
        let reports = probe.invalidations();
        assert!(
            reports.iter().all(|e| !is_refusal(e) && !is_mode_refused(e)),
            "{reports:?}"
        );
        assert_eq!(probe.activations(), activations, "the plugin was not restarted");
    }
}

in_both_hostings! {
    a_plugin_with_no_automatable_parameter_accepts_an_automation_mode_and_is_told_nothing,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::NoAutomatable,
    |probe| {
        use tutti_plugin_types::AutomationMode;
        let before = probe.indication_calls();
        // CLAP names the level per parameter, so a plugin with the channel and
        // nothing to indicate has nothing to refuse: the handle accepts, in
        // either hosting. The in-process plugin's capture is the plugin's own
        // process; a served plugin's is across the process boundary.
        assert_eq!(probe.handle.set_automation_mode(AutomationMode::Writing), Ok(()));
        probe.idle();
        assert_eq!(probe.indication_calls(), before, "no parameter was told");
    }
}

in_both_hostings! {
    a_plugin_with_a_gui_reports_an_editor_as_it_answered_at_load,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::Takes,
    gui = GuiMode::Embeddable,
    |probe| {
        assert!(probe.handle.has_editor(), "`clap.gui` is present and embeddable");
    }
}

in_both_hostings! {
    a_plugin_without_a_gui_reports_no_editor,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::Takes,
    |probe| {
        assert!(!probe.handle.has_editor(), "`get_extension(\"clap.gui\")` is null");
    }
}

/// The probe's gain parameter (`GAIN_PARAM_ID` in the plugin), in decibels over
/// `-60..=12`.
const GAIN: tutti_units::ParamId = tutti_units::ParamId::new(77);

in_both_hostings! {
    a_read_after_a_write_sees_the_write_before_any_block_applies_it,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::Takes,
    |probe| {
        use crate::param_reads::ParamReads as _;
        use tutti_units::Normalized;
        // No block has run since the write: the plugin holds its own value
        // still, and the read states what the host wrote.
        probe.handle.send_parameter(GAIN, Normalized::of(0.25)).expect("a declared parameter");
        assert_eq!(probe.handle.parameter_value(GAIN), Some(Normalized::of(0.25)));
        probe.handle.send_parameter(GAIN, Normalized::of(0.75)).expect("a declared parameter");
        assert_eq!(
            probe.handle.parameter_value(GAIN),
            Some(Normalized::of(0.75)),
            "the newest write"
        );
    }
}

in_both_hostings! {
    the_plugins_own_text_and_plain_value_answer_alike_in_both_hostings,
    rate = LOAD_RATE,
    refusing = REFUSED_RATE,
    render = Render::Takes,
    |probe| {
        use tutti_fixtures::block_on;
        use tutti_plugin_types::ParamAskError;
        use tutti_units::{Normalized, ParamId};
        let middle = Normalized::of(0.5);
        // The declared range is -60..=12 dB, so the middle is -24 dB, in the
        // plugin's own units, and its text names the parameter and the value.
        assert_eq!(
            block_on(probe.handle.parameter_plain(GAIN, middle)),
            Some(Ok(-24.0))
        );
        assert_eq!(
            block_on(probe.handle.parameter_normalized(GAIN, -24.0)),
            Some(Ok(middle))
        );
        assert_eq!(
            block_on(probe.handle.parameter_text(GAIN, middle)),
            Some(Ok("77:-24.000".to_owned()))
        );
        assert_eq!(
            block_on(probe.handle.parameter_value_from_text(GAIN, "77:-24.000")),
            Some(Ok(middle))
        );
        // A parameter the plugin does not declare has no answer to give.
        let unlisted = ParamId::new(9_999);
        assert_eq!(
            block_on(probe.handle.parameter_plain(unlisted, middle)),
            Some(Err(ParamAskError::Unsupported))
        );
        assert_eq!(
            block_on(probe.handle.parameter_text(unlisted, middle)),
            Some(Err(ParamAskError::Unsupported))
        );
    }
}

/// The node lends the plugin the render's helpers: a plugin that asks for tasks
/// in `process` has each index run exactly once and the request answered `true`.
/// The graph here has no pool, so the helpers are the caller alone
/// ([`tutti_graph_node::CallerOnly`]), a participant count of one. The plugin's
/// counters live in this process's copy of the image, so only the in-process
/// hosting reads them; the served hosting's twin is the server's
/// `a_thread_pool_plugin_has_its_requests_served_here`.
///
/// Spec: tutti.services.pool#1, tutti.services.pool#3, tutti.ext-clap-thread-pool.model#1, tutti.ext-clap-thread-pool.model#2, tutti.ext-clap-thread-pool.hosting#1
#[test]
fn in_process_the_node_serves_a_plugins_requests_on_the_renders_helpers() {
    let _lock = tutti_fixtures::machine_lock();
    let image = ClapProbe::open(
        &tutti_fixtures::cdylib("tutti_clap_test_plugin", "tutti-clap-test-plugin"),
        tutti_fixtures::clap_probe(),
    );
    // Read once, when the plugin loads.
    image.set_thread_pool_tasks(8);
    let mut probe = HostedProbe::load(
        Hosting::InProcess,
        LOAD_RATE,
        REFUSED_RATE,
        Render::Takes,
        GuiMode::Absent,
    );
    assert!(probe.renders_live(), "the plugin renders at {LOAD_RATE}");
    image.set_thread_pool_tasks(0);
    let cap = image.thread_pool_capture();
    assert!(cap.requests >= 2, "{cap:?}");
    assert_eq!(
        (cap.accepted, cap.refused, cap.accepted_incomplete),
        (cap.requests, 0, 0),
        "{cap:?}"
    );
    probe.dropped();
}
