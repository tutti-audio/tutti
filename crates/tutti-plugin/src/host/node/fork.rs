//! Forking a hosted plugin **by state transfer**: a fresh instance of the same
//! plugin, handed the live instance's saved state. The graph's export
//! (`tutti_graph::Editor::fork`) needs this to render a graph holding a
//! plugin offline.
//!
//! # Why not a copy of the node
//!
//! A [`PluginClient`]'s audio *is* another process, reached through one
//! bridge: a copy of the node would drive the live plugin from the render
//! thread — two callers interleaving blocks into one instance's state. So the
//! node is not `Clone`, and a bound client hands the editor its **own**
//! [`ForkSource`] through [`IntoNode`](tutti_graph::IntoNode) instead.
//!
//! # What a fork is
//!
//! [`PluginClient::fork_instance`], which the fork source calls:
//!
//! 1. **Ask the live instance for its state** — its current preset (when it
//!    lists any) and its saved state, queued on the live bridge's control
//!    lane as two answers, and the render mode it runs in. Nothing else
//!    of the live instance is touched: no reset, no rate change, no block.
//!    The asks are queued and not waited for: the build awaits them, preset
//!    first. It is not free, though: the save runs on the live bridge thread, which
//!    queues the live instance's blocks behind it for as long as the plugin
//!    takes to serialise — the same stall a project
//!    save causes. (Blocks it misses meanwhile read as silence, as for any
//!    late reply.)
//!
//!    **The writes no block has applied** (what the save states as pending)
//!    are written to the fork after the state loads, so its first block
//!    applies them: an undriven live graph forks the same, and nothing waits
//!    for a block.
//!
//!    **Every change the host makes after the gather stays out of the fork.**
//!    The host's parameter writes travel the audio lane, which is not ordered
//!    against the control lane's save, so from the gather until the save's answer
//!    arrives (or is lost) the bridge holds them: the lane sends none, they stay
//!    owed in their slots, and the first block or flush after the hold ends sends
//!    them to the live plugin (`AudioBridge::save_state`). A preset or state load
//!    queued after the gather is behind the save on the control lane. The writes
//!    made before the gather are stated beside the state as pending. What
//!    **the plugin changes itself** (its own editor, an internal timer) between the
//!    gather and the server's save can be in the state of a served fork: the
//!    process boundary forces it, since the save runs in the server after the
//!    gather returns; an in-process fork saves at the gather.
//!
//!    **Whether a parameter set before the gather is in the state depends
//!    on the write reaching the plugin, not on the fork.** A write already
//!    delivered to the plugin before the gather is in the save (for CLAP, the
//!    reference probe, verified by `clap_fork.rs`). A write made before the
//!    gather and not yet applied is not in the state: the save states it as
//!    pending beside the state and it is re-sent to the fork after the state
//!    loads, so the fork ends with the value the gather read. The save's hold
//!    keeps the lane's flush from sending writes. A write is undelivered, and
//!    so stated pending, when:
//!    - `set_parameter` is fire-and-forget, and a write refused by a full
//!      command queue is dropped: neither the live plugin nor the state
//!      ever has it;
//!    - CLAP never flushes a `REQUIRES_PROCESS` parameter while the plugin is
//!      active (it can only arrive through a process call, so a flush keeps
//!      it for the next block), so until a block delivers it the state is the
//!      old value;
//!    - VST3's host write goes to the edit controller, and a component whose
//!      `getState` does not reflect controller-side values saves without it
//!      until the processor has seen the change.
//!
//!    A host that needs a value in the fork sets it through the path the
//!    plugin processes (automation), or renders a block before forking.
//! 2. **Load a fresh instance** of the same file with the same bridge
//!    settings in a **new `plugin-server` process**, on a socket of its own.
//!    A server hosts exactly one plugin (`LoadPlugin` replaces whatever it
//!    held), so a second instance in the live server is not something the
//!    architecture offers; and a process of its own is what a render worker
//!    wants anyway — the fork's crash cannot take the live plugin down, and
//!    its CPU is not spent on the live server's audio thread. It is launched
//!    at the live node's rate; the editor then prepares it at the fork's
//!    rate, which reaches the new server as a rate change.
//! 3. **Restore the state.** The launch names the live instance's plugin id, so a
//!    file that now holds another plugin refuses there. The server loaded the state
//!    and activated the plugin at launch; a current preset then goes in over
//!    the active plugin, and the state again after it (`ForkState::restore`,
//!    which the in-process fork runs before activation). Parameters come
//!    with it: the state is the format's own save/load (CLAP `clap.state`,
//!    VST3 `getState`/`setState`, AU class info), which is what a project
//!    save restores parameters from.
//! 4. **Give it the live node's meter and a reader of its tempo map**
//!    (a clone, registered at the gather: the tempo the plugin is told is
//!    the project's map, live or offline). Everything else it reads comes
//!    from its own graph: the transport from its `Env` (for an offline
//!    fork, the render's), and parameter automation, chords and
//!    scales and MIDI from the graph's event edges, whose nodes fork
//!    themselves: an exported instrument plays the clip node that feeds it.
//!    Just before the state, step 1 also reads **what the live node has
//!    delivered** per parameter (`param_delivery`'s record), and step 5
//!    seeds the fork's delivery with it. The node sends changes only, so a
//!    host value the live plugin was sent once and then edited away from in
//!    its own editor is never re-sent live; seeded, the fork does not send
//!    it either, and the export renders what playback plays.
//! 5. **Bind it**, tell it [`RenderMode::Offline`](tutti_plugin_types::RenderMode) when
//!    it renders offline (a fork the graph names offline, or a live fork of a
//!    plugin that ran offline) and drop its host clock then, so the plugin is
//!    told no `systemTime`: no clock relates to a render that runs at its own
//!    speed. A fork, offline or live, is **watched** (`Ipc::watch`, before the
//!    plugin is activated): its `prepare` (`IpcProcessor::retune_live`) settles the
//!    server's queued rate and mode changes and records the latency its graph
//!    is compiled against. **The wait for each chunk is the node's, not the
//!    plugin's:** the fork's node is handed the switch of its pipeline's wait
//!    (`WaitSwitch`), and its `Node::prepare` sets it from the graph's
//!    `RenderMode` on every prepare, with or without the Processor in hand,
//!    armed for an offline graph and disarmed for any other. It is the only
//!    source of the wait, so a render mode told to the plugin (by the build
//!    or through the handle) never makes the audio thread of a realtime graph
//!    wait, and a re-prepare in the other mode switches it at once. The live
//!    pipeline never waits, which on a render worker would turn every chunk
//!    the subprocess had not finished yet into silence.
//!
//! Any failure is a [`PluginForkError`] naming the step, and the fresh
//! instance (if one started) is dropped with it, which kills and reaps its
//! process. Through the graph it is `ForkError::Source { key, cause }`, the
//! cause downcastable to `PluginForkError`. There is no fallback.
//!
//! # Threads
//!
//! Through the graph's split fork (`Editor::fork_gather`, then
//! `PendingFork::build`) the steps divide where the slow part starts. The
//! **gather**, on the control thread at the moment of the fork, queues step 1's
//! two asks (one command on the control lane, so nothing is handled between
//! them) and reads the live node's rate, meter, delivery and sources:
//! everything the fork takes of the live node, so a meter installed after it
//! does not reach the fork. No host change made after the gather reaches the
//! saved state (the hold in step 1); the writes pending at the gather are
//! re-sent after the state loads, so those end as the gather read them. The
//! gather never waits
//! for a reply. The **deferred build** (`ForkBuild::deferred`) reads nothing live and
//! may run on any thread (a compute pool, say), so the frame the export starts
//! in does not wait for it: it awaits the two answers (up to
//! `Timeouts::state` for the save), then runs steps 2 to 5 (the `plugin-server`
//! launch and the state load, half a second or more).
//! [`PluginClient::fork_instance`] blocks on the calling thread for the
//! gather and the whole build.
//!
//! # When the fork fails while rendering
//!
//! The fork's server can die, or hang, mid-render. `process` cannot say so,
//! and silence is a valid output, so every fork carries a [`ForkWatch`]
//! ([`PluginClient::fork_health`], and through the graph the
//! `tutti_graph::ForkHealth` probe `Editor::fork_health` reads):
//! `ForkFaultKind::Crashed` when the fork's bridge has latched a crash,
//! `ForkFaultKind::TimedOut` when a block missed its budget
//! (`Timeouts::call`), the cause a [`PluginRenderFault`]. After
//! the first miss an offline fork stops waiting, so a hung server costs one
//! budget, not one per block. A renderer checks the probe after rendering
//! and reports the render as failed (tutti-export: `Error::ForkFailed`).
//!
//! # What a fork does not have
//!
//! - **Live MIDI.** What a keyboard sends reaches the live graph's queue
//!   node, whose fork is silent.
//! - **Running state.** Voices, delay lines, a reverb's tail: the state blob
//!   is what a plugin saves for a project, not a snapshot of its DSP. A fork
//!   starts silent, as every fork does.
//! - **A fork of its own.** The node the fork source builds is inserted
//!   without one, like every forked node.
//!
//! An in-process plugin (`PluginNode` over an `InProcess` format) forks by state
//! transfer too, into a second instance in this process from the same
//! library (`tutti-plugin-host`'s `fork` module).

use std::sync::{Arc, Weak};

use tutti_graph::{ForkBuild, ForkCause, ForkFaultKind, ForkHealth, ForkSource, Forked};
use tutti_units::{Latency, SampleRate};

use super::{Bound, PluginClient, Unbound};
use tutti_plugin_host::{ForkState, ForkedSources, PluginControls};
use tutti_plugin_ipc::{
    DuplicateAsks, LaunchSpec, Launched, OfflineWait, PluginBridge, PluginRenderFault,
};
use tutti_plugin_types::{Answer, Features, PluginState, PresetError, PresetId, RenderMode};
use tutti_plugin_types::{PluginFailure, PluginForkError, StateError, StateUse};

/// Whether a forked instance has failed while rendering: its
/// `tutti_graph::ForkHealth` probe. See "When the fork fails while
/// rendering" in the module docs.
pub(super) struct ForkWatch {
    /// The fork's controls: the latency it declares now.
    controls: PluginControls,
    /// What the fork's pipeline waits on and latches into (shared with it),
    /// and the latency its graph was compiled against (`OfflineWait::plan`,
    /// recorded by the node's `prepare` once the plugin has settled).
    wait: Arc<OfflineWait>,
}

impl ForkWatch {
    /// The fork's latency, if it moved since the plan was recorded: `(planned,
    /// now)`.
    fn latency_moved(&self) -> Option<(Latency, Latency)> {
        let planned = Latency::new(self.wait.planned()?);
        let now = self.controls.declared_latency();
        (now != planned).then_some((planned, now))
    }
}

impl ForkHealth for ForkWatch {
    /// A timeout first if one was latched (it happened before anything the
    /// bridge noticed later), then a dead process or a crash the bridge
    /// latched, then a latency that moved after the fork's graph was compiled
    /// (`Failed`: the render ran, misaligned).
    fn fault(&self) -> Option<(ForkFaultKind, ForkCause)> {
        if self.wait.gave_up() {
            let cause = PluginRenderFault::TimedOut {
                budget: self.wait.budget(),
            };
            return Some((ForkFaultKind::TimedOut, ForkCause::new(cause)));
        }
        let crashed = |cause: PluginFailure| {
            let cause = PluginRenderFault::Crashed { cause };
            (ForkFaultKind::Crashed, ForkCause::new(cause))
        };
        if self.wait.server_died() {
            return self.wait.death().map(crashed);
        }
        if let Some(refusal) = self.wait.refusal() {
            let cause = PluginRenderFault::RateRefused(refusal);
            return Some((ForkFaultKind::Failed, ForkCause::new(cause)));
        }
        self.latency_moved().map(|(planned, now)| {
            let cause = PluginRenderFault::LatencyChanged { planned, now };
            (ForkFaultKind::Failed, ForkCause::new(cause))
        })
    }
}

/// A plugin node's [`ForkSource`], and what [`PluginClient::fork_instance`]
/// runs: everything a fork needs from the live node, and nothing that keeps
/// it alive, so a source held by an editor does not outlive the plugin it
/// forks.
#[derive(Clone)]
pub(crate) struct ServedFork {
    /// The live bridge — asked for the state, nothing else. Weak: once every
    /// node and handle on the live instance is gone, a fork answers
    /// [`PluginForkError::LiveGone`] at once instead of queueing a save on a
    /// bridge with no process behind it.
    bridge: Weak<PluginBridge>,
    /// Where the live instance came from, which the fresh one is launched
    /// from again.
    origin: LaunchSpec,
    /// What the live plugin can do: whether it has presets to carry across.
    features: Features,
    /// The live node's controls: its installed sources and its rate.
    controls: PluginControls,
    /// The live node's reader of the project's tempo map. A fork lends the
    /// same map (the project's, live or offline), through a reader cloned from
    /// this one at the gather, on the control thread, where a registration
    /// may allocate.
    tempo: tutti_timeline::TempoReader,
    /// The live node's controller map, whose app entries the fork carries.
    midi_map: tutti_plugin_host::MidiMapSlot,
    /// The live plugin's lifecycle, which the render mode it runs in is read
    /// from.
    live: tutti_plugin_host::LiveView<tutti_plugin_ipc::Ipc>,
}

impl ServedFork {
    pub(crate) fn of(client: &PluginClient<Bound>) -> Self {
        Self::reading(client, client.state.tempo.clone())
    }

    /// A source over any client, its fork lending the map through `tempo`.
    fn reading<S>(client: &PluginClient<S>, tempo: tutti_timeline::TempoReader) -> Self {
        Self {
            tempo,
            bridge: Arc::downgrade(&client.bridge),
            origin: client.origin.clone(),
            features: client.loaded.features,
            controls: client.controls.clone(),
            midi_map: client.midi_map.clone(),
            live: client.live.clone(),
        }
    }

    /// The five steps in the module docs, in order: the gather, then the build,
    /// blocking this thread for both.
    fn instance(&self, mode: RenderMode) -> Result<PluginClient<Bound>, PluginForkError> {
        self.capture(mode)?.build()
    }

    /// Step 1's asks, queued, and everything else the fork reads of the live
    /// node: what the gather takes on the control thread ("Threads" in the
    /// module docs). Never waits for a reply.
    fn capture(&self, mode: RenderMode) -> Result<Capture, PluginForkError> {
        // Upgraded for the asks and dropped straight after: the fork holds no
        // strong reference, and a live node torn down before this call is
        // `LiveGone`.
        let live = self.bridge.upgrade().ok_or(PluginForkError::LiveGone)?;
        // A plugin known dead at the call refuses here, by name, so no bounce
        // starts over it; one that dies after the gather fails at the build.
        if live.audio().is_crashed() {
            return Err(PluginForkError::SaveState(StateError::PluginCrashed));
        }
        // What the live node has delivered, read *before* the save is queued.
        // Each value the record shows was stored (`Release`) after its chunk's
        // `Process` command was pushed, and is read here with `Acquire`, so
        // that push happens before the `SaveState` pushed below and the
        // bridge's FIFO delivers it first: every value read is in the state.
        // A value delivered in between is in the state too and is re-sent to
        // the fork once, harmlessly. Read after, a value delivered in between
        // would be recorded as the fork's though its state predates it.
        let delivered = self.controls.delivered();
        // The current-preset ask (a plugin with no presets has none to carry,
        // and would refuse the current one's id) and the save are one command on
        // the control lane, so nothing another thread queues is handled between
        // them. The hold begins before the flush is requested, so the lane
        // sends no writes for this save. The save states, as pending beside the
        // state, the writes no block had applied at the gather. It holds every
        // host write made after this call out of the plugin until its answer
        // arrives or is lost.
        let DuplicateAsks { preset, state } = live
            .audio()
            .duplicate_asks(self.features.contains(Features::PRESET_LOAD));
        let live_mode = self.live.render_mode().ok_or(PluginForkError::LiveGone)?;
        drop(live);
        Ok(Capture {
            preset,
            state,
            live_mode,
            delivered,
            origin: self.origin.clone(),
            sample_rate: self.controls.sample_rate(),
            sources: self.controls.sources_now(),
            tempo: self.tempo.clone(),
            midi_map: self.midi_map.app(),
            mode,
        })
    }
}

/// What a plugin fork's gather read of the live node: the two asks it queued
/// (the live plugin's preset and saved state), its rate and sources at that
/// moment, and what to load. The build awaits the asks and builds the fork from
/// this alone, on any thread, so it reads nothing of the live node itself. No
/// host write made after the gather reaches the saved state (the hold); the
/// writes pending at the gather are stated beside the state, and only the
/// plugin's own changes can reach it after the gather.
struct Capture {
    /// The live plugin's current-preset ask, queued first; `None` for a plugin
    /// with no preset loading.
    preset: Option<Answer<Result<Option<PresetId>, PresetError>>>,
    /// The live plugin's saved state with the writes no block had applied,
    /// queued after the preset ask.
    state: Answer<Result<PluginState, StateError>>,
    /// The render mode the live plugin runs in.
    live_mode: RenderMode,
    /// What the live node had delivered per parameter when the state was
    /// saved: the fork's delivery is seeded with it, so a host value the
    /// live plugin holds unchanged (under an edit made in its editor, say)
    /// is not sent to the fork either, and the export renders what live
    /// playback plays.
    delivered: Vec<(tutti_units::ParamId, f64)>,
    origin: LaunchSpec,
    /// The live node's rate, which the fresh instance is launched at.
    sample_rate: SampleRate,
    sources: ForkedSources,
    /// A reader of the project's tempo map of the fork's own, registered at
    /// the gather.
    tempo: tutti_timeline::TempoReader,
    /// The live node's app controller entries at the gather, which the fork's own
    /// plugin is handed and answers for.
    midi_map: Option<Vec<tutti_plugin_types::MidiAssignment>>,
    /// The render mode the fork's graph is built for (`ForkSource::fork`'s):
    /// an offline graph's fork is told offline at build.
    mode: RenderMode,
}

impl Capture {
    /// Awaits the two asks, preset then state: the live plugin's preset and
    /// saved state as a [`ForkState`], and the writes the state may not hold. Blocks the calling
    /// thread, which is the build's, never the control thread.
    fn snapshot(
        &mut self,
    ) -> Result<
        (
            ForkState,
            Vec<(tutti_units::ParamId, tutti_units::Normalized)>,
        ),
        PluginForkError,
    > {
        // A request cancelled before the plugin answered is a plugin that is
        // gone.
        let preset = match self.preset.take() {
            Some(ask) => futures_lite::future::block_on(ask)
                .unwrap_or(Err(PresetError::Lost))
                .map_err(PluginForkError::CurrentPreset)?,
            None => None,
        };
        let state = futures_lite::future::block_on(&mut self.state)
            .unwrap_or(Err(StateError::PluginCrashed))
            .map_err(PluginForkError::SaveState)?;
        // The writes the state may not hold (the host's no block has applied and
        // the server's own control's), stated beside it: the fork is written
        // them after it loads.
        Ok((
            ForkState::new(preset, state.bytes, self.live_mode),
            state.pending,
        ))
    }

    /// Awaits the asks, then steps 2 to 5 of the module docs: the slow part (a
    /// `plugin-server` launch and a state load), free to run off the control
    /// thread.
    fn build(mut self) -> Result<PluginClient<Bound>, PluginForkError> {
        let (snapshot, pending) = self.snapshot()?;
        let path = self.origin.origin.path().to_path_buf();
        // The state goes in with the launch: the server restores it and then
        // activates the plugin, so a plugin may take its mode from the state
        // at activation. A command sent after the launch arrives after that
        // activation.
        let Launched { mut ipc, restored } = self
            .origin
            .reopen(self.sample_rate, Some(snapshot.state()))
            .map_err(|source| PluginForkError::Load {
                path: path.clone(),
                source,
            })?;
        if let Some(Err(error)) = restored {
            return Err(PluginForkError::LoadState(error));
        }
        // A current preset goes in over it, in `ForkState::restore`'s order
        // (the preset, then the state, which is the live plugin's now). The
        // wire's load request carries no preset, so this runs after the
        // server's activation.
        if snapshot.has_preset() {
            snapshot
                .restore(
                    &mut ipc,
                    |ipc, preset| ipc.load_preset(preset),
                    |ipc, state| ipc.load_state(state, StateUse::Duplicate),
                )
                .map_err(PluginForkError::LoadState)?;
        }

        // Watched before it is activated: a `prepare` settles and records the
        // plan. The wait for each chunk is the node's: its switch goes to the
        // node below, and the node's `prepare` is its only writer.
        let (wait, switch) = ipc.watch();
        let mut fork = PluginClient::over(ipc).map_err(|source| PluginForkError::Load {
            path: path.clone(),
            source,
        })?;
        self.sources.install(&fork.controls);
        fork.fork_watch = Some(Arc::new(ForkWatch {
            controls: fork.controls.clone(),
            wait,
        }));
        fork.state.client.seed_delivery(&self.delivered);
        // The writes the live plugin had not applied are the fork's wanted
        // values too: its first block applies them over the state it was
        // loaded with, and an undriven live graph forks the same. An id the
        // fork's plugin does not declare was refused at its load too. The fork is
        // its own plugin with its own counts, and a refusal here is the
        // `ParamWriteError` the live plugin's write already answered its app.
        for &(id, value) in &pending {
            let _ =
                tutti_plugin_types::ParameterCalls::set_parameter_value(&fork.served, id, value);
        }
        // Handed to the fork's own plugin, which answers for itself.
        if let Some(app) = &self.midi_map {
            let served = fork.served.clone();
            fork.state
                .client
                .midi_map()
                .hand_app(app, |app| served.hand_app_midi_map(app));
        }
        fork.state.client.adopt_wait_switch(switch);
        if snapshot.offline(self.mode) {
            // Advisory: a plugin without the concept keeps rendering as it
            // would live, which is not an error (`Features::RENDER_MODE`).
            let served = fork.served.clone();
            let _ = fork.live.announce_render_mode(RenderMode::Offline, |mode| {
                tutti_plugin_types::OutOfProcessCalls::tell_render_mode(&served, mode)
            });
            // Not pinned end to end here: the out-of-process reference
            // plugin is CLAP, which has no system-time field. The in-process
            // VST2 fork drops its clock the same way, and
            // `vst2_in_process_fork`'s `a_fork_reads_its_transport_from_the_render`
            // pins that.
            fork.state.client.go_offline();
        }
        Ok(fork.bind(self.tempo))
    }
}

/// The fork as the graph inserts it: boxed bare, so it carries no fork
/// source of its own, with its health probe.
fn forked(fork: PluginClient<Bound>) -> Forked {
    let health = fork.fork_health();
    let forked = Forked::new(fork.state.node);
    match health {
        Some(health) => forked.health(health),
        None => forked,
    }
}

impl ForkSource for ServedFork {
    fn fork(&self, mode: RenderMode) -> Result<Forked, ForkCause> {
        self.instance(mode).map(forked).map_err(ForkCause::new)
    }

    /// The live instance's state and preset are asked for here and its rate
    /// and meter read, at the gather, which never waits for a reply; the
    /// answers are awaited by the build, with the `plugin-server` launch and
    /// the state load (half a second or more), on whichever thread runs it.
    fn gather(&self, mode: RenderMode) -> Result<ForkBuild, ForkCause> {
        let capture = self.capture(mode).map_err(ForkCause::new)?;
        Ok(ForkBuild::deferred(move || {
            capture.build().map(forked).map_err(ForkCause::new)
        }))
    }
}

impl PluginClient<Unbound> {
    /// [`PluginClient::fork_instance`] of a client that is not bound: the fork
    /// is bound to `tempo`, the project's tempo map, since an unbound client
    /// has no reader to clone. The fork is a bound node.
    ///
    /// # Errors
    ///
    /// As [`PluginClient::fork_instance`].
    pub fn fork_instance(
        &self,
        tempo: tutti_timeline::TempoReader,
    ) -> Result<PluginClient<Bound>, PluginForkError> {
        ServedFork::reading(self, tempo).instance(RenderMode::Realtime)
    }
}

impl PluginClient<Bound> {
    /// Creates a fresh instance of this plugin carrying this one's saved state,
    /// bound and ready to insert.
    ///
    /// This is a fork by state transfer. It blocks the calling thread for the
    /// whole job the graph's fork build runs on its own thread: the live
    /// instance's answers, a subprocess launch and two state transfers (half a
    /// second or more).
    ///
    /// The fork's per-chunk wait is its graph's: its node's `prepare` arms it
    /// for a graph prepared [`RenderMode::Offline`] and disarms it for any
    /// other, so a fork never blocks the audio thread of a realtime graph, and
    /// nothing told to the plugin changes that. The plugin's own render mode is
    /// the live plugin's (a plugin that ran offline is told offline), and the
    /// fork's `prepare` tells it the graph's like any node's. The fork reads
    /// the transport from the `Env` of the graph it is rendered in. A fork does not carry live MIDI or running
    /// DSP state (voices, delay lines, a reverb's tail): the state is what the
    /// plugin saves for a project, so a fork starts silent.
    ///
    /// This instance is only asked for its state. What the fork renders, and
    /// any parameter changed on either afterwards, does not reach the other.
    ///
    /// Inserting a bound `PluginClient` into a graph ([`IntoNode`](tutti_graph::IntoNode)) hands the
    /// editor a fork source that calls this, so `Editor::fork` forks a graph
    /// holding a plugin.
    ///
    /// # Errors
    ///
    /// Returns a [`PluginForkError`] naming the step that failed: the live
    /// instance is gone or would not save its state, the new instance failed
    /// to load, it turned out to be a different plugin, or it refused the
    /// state. A partly started fork is shut down before this returns.
    pub fn fork_instance(&self) -> Result<PluginClient<Bound>, PluginForkError> {
        ServedFork::of(self).instance(RenderMode::Realtime)
    }

    /// On a fork ([`fork_instance`](Self::fork_instance)): the probe that
    /// says whether it has failed while rendering — crashed, or timed out and
    /// now rendering silence (the cause is a [`PluginRenderFault`]). `None`
    /// on an instance that is not a fork. Check it after rendering; see
    /// "When the fork fails while rendering" in the `fork` module docs.
    pub fn fork_health(&self) -> Option<Arc<dyn ForkHealth>> {
        self.fork_watch
            .as_ref()
            .map(|w| Arc::clone(w) as Arc<dyn ForkHealth>)
    }
}

#[cfg(test)]
mod tests {
    use super::super::mock_server::PARAMS;
    use super::super::mock_server::{
        PRESET, STATE, Said, decode_held, rig, rig_control_held, rig_control_stalling, tempo,
    };
    use super::*;
    use std::time::Duration;
    use tutti_plugin_ipc::ControlRequest;
    use tutti_plugin_ipc::{IpcConfig, ServerWatch};
    use tutti_plugin_types::PluginTail;
    use tutti_plugin_types::{PluginFormat, PluginRef, PresetId};
    use tutti_units::ParamId;
    use tutti_units::{SampleRate, Samples};

    /// A fork's health reports a latency that moved after its graph was
    /// compiled — `Failed`, with `PluginRenderFault::LatencyChanged` naming
    /// both figures — and nothing before `plan` or while the figure holds.
    #[test]
    fn a_latency_moved_after_the_plan_is_a_fault() {
        let (controls, reports) =
            PluginControls::new(Samples::new(137), PluginTail::default(), SampleRate::SR_48K);
        let (wait, _switch) =
            OfflineWait::new(Duration::from_secs(1), Arc::new(ServerWatch::new()));
        let watch = ForkWatch {
            controls: controls.clone(),
            wait: Arc::new(wait),
        };
        assert!(watch.fault().is_none(), "not planned yet");
        controls.set_pipeline(Samples::new(64));
        watch.wait.plan(controls.declared_latency().samples());
        assert!(watch.fault().is_none(), "the plan holds");
        // The plugin reports a new latency, as the bridge listener hands it over.
        reports.take_report(&tutti_plugin_types::PluginInvalidation::Latency {
            samples: Samples::new(161),
        });
        let (kind, cause) = watch.fault().expect("the latency moved");
        assert_eq!(kind, ForkFaultKind::Failed);
        match cause.downcast_ref::<PluginRenderFault>() {
            Some(PluginRenderFault::LatencyChanged { planned, now }) => {
                assert_eq!(planned.samples(), Samples::new(137 + 64));
                assert_eq!(now.samples(), Samples::new(161 + 64));
            }
            other => panic!("expected LatencyChanged, got {other:?}"),
        }
    }

    /// A source over a live mock-served plugin, which lists presets, under the
    /// lifecycle a node holds; the client and the server's threads live as long
    /// as the source is used.
    fn source_over(
        rig: super::super::mock_server::Rig,
    ) -> (
        ServedFork,
        tutti_plugin_host::InProcessClient<tutti_plugin_ipc::Ipc>,
        super::super::mock_server::Threads,
    ) {
        let wired = wired_over(rig);
        (wired.source, wired.client, wired.threads)
    }

    /// A [`source_over`] with what the hold's test reads: what the server was
    /// sent, and the controller that ticks the host's writes out.
    struct Wired {
        source: ServedFork,
        client: tutti_plugin_host::InProcessClient<tutti_plugin_ipc::Ipc>,
        threads: super::super::mock_server::Threads,
        record: super::super::mock_server::Record,
        controller: tutti_plugin_ipc::IpcController,
    }

    fn wired_over(rig: super::super::mock_server::Rig) -> Wired {
        let origin = LaunchSpec {
            config: IpcConfig::new(),
            origin: PluginRef::file("test.vst3"),
            format: PluginFormat::Vst3,
            load_editor: None,
            executor: tutti_platform::Executor::new().downgrade(),
        };
        let (controls, _) =
            PluginControls::new(Samples::new(0), PluginTail::default(), SampleRate::SR_48K);
        let seen = Arc::clone(&rig.seen);
        let (ipc, _record, threads) = super::super::mock_server::served(rig);
        let controller = ipc.controller();
        let (bridge, descriptor, loaded) = (
            Arc::clone(ipc.bridge()),
            ipc.descriptor().clone(),
            ipc.loaded().clone(),
        );
        let prepare = tutti_plugin_types::Prepare::new(
            SampleRate::SR_48K,
            tutti_plugin_types::MaxBlock::of(Samples::new(ipc.ceiling())),
        );
        let activation = ipc
            .activate_anywhere(prepare)
            .unwrap_or_else(|_| panic!("the mock activates"));
        let client = tutti_plugin_host::client_over::<tutti_plugin_ipc::Ipc, f32>(
            activation,
            prepare,
            descriptor,
            &loaded,
            [],
            0,
            None,
        )
        .expect("a client over the activated mock");
        let source = ServedFork {
            bridge: Arc::downgrade(&bridge),
            origin,
            features: Features::PRESET_LOAD,
            controls,
            tempo: tempo(4.0),
            midi_map: tutti_plugin_host::MidiMapSlot::new(&Default::default()),
            live: client.live_view(),
        };
        Wired {
            source,
            client,
            threads,
            record: seen,
            controller,
        }
    }

    /// What a fork's build restores a fresh plugin with: its preset id (when it
    /// loads one) and its state bytes.
    fn restored_from(snapshot: ForkState) -> (Option<PresetId>, Vec<u8>) {
        let mut seen = (None, Vec::new());
        snapshot
            .restore(
                &mut seen,
                |seen, id| {
                    seen.0 = Some(id.clone());
                    Ok(())
                },
                |seen, state| {
                    seen.1 = state.to_vec();
                    Ok(())
                },
            )
            .expect("the recorder accepts both");
        seen
    }

    /// What a capture's build restores a fresh plugin with, once the asks are
    /// answered.
    fn restored_with(capture: &mut Capture) -> (Option<PresetId>, Vec<u8>) {
        restored_from(capture.snapshot().expect("the asks are answered").0)
    }

    /// Whether an answer has no value yet.
    fn is_pending<T>(answer: &mut Answer<T>) -> bool {
        futures_lite::future::block_on(futures_lite::future::poll_once(answer)).is_none()
    }

    /// Whether a capture's build tells the fork's plugin offline.
    fn builds_offline(mut capture: Capture) -> bool {
        let snapshot = capture.snapshot().expect("the asks are answered").0;
        snapshot.offline(capture.mode)
    }

    /// A fork of an out-of-process plugin with preset P loaded carries P, and its
    /// saved state: the preset is asked of the live plugin at the gather and
    /// awaited by the build.
    #[test]
    fn a_served_forks_capture_carries_the_live_preset() {
        let (source, _client, _threads) = source_over(rig());
        let mut capture = source.capture(RenderMode::Realtime).expect("captures");
        let (preset, state) = restored_with(&mut capture);
        assert_eq!(preset, Some(PresetId::Number(PRESET)));
        assert_eq!(state, STATE);
    }

    /// A plugin that cannot load presets has none to carry, whatever it
    /// reports as current.
    #[test]
    fn a_plugin_without_preset_loading_forks_without_a_preset() {
        let (mut source, _client, _threads) = source_over(rig());
        source.features = Features::empty();
        let mut capture = source.capture(RenderMode::Realtime).expect("captures");
        assert_eq!(restored_with(&mut capture).0, None);
    }

    /// A live fork of an out-of-process plugin in render mode M is in M: offline when
    /// the live plugin was told offline, realtime when it was told nothing,
    /// and an offline fork is offline either way.
    #[test]
    fn a_served_live_fork_keeps_the_live_render_mode() {
        let (source, client, _threads) = source_over(rig());
        let rig_bridge = source.bridge.upgrade().expect("the bridge lives");
        let live = source.capture(RenderMode::Realtime).expect("captures");
        assert!(!builds_offline(live), "told nothing: realtime");
        let offline = source.capture(RenderMode::Offline).expect("captures");
        assert!(builds_offline(offline));

        let rebinder = client.rebinder(tempo(4.0));
        // What the server answers reaches the lifecycle at a pump.
        let told = |mode| {
            assert!(
                client
                    .live_view()
                    .announce_render_mode(mode, |mode| rig_bridge.audio().set_render_mode(mode))
            );
            tutti_fixtures::wait_until(
                "the server's answer to reach the lifecycle",
                Duration::from_secs(60),
                || {
                    rebinder.tick(tutti_fixtures::main_thread());
                    source.live.render_mode() == Some(mode)
                },
            );
        };
        told(RenderMode::Offline);
        let live = source.capture(RenderMode::Realtime).expect("captures");
        assert!(builds_offline(live), "told offline: offline");

        told(RenderMode::Realtime);
        let live = source.capture(RenderMode::Realtime).expect("captures");
        assert!(!builds_offline(live), "told realtime again");
    }

    /// **The gather queues the asks and never waits for a reply.** With a server
    /// that answers neither the preset nor the state request, the gather
    /// returns and both answers are pending; once the link is gone the build
    /// fails by name: the preset ask, asked first, is the lost one, and a plugin
    /// with no preset loading loses its save.
    #[test]
    fn a_gather_returns_before_any_reply_and_a_lost_link_fails_the_build_by_name() {
        let lost_build = |features: Features| {
            let (release, held) = std::sync::mpsc::channel();
            let (mut source, _client, _threads) = source_over(rig_control_held(held));
            source.features = features;
            // The gather runs on a thread so that a gather that waited fails at a
            // generous guard instead of hanging the suite.
            let (gathered, capture) = std::sync::mpsc::channel();
            let gathering = source.clone();
            std::thread::spawn(move || {
                let _ = gathered.send(gathering.capture(RenderMode::Realtime));
            });
            let mut capture = capture
                .recv_timeout(Duration::from_secs(60))
                .expect("the gather returned without a reply")
                .expect("captures");
            assert!(
                is_pending(&mut capture.state),
                "the state ask has no reply yet"
            );
            if let Some(ask) = capture.preset.as_mut() {
                assert!(is_pending(ask), "the preset ask has no reply yet");
            }
            drop(release);
            capture.snapshot().expect_err("the link closed unanswered")
        };
        assert!(matches!(
            lost_build(Features::PRESET_LOAD),
            PluginForkError::CurrentPreset(PresetError::Lost)
        ));
        assert!(matches!(
            lost_build(Features::empty()),
            PluginForkError::SaveState(StateError::PluginCrashed)
        ));
    }

    /// A gather over a bridge that has already crashed is refused at the gather
    /// with the named error: no ask is queued and no bounce starts.
    #[test]
    fn a_gather_on_a_crashed_bridge_is_refused_at_the_gather() {
        let wired = wired_over(rig());
        tutti_plugin_types::Health::terminate(
            &wired.controller,
            tutti_plugin_types::TerminationReason::Hung {
                blocks: 1,
                held: Duration::from_secs(1),
            },
        );
        assert!(matches!(
            wired.source.capture(RenderMode::Realtime),
            Err(PluginForkError::SaveState(StateError::PluginCrashed))
        ));
    }

    /// The writes the live mock plugin was last sent in a flush, by parameter.
    fn flushed_writes(record: &super::super::mock_server::Record) -> Vec<(ParamId, f64)> {
        let record = record.lock();
        let Some(super::super::mock_server::Said::Audio(
            tutti_plugin_ipc::AudioRequest::ApplyParameters { param_changes, .. },
        )) = record.iter().rev().find(|said| {
            matches!(
                said,
                super::super::mock_server::Said::Audio(
                    tutti_plugin_ipc::AudioRequest::ApplyParameters { .. }
                )
            )
        })
        else {
            return Vec::new();
        };
        let mut sent: Vec<_> = param_changes
            .queues
            .iter()
            .filter_map(|queue| Some((queue.param_id, queue.points.last()?.value.get())))
            .collect();
        sent.sort_by_key(|(id, _)| *id);
        sent
    }

    /// How many flush requests (`ApplyParameters`) the mock server was sent,
    /// whether or not they carried writes.
    fn flushes(record: &super::super::mock_server::Record) -> usize {
        record
            .lock()
            .iter()
            .filter(|said| {
                matches!(
                    said,
                    super::super::mock_server::Said::Audio(
                        tutti_plugin_ipc::AudioRequest::ApplyParameters { .. }
                    )
                )
            })
            .count()
    }

    /// Sets up the hold's scenario over `rig`, whose server holds the current
    /// preset and the save: the host wrote `p1` (W1) before the gather; after
    /// it the host loads preset P2 and then writes `p1` again (W2 over W1) and
    /// `p2`, which it never wrote, and ticks the flush out. Returns once the
    /// lane has had the chance to send them: the server has been sent the
    /// flush of the tick, whose writes the hold keeps back. (A preset load
    /// voids the writes made before it, so the writes follow it.)
    struct Held {
        wired: Wired,
        capture: Capture,
    }

    fn held_scenario(rig: super::super::mock_server::Rig) -> Held {
        let mut wired = wired_over(rig);
        // The activation's render mode is applied by the control lane on its own
        // time; once the server has it, the lane answers it before reading
        // anything the held server would not answer.
        tutti_fixtures::wait_until(
            "the server to be sent the activation's render mode",
            Duration::from_secs(60),
            || {
                wired
                    .record
                    .lock()
                    .iter()
                    .any(|said| matches!(said, Said::Control(ControlRequest::SetRenderMode { .. })))
            },
        );
        let bridge = wired.source.bridge.upgrade().expect("the bridge lives");
        let (p1, p2) = (ParamId::new(PARAMS[0]), ParamId::new(PARAMS[1]));
        bridge
            .set_parameter_value(p1, tutti_units::Normalized::of(0.25))
            .expect("W1");
        let capture = wired
            .source
            .capture(RenderMode::Realtime)
            .expect("captures");
        // The gather's flush request is dequeued by the lane while the hold is in
        // force and sends no writes; it is dequeued before the later writes are
        // made, so the tick's flush request is a second one.
        tutti_fixtures::wait_until(
            "the lane to dequeue the gather's flush",
            Duration::from_secs(60),
            || flushes(&wired.record) >= 1,
        );
        let _loaded = bridge.audio().load_preset(PresetId::Number(2));
        bridge
            .set_parameter_value(p1, tutti_units::Normalized::of(0.5))
            .expect("W2 over W1");
        bridge
            .set_parameter_value(p2, tutti_units::Normalized::of(0.75))
            .expect("a parameter never written");
        tutti_plugin_types::EditPasses::flush_edits(
            &mut wired.controller,
            tutti_fixtures::main_thread(),
        );
        tutti_fixtures::wait_until(
            "the lane to send the tick's flush, which the server was sent holding the save",
            Duration::from_secs(60),
            || flushes(&wired.record) >= 2,
        );
        Held { wired, capture }
    }

    /// **A host write made after the gather stays out of the fork and reaches
    /// the live plugin after the save.** The server holds the save while the
    /// host writes W2 over W1, writes a parameter it never wrote and loads P2;
    /// the lane sends the flushes meanwhile. The fork carries preset P1, the
    /// state the plugin held at the save (no write), and W1 stated pending; the
    /// live plugin gets W2 and the new parameter's value, owed and not lost,
    /// with the next flush after the save, and the preset load behind the save.
    #[test]
    fn a_host_write_after_the_gather_is_held_out_of_the_fork_and_sent_after_the_save() {
        let (release, held) = std::sync::mpsc::channel();
        let Held {
            mut wired,
            mut capture,
        } = held_scenario(rig_control_held(held));
        let (p1, p2) = (ParamId::new(PARAMS[0]), ParamId::new(PARAMS[1]));
        assert!(
            flushed_writes(&wired.record).is_empty(),
            "the lane held every write back while the save was out"
        );
        release
            .send(())
            .expect("the server waits for the preset ask");
        release.send(()).expect("the server waits for the save");
        let (snapshot, pending) = capture.snapshot().expect("the asks are answered");
        assert_eq!(
            pending,
            [(p1, tutti_units::Normalized::of(0.25))],
            "W1, the write pending at the gather"
        );
        let (preset, state) = restored_from(snapshot);
        assert_eq!(preset, Some(PresetId::Number(PRESET)), "preset P1");
        assert!(
            decode_held(&state).is_empty(),
            "the state holds no write made after the gather: {:?}",
            decode_held(&state)
        );

        // The hold ended with the answer: the next flush sends what it kept.
        tutti_plugin_types::EditPasses::flush_edits(
            &mut wired.controller,
            tutti_fixtures::main_thread(),
        );
        tutti_fixtures::wait_until(
            "the owed writes to reach the live plugin",
            Duration::from_secs(60),
            || !flushed_writes(&wired.record).is_empty(),
        );
        assert_eq!(flushed_writes(&wired.record), [(p1, 0.5), (p2, 0.75)]);
        tutti_fixtures::wait_until(
            "the preset load, queued behind the save",
            Duration::from_secs(60),
            || {
                wired.record.lock().iter().any(|said| {
                    matches!(said, Said::Control(ControlRequest::LoadPreset { id })
                        if *id == PresetId::Number(2))
                })
            },
        );
    }

    /// **A save that is lost releases the hold**: the server never answers, the
    /// request stalls at its deadline with the link standing, the fork fails by
    /// name and the writes the hold kept reach the live plugin.
    #[test]
    fn a_lost_save_releases_the_hold_and_the_writes_reach_the_live_plugin() {
        let (release, held) = std::sync::mpsc::channel();
        let Held {
            mut wired,
            mut capture,
        } = held_scenario(rig_control_stalling(held));
        let (p1, p2) = (ParamId::new(PARAMS[0]), ParamId::new(PARAMS[1]));
        // The server answers neither ask: the preset ask stalls, then the save.
        let error = capture.snapshot().expect_err("the server never answered");
        assert!(
            matches!(error, PluginForkError::CurrentPreset(_)),
            "{error:?}"
        );
        tutti_fixtures::wait_until(
            "the stalled save to end its hold and the owed writes to be sent",
            Duration::from_secs(60),
            || {
                tutti_plugin_types::EditPasses::flush_edits(
                    &mut wired.controller,
                    tutti_fixtures::main_thread(),
                );
                !flushed_writes(&wired.record).is_empty()
            },
        );
        assert_eq!(flushed_writes(&wired.record), [(p1, 0.5), (p2, 0.75)]);
        drop(release);
    }
}
