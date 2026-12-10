//! Host-conformance harness for the **thread model and the callback/polling
//! machinery** — `src/instance/polling.rs` and `src/host/callbacks.rs` driven
//! by a real plugin across the real CLAP FFI.
//!
//! Companion to `clap_conformance.rs` (buffer geometry and event delivery).
//! This file covers what the host tells a plugin about the thread it is on, and
//! whether the host↔plugin request round-trips (`request_callback` →
//! `on_main_thread`, `request_restart`, timer register/fire/unregister,
//! `clap.log`) actually complete.
//!
//! What a real plugin adds over `unit_tests.rs`'s
//! `thread_check_roles_are_mutually_exclusive_c1`: that test calls the
//! thread-check fn pointers directly, so it proves the primitive but not that
//! the host **takes the claim on the paths that matter**. The claim lives in
//! `do_process` and `stop_processing`, so a host that forgot to claim would
//! still pass it while telling every plugin it was on the main thread inside
//! `process()`. Here the plugin asks from inside each entry point instead.
//!
//! Nothing waits on a clock: CLAP timers are driven with `period_ms = 0`, which
//! `take_due_timers` treats as due on every poll, so "the timer fires" is one
//! call producing one `on_timer` and "it stops firing" is the same call
//! producing none.
//!
//! **That covers routing, not timing.** A zero period makes every possible
//! expiry comparison return the same answer, so nothing here can distinguish a
//! correct `>=` from an inverted one or from "always fire". What these tests
//! pin is that the host reaches the plugin's `on_timer` with the right id on
//! the right thread. *When* a timer is due is pinned separately and without a
//! clock, in `polling::timer_due_tests`, against a `take_due_timers` that takes
//! the current instant as an argument.
//!
//! The plugin state is a process-global, so every test holds [`PROBE_LOCK`] for
//! its whole scenario and calls `thread_reset()` at the top.

use std::sync::MutexGuard;
use tutti_rt::Mutex;

use crate::support;

/// The rate `Probe::activate` activates at.
const PROBE_RATE: f64 = 48_000.0;
use support::active::{Activate, Active, ActiveExt, drive_block};
use support::logs::plugin_events;
use support::main_thread;
use tracing::Level;

use tutti_clap_host::{ClapLoaded, ClapProcessContext};
use tutti_clap_test_plugin::{
    CMD_LOG_ALL_SEVERITIES, CMD_REGISTER_TIMER, CMD_REGISTER_TIMER_IN_ON_TIMER,
    CMD_REQUEST_PROCESS, CMD_REQUEST_RESTART, CMD_UNREGISTER_TIMER,
    CMD_UNREGISTER_TIMER_IN_DEACTIVATE, CMD_UNREGISTER_TIMER_IN_ON_TIMER, Site, ThreadCapture,
};
use tutti_plugin_types::Driven;

/// The probe's capture, command word and reset are process-globals shared by
/// every test in this binary. Serialize whole scenarios — reset → drive → read
/// — so one test cannot observe another's sites or consume its latched command.
static PROBE_LOCK: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// A held [`PROBE_LOCK`] plus a freshly-reset plugin. Acquiring one is the only
/// way to touch the probe globals, so the reset can't race a concurrent test.
struct Probe {
    _lock: MutexGuard<'static, ()>,
}

impl Probe {
    /// Take the lock and clear the plugin's recorded sites and counters.
    fn acquire() -> Self {
        let lock = PROBE_LOCK.lock();
        thread_reset();
        Probe { _lock: lock }
    }

    /// Load the reference plugin through the real host, without activating.
    fn load(&self) -> ClapLoaded {
        support::probe::load_reference_plugin()
    }

    /// Load + activate the reference plugin through the real host.
    fn activate(&self) -> Active<f32> {
        self.load()
            .activate_at::<f32>(PROBE_RATE, 512)
            .map_err(|(_, e)| e)
            .expect("reference plugin should activate")
    }

    /// Read the plugin's threading snapshot.
    fn capture(&self) -> ThreadCapture {
        read_thread_capture()
    }

    /// Latch a command for the plugin to run at its next legal call site.
    fn command(&self, cmd: u32) {
        set_thread_command(cmd);
    }
}

/// Whether the plugin asked for `on_main_thread` since the last call. Takes the
/// word, so a second call answers for what came after the first.
fn callback_requested(inst: &mut ClapLoaded) -> bool {
    let mut requests = Vec::new();
    inst.take_requests(main_thread(), &mut requests);
    requests.contains(&tutti_plugin_types::Request::Callback)
}

// --- the exported C symbols, reached across the dlopen seam -----------------
//
// Opening the same path a second time shares the already-loaded image, so
// these see (and drive) exactly the globals the host's calls touched.

fn read_thread_capture() -> ThreadCapture {
    type F = unsafe extern "C" fn(*mut ThreadCapture) -> bool;
    let mut cap = ThreadCapture::default();
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_thread_capture\0")
            .expect("thread capture symbol present");
        assert!(f(&mut cap), "thread capture must succeed");
    }
    cap
}

fn set_thread_command(cmd: u32) {
    type F = unsafe extern "C" fn(u32) -> u32;
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_thread_command\0")
            .expect("thread command symbol present");
        f(cmd);
    }
}

fn thread_reset() {
    type F = unsafe extern "C" fn();
    unsafe {
        let lib = libloading::Library::new(tutti_fixtures::clap_probe())
            .expect("re-open reference plugin");
        let f: libloading::Symbol<F> = lib
            .get(b"tutti_test_plugin_thread_reset\0")
            .expect("thread reset symbol present");
        f();
    }
}

/// Assert the host answered `clap.thread-check` correctly at one site.
#[track_caller]
fn assert_roles(cap: &ThreadCapture, site: Site, want_main: bool, want_audio: bool, tag: &str) {
    let a = cap.sites[site as usize];
    assert!(
        a.observed,
        "the plugin's `{tag}` never ran, so the host's thread-check answer there \
         was never recorded — the assertion below would have been vacuous"
    );
    assert!(
        a.ext_present,
        "host returned null for get_extension(\"clap.thread-check\") inside `{tag}`; \
         a plugin has no way to learn its thread and will guess"
    );
    assert_eq!(
        (a.is_main, a.is_audio),
        (want_main, want_audio),
        "inside `{tag}` the host answered is_main_thread()={} is_audio_thread()={}, \
         but CLAP marks that call site as expecting ({want_main}, {want_audio})",
        a.is_main,
        a.is_audio,
    );
}

// ---------------------------------------------------------------------------
// 1. thread-check, per call site, through a real host↔plugin round trip.
// ---------------------------------------------------------------------------

/// The host must answer `clap.thread-check` correctly at every plugin entry
/// point, and the two roles must stay mutually exclusive *on the real
/// paths* — not just where a test claims the audio-thread role by hand.
///
/// The interesting sites are `start_processing` and `process`, driven here from
/// the OS main thread, so a host comparing `current().id() == main_thread_id`
/// answers `is_main = true`. CLAP's audio-thread is symbolic — the host may
/// nominate any OS thread including the main one — so the correct answer inside
/// an `[audio-thread]` call is `is_main = false`.
/// Spec: clap.ext.thread_check.host.is_main_thread, clap.ext.thread_check.host.is_audio_thread, clap.plugin.on_main_thread
#[test]
fn host_answers_thread_check_correctly_at_every_call_site() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    drive_block(&mut inst, 128, &ClapProcessContext::default());
    // `process` sets `callback_requested`; honouring it is what runs
    // `on_main_thread`, which is the sixth site.
    assert!(
        callback_requested(inst.loaded_mut()),
        "the plugin called request_callback() from process; the host must record it"
    );
    inst.loaded_mut().on_main_thread(main_thread());

    let cap = probe.capture();

    // `[main-thread]` sites.
    assert_roles(&cap, Site::Init, true, false, "init");
    assert_roles(&cap, Site::Activate, true, false, "activate");
    assert_roles(&cap, Site::OnMainThread, true, false, "on_main_thread");

    // `[audio-thread]` sites — driven here from the OS main thread, and the
    // host must still say so.
    assert_roles(&cap, Site::StartProcessing, false, true, "start_processing");
    assert_roles(&cap, Site::Process, false, true, "process");
}

/// `reset` is `[audio-thread & active]`, so the host must take the audio-thread
/// claim around it — not merely call it and hope.
///
/// Driven here from the OS main thread, which is what a DAW does on a locate.
/// Without the claim the host would tell the plugin `is_main_thread() == true`
/// inside a call CLAP marks `[audio-thread]`, and — worse than the wrong answer
/// — the call would not be serialized against a `process` block running on the
/// real audio thread, which is precisely what clearing the buffers under it
/// would corrupt.
///
/// `visits` is asserted so a host that never called `reset` at all fails here
/// rather than passing on an unvisited site.
/// Spec: clap.plugin.reset
#[test]
fn reset_runs_under_the_audio_thread_claim() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();

    // A block first, so `reset` lands on an instance that has actually
    // processed — the state it exists to clear.
    drive_block(&mut inst, 64, &ClapProcessContext::default());
    inst.reset();
    // Runs strictly after `reset` returned: if the claim leaked, the host would
    // still consider this thread the audio thread here.
    assert!(callback_requested(inst.loaded_mut()));
    inst.loaded_mut().on_main_thread(main_thread());

    let cap = probe.capture();
    assert_eq!(
        cap.sites[Site::Reset as usize].visits,
        1,
        "the host must have called `clap_plugin->reset()` exactly once"
    );
    assert_roles(&cap, Site::Reset, false, true, "reset");
    assert_roles(
        &cap,
        Site::OnMainThread,
        true,
        false,
        "on_main_thread after a completed reset",
    );
}

/// Leaving an `[audio-thread]` call must hand the audio-thread role back.
///
/// A leaked claim makes every subsequent `[main-thread]` call answer
/// `is_main_thread() == false` forever, so plugins asserting their main-thread
/// contract fail on the *next* call, far from the cause. Pinned from
/// `on_main_thread`, which runs strictly after a `process` block.
#[test]
fn audio_thread_role_is_released_when_process_returns() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();

    drive_block(&mut inst, 64, &ClapProcessContext::default());
    assert!(callback_requested(inst.loaded_mut()));
    // Runs after `process` returned; if the claim leaked, the host would still
    // consider this thread the audio thread here.
    inst.loaded_mut().on_main_thread(main_thread());

    let cap = probe.capture();
    assert_roles(&cap, Site::Process, false, true, "process");
    assert_roles(
        &cap,
        Site::OnMainThread,
        true,
        false,
        "on_main_thread after a completed process block",
    );
}

// ---------------------------------------------------------------------------
// 2. request/callback round trips.
// ---------------------------------------------------------------------------

/// `request_callback` from the plugin must reach the plugin's `on_main_thread`
/// via the host, and must not fire it more than once per request.
///
/// The at-most-once half is what matters: a peek-instead-of-consume regression
/// in `take_callback_requested` would make a host loop call `on_main_thread`
/// every iteration forever. `visits` counts the plugin-side calls, so the count
/// is checked rather than inferred.
/// Spec: clap.host.request_callback, clap.plugin.on_main_thread
#[test]
fn request_callback_round_trips_to_on_main_thread_exactly_once() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();

    assert!(
        !callback_requested(inst.loaded_mut()),
        "no callback should be pending before the plugin asks for one"
    );

    drive_block(&mut inst, 64, &ClapProcessContext::default());

    assert!(
        callback_requested(inst.loaded_mut()),
        "the plugin called request_callback() inside process; the host must record it"
    );
    assert!(
        !callback_requested(inst.loaded_mut()),
        "polling must consume the request — a non-consuming poll makes a host \
         loop call on_main_thread every iteration forever"
    );

    assert_eq!(
        probe.capture().sites[Site::OnMainThread as usize].visits,
        0,
        "the host must not invoke on_main_thread on its own; it is the embedder's \
         response to the poll"
    );

    inst.loaded_mut().on_main_thread(main_thread());
    assert_eq!(
        probe.capture().sites[Site::OnMainThread as usize].visits,
        1,
        "one on_main_thread() call must produce exactly one plugin-side callback"
    );
}

/// Whether the plugin asked for a restart since the last call. Takes the word,
/// so a second call answers for what came after the first.
fn restart_requested(inst: &mut ClapLoaded) -> bool {
    let mut requests = Vec::new();
    inst.take_requests(main_thread(), &mut requests);
    requests.contains(&tutti_plugin_types::Request::Restart)
}

/// `request_restart` from inside `process` must reach the host, and the host
/// must hand it over once: a caller that took it must not see it again.
///
/// Deliberately *not* asserted: that the host deactivates and reactivates by
/// itself. It must not — CLAP requires the restart to happen outside
/// `process()`, so the contract is to record the request and let the embedder
/// (the core, through `Lifecycle`) pick the moment. The reactivation half is
/// covered by [`restart_cycle_reactivates_and_reruns_the_plugin_lifecycle`].
/// Spec: clap.host.request_restart
#[test]
fn request_restart_from_process_reaches_the_host() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();

    assert!(
        !restart_requested(inst.loaded_mut()),
        "no restart should be pending before the plugin asks"
    );

    probe.command(CMD_REQUEST_RESTART);
    drive_block(&mut inst, 64, &ClapProcessContext::default());

    assert!(
        restart_requested(inst.loaded_mut()),
        "the plugin called request_restart() inside process; the host must record it"
    );
    assert!(
        !restart_requested(inst.loaded_mut()),
        "taking must consume — otherwise a host restarts the plugin on every \
         frame after the first request"
    );
}

/// **A `params.flush` between `activate` and the first `process` is an
/// audio-thread call; before activation it is a main-thread call.** CLAP tags
/// `flush` `[active ? audio-thread : main-thread]`, keyed on activation and not
/// on whether audio has started. Keying it on processing took the main-thread
/// branch in this window, which a plugin's validation layer reports as
/// `clap_plugin_params.flush() was called on the wrong thread`.
#[test]
fn a_flush_between_activate_and_the_first_process_is_an_audio_thread_call() {
    let probe = Probe::acquire();
    let id = tutti_clap_test_plugin::params_state::probe_params()[0].id;

    let mut loaded = probe.load();
    loaded.set_plain_value(main_thread(), id, 1.0);
    assert_roles(
        &probe.capture(),
        Site::ParamsFlush,
        true,
        false,
        "flush before activation",
    );

    thread_reset();
    let mut inst = loaded
        .activate_at::<f32>(48_000.0, 512)
        .map_err(|(_, e)| e)
        .expect("activates");
    assert!(!inst.is_processing(), "no block has run");
    inst.loaded_mut().set_plain_value(main_thread(), id, 2.0);
    assert_roles(
        &probe.capture(),
        Site::ParamsFlush,
        false,
        true,
        "flush after activation, before the first process",
    );
}

/// `request_process` is the other `[thread-safe]` lifecycle request: called
/// from inside `process`, it raises the host's bound wake and nothing else, so
/// it is not a restart.
/// Spec: clap.host.request_process
#[test]
fn request_process_raises_the_bound_wake_and_no_restart() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use tutti_plugin_types::{Driven, ProcessWake};

    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let raised = Arc::new(AtomicU32::new(0));
    let count = raised.clone();
    inst.loaded().bind_wake(ProcessWake::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    }));

    probe.command(CMD_REQUEST_PROCESS);
    drive_block(&mut inst, 64, &ClapProcessContext::default());

    assert_eq!(
        raised.load(Ordering::SeqCst),
        1,
        "the plugin called request_process() inside process; the host must raise its wake"
    );
    assert!(
        !restart_requested(inst.loaded_mut()),
        "request_process() must not raise a restart: they are different requests"
    );
}

/// A full deactivate → reactivate cycle — what an embedder does in response to
/// a restart request — must re-run the plugin's lifecycle, and the
/// thread roles must still be right on the second pass.
///
/// A restart that left a stale audio-thread claim behind (or failed to take a
/// fresh one) shows up here as a wrong role on the second activation rather
/// than as a crash three blocks later.
#[test]
fn restart_cycle_reactivates_and_reruns_the_plugin_lifecycle() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();

    probe.command(CMD_REQUEST_RESTART);
    drive_block(&mut inst, 64, &ClapProcessContext::default());
    assert!(
        restart_requested(inst.loaded_mut()),
        "restart was requested"
    );

    // The embedder's response: drop back to `ClapLoaded`, then re-activate.
    let loaded = inst.deactivate();

    // Clear the first pass so the counts below can only come from the restart.
    thread_reset();

    let mut inst = loaded
        .activate_at::<f32>(48_000.0, 512)
        .map_err(|(_, e)| e)
        .expect("re-activation after a restart request must succeed");
    drive_block(&mut inst, 64, &ClapProcessContext::default());

    let cap = probe.capture();
    assert_eq!(
        cap.sites[Site::Activate as usize].visits,
        1,
        "re-activation must call the plugin's activate() exactly once"
    );
    assert_eq!(
        cap.sites[Site::StartProcessing as usize].visits,
        1,
        "the first process block after re-activation must re-run start_processing — \
         a host that kept its stale `processing` flag would skip it and leave the \
         plugin's DSP uninitialised"
    );
    assert_roles(&cap, Site::Activate, true, false, "activate after restart");
    assert_roles(
        &cap,
        Site::StartProcessing,
        false,
        true,
        "start_processing after restart",
    );
    assert_roles(&cap, Site::Process, false, true, "process after restart");
}

/// A sample-rate change must deactivate and re-activate the plugin, and leave
/// it genuinely running at the new rate.
///
/// This is the *routine* path through the same activate → deactivate →
/// re-activate cycle the restart test above drives. The difference matters:
/// `restart_cycle_...` has the embedder do
/// the cycle by hand (`inst.deactivate()`, then `loaded.activate()`), whereas
/// here the host does it internally inside
/// the rate change and the
/// caller never sees a `ClapLoaded`. A host that changed the rate *without*
/// the cycle would pass the hand-driven test and fail here — and CLAP requires
/// deactivation around a rate change, so it is exactly the mistake worth
/// pinning. `activate()` visits are the evidence, because they are the only
/// thing the plugin itself can report about having been re-activated.
///
/// Sample rates are two the probe accepts. Both are ordinary DAW rates, so a
/// refusal here would be a real defect rather than an unsupported-rate
/// artefact — and the return value is checked rather than discarded, so a
/// refusal is reported instead of leaving the rest of the assertions to fail
/// mysteriously.
#[test]
fn a_sample_rate_change_deactivates_and_reactivates_the_plugin() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    drive_block(&mut inst, 64, &ClapProcessContext::default());

    let target = if PROBE_RATE == 44_100.0 {
        48_000.0
    } else {
        44_100.0
    };

    // Clear the first activation so the counts below can only come from the
    // rate change. Same discipline as the restart test.
    thread_reset();

    inst.reconfigure_at(target, 512)
        .expect("the reference plugin must accept an ordinary DAW sample rate");

    let cap = probe.capture();
    assert_eq!(
        cap.sites[Site::Activate as usize].visits,
        1,
        "a sample-rate change must re-activate the plugin exactly once — CLAP \
         requires deactivation around a rate change, and a host that simply \
         wrote the new rate would leave the plugin's DSP initialised for the \
         old one"
    );
    assert_roles(
        &cap,
        Site::Activate,
        true,
        false,
        "activate after a sample-rate change",
    );

    // The plugin must be usable afterwards, not merely re-activated: the first
    // block at the new rate has to re-run start_processing, because
    // the deactivation stopped processing on the way down.
    drive_block(&mut inst, 64, &ClapProcessContext::default());
    let cap = probe.capture();
    assert_eq!(
        cap.sites[Site::StartProcessing as usize].visits,
        1,
        "the first block after a rate change must re-run start_processing — a \
         host that kept its stale `processing` flag would skip it and leave the \
         plugin's DSP uninitialised at the new rate"
    );
    assert_roles(
        &cap,
        Site::Process,
        false,
        true,
        "process after a rate change",
    );
}

// ---------------------------------------------------------------------------
// 3. timers.
// ---------------------------------------------------------------------------

/// A timer the plugin registers must actually fire, must fire with the id the
/// host handed back, must run on the main thread, and must stop firing once
/// unregistered.
///
/// The plugin registers with `period_ms = 0`, so each `poll_timers()` produces
/// exactly one callback with no clock involved. That is deliberate and
/// sufficient *for this test*, whose subject is id routing and thread identity
/// — but it means nothing here constrains the expiry comparison, which is
/// covered by `polling::timer_due_tests` instead.
/// Spec: clap.ext.timer_support.host.register_timer, clap.ext.timer_support.host.unregister_timer, clap.ext.timer_support.on_timer
#[test]
fn timer_registers_fires_on_the_main_thread_and_stops_after_unregister() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();

    // Nothing registered yet: polling must fire nothing.
    assert_eq!(
        inst.loaded_mut().poll_timers(main_thread()),
        0,
        "no timers are registered, so poll_timers must fire none"
    );

    // Ask the plugin to register one, from `on_main_thread` (CLAP marks
    // `register_timer` main-thread-only). `process` sets callback_requested;
    // honouring it is what gets us to `on_main_thread`.
    probe.command(CMD_REGISTER_TIMER);
    drive_block(&mut inst, 64, &ClapProcessContext::default());
    assert!(callback_requested(inst.loaded_mut()));
    inst.loaded_mut().on_main_thread(main_thread());

    let cap = probe.capture();
    assert!(
        cap.timer_ext_present,
        "the host must offer clap.timer-support; a plugin that cannot register a \
         timer has no main-thread heartbeat for its editor"
    );
    assert!(cap.timer_registered, "host register_timer() returned false");
    assert_ne!(
        cap.timer_id, 0,
        "host register_timer() must write a timer id to its out-param; leaving it \
         untouched gives the plugin no handle to unregister with"
    );
    let timer_id = cap.timer_id;

    // One poll, one callback.
    assert_eq!(
        inst.loaded_mut().poll_timers(main_thread()),
        1,
        "a registered timer must fire on the next poll"
    );
    let cap = probe.capture();
    assert_eq!(
        cap.sites[Site::OnTimer as usize].visits,
        1,
        "the host must call the plugin's on_timer, not merely count the timer as fired"
    );
    assert_eq!(
        cap.last_fired_timer_id, timer_id,
        "the host must pass back the id it issued; a wrong id routes the callback \
         to the wrong subscriber inside the plugin"
    );
    assert_roles(
        &cap,
        Site::OnTimer,
        true,
        false,
        "on_timer (CLAP marks it [main-thread])",
    );

    // Fires again — the timer is periodic, not one-shot.
    assert_eq!(
        inst.loaded_mut().poll_timers(main_thread()),
        1,
        "a registered timer is periodic; one fire must not consume it"
    );
    assert_eq!(
        probe.capture().sites[Site::OnTimer as usize].visits,
        2,
        "the second poll must reach the plugin too"
    );

    // Unregister, again from the main thread.
    probe.command(CMD_UNREGISTER_TIMER);
    drive_block(&mut inst, 64, &ClapProcessContext::default());
    assert!(callback_requested(inst.loaded_mut()));
    inst.loaded_mut().on_main_thread(main_thread());
    assert!(
        probe.capture().timer_unregistered,
        "host unregister_timer() returned false for an id it issued"
    );

    // Silent now: catches a host whose unregister removes the bookkeeping but
    // not the firing. A plugin that tore down the editor the timer drives would
    // dereference freed state on the next tick.
    let before = probe.capture().sites[Site::OnTimer as usize].visits;
    assert_eq!(
        inst.loaded_mut().poll_timers(main_thread()),
        0,
        "an unregistered timer must not fire"
    );
    assert_eq!(
        probe.capture().sites[Site::OnTimer as usize].visits,
        before,
        "the plugin's on_timer must not run after unregister"
    );
}

// ---------------------------------------------------------------------------
// 4. clap.log
// ---------------------------------------------------------------------------

/// Every CLAP severity a plugin logs at reaches `tracing` on target
/// `tutti::plugin`, at the level the severity maps to, tagged with the
/// plugin's id, with its message and in order.
///
/// The messages are distinct per severity, so a host collapsing them onto one
/// arm cannot pass on count alone.
/// Spec: clap.ext.log.host.log
#[test]
fn host_routes_plugin_log_lines_at_every_severity() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();

    // `clap.log` is `[thread-safe]`, but drive it from `on_main_thread` so this
    // test measures routing, not the thread model (which the tests above cover).
    probe.command(CMD_LOG_ALL_SEVERITIES);
    drive_block(&mut inst, 64, &ClapProcessContext::default());
    assert!(callback_requested(inst.loaded_mut()));
    let id = inst.loaded().info().id.clone();
    let got = plugin_events(|| {
        inst.loaded_mut().on_main_thread(main_thread());
    });

    let cap = probe.capture();
    assert!(
        cap.log_ext_present,
        "the host must offer clap.log; without it a plugin's diagnostics are lost"
    );
    assert_eq!(
        cap.log_emitted, 7,
        "the probe emits one line per CLAP severity"
    );

    let want = [
        (Level::DEBUG, "tutti-probe severity debug"),
        (Level::INFO, "tutti-probe severity info"),
        (Level::WARN, "tutti-probe severity warning"),
        (Level::ERROR, "tutti-probe severity error"),
        (Level::ERROR, "tutti-probe severity fatal"),
        (Level::ERROR, "tutti-probe severity host-misbehaving"),
        (Level::ERROR, "tutti-probe severity plugin-misbehaving"),
    ];
    let got_pairs: Vec<(Level, &str)> = got.iter().map(|e| (e.level, e.message.as_str())).collect();
    assert_eq!(
        got_pairs, want,
        "each log line must reach tracing at its severity's level with its message intact, \
         in the order the plugin emitted them"
    );
    assert!(
        got.iter().all(|e| e.plugin.as_deref() == Some(id.as_str())),
        "each line carries the plugin's id"
    );
    assert_eq!(
        tutti_plugin_types::Control::log_lines_lost(inst.loaded()).lost,
        0,
        "main-thread lines are emitted, never counted as lost"
    );
}

// ---------------------------------------------------------------------------
// 5. The main-thread token
// ---------------------------------------------------------------------------

/// `poll_timers` and `on_main_thread` are the two `[main-thread]` methods an
/// embedder is most likely to reach from a UI framework's tick, which is not
/// obliged to run on the thread that loaded the plugin. Both take a
/// `MainThreadMarker`, which is `!Send` and which the OS grants only the main thread, so
/// a timer thread has no way to name the call: the rule is in the types, in
/// debug and in release alike, and no panic is left to observe.
///
/// What this test can pin is the second half: the thread that is not the main
/// one is refused the proof. (That a `MainThreadMarker` cannot be moved over is the
/// `compile_fail` doctest of `tutti_platform::MainThreadMarker`.)
#[test]
fn a_timer_thread_is_refused_the_proof_the_main_thread_methods_take() {
    let probe = Probe::acquire();
    let mut inst = probe.load();
    let main = main_thread();
    inst.poll_timers(main);
    inst.on_main_thread(main);

    let refused = std::thread::scope(|s| {
        s.spawn(|| tutti_plugin_types::MainThreadMarker::new().is_none())
            .join()
    })
    .expect("the query does not panic");
    assert!(
        refused,
        "a thread other than the process's main thread must not obtain a MainThreadMarker"
    );
}

/// The positive control for the token above: on the thread that claimed it,
/// both methods run normally.
#[test]
fn main_thread_methods_run_on_the_loading_thread() {
    let probe = Probe::acquire();
    let mut inst = probe.load();

    assert_eq!(
        inst.poll_timers(main_thread()),
        0,
        "no timers are registered, so poll_timers reports none — the point is \
         that it returns rather than panicking"
    );
    inst.on_main_thread(main_thread());
}

/// `Control::info` has no token, and the editor's presence is a question put
/// to the plugin (`gui.is_api_supported`, a `[main-thread]` entry), so a thread
/// that holds no `MainThreadMarker` before the first token-bearing call answers from
/// the factory alone (`EditorPresence::Unknown`) and asks nothing; the first
/// call that holds one (`wiring`) measures, and every thread then reads the
/// measurement.
#[test]
fn info_asks_the_plugin_nothing_until_a_main_thread_call_measures() {
    use tutti_plugin_types::{Control, EditorPresence};

    let probe = Probe::acquire();
    let inst = probe.load();
    let (inst, before) = std::thread::spawn(move || {
        let editor = Control::info(&inst).editor;
        (inst, editor)
    })
    .join()
    .expect("info does not panic");
    assert_eq!(before, EditorPresence::Unknown);
    let _ = Driven::wiring(&inst, main_thread());
    let (inst, after) = std::thread::spawn(move || {
        let editor = Control::info(&inst).editor;
        (inst, editor)
    })
    .join()
    .expect("info does not panic");
    assert_ne!(
        after,
        EditorPresence::Unknown,
        "the main thread call measured"
    );
    assert_eq!(Control::info(&inst).editor, after);
}

/// `deactivate` is `[main-thread]`, so what a plugin calls from it is legal: a
/// timer it unregisters there is accepted, and never fires afterwards. The
/// instance's roles lock is held across `deactivate` (nothing audio-side may
/// run beside it) but must not make the main thread answer as the audio thread,
/// or the host refuses the `[main-thread]` callback and the timer outlives the
/// plugin's editor.
#[test]
fn a_timer_unregistered_from_deactivate_is_accepted_and_does_not_fire_after() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    probe.command(CMD_REGISTER_TIMER);
    drive_block(&mut inst, 64, &ClapProcessContext::default());
    assert!(callback_requested(inst.loaded_mut()));
    inst.loaded_mut().on_main_thread(main_thread());
    assert!(probe.capture().timer_registered);

    probe.command(CMD_UNREGISTER_TIMER_IN_DEACTIVATE);
    let mut loaded = inst.deactivate();
    assert!(
        probe.capture().timer_unregistered,
        "the host refused `unregister_timer` from the plugin's own `deactivate`"
    );
    let before = probe.capture().sites[Site::OnTimer as usize].visits;
    assert_eq!(loaded.poll_timers(main_thread()), 0, "no timer is left");
    assert_eq!(
        probe.capture().sites[Site::OnTimer as usize].visits,
        before,
        "`on_timer` ran after the plugin unregistered its timer"
    );
}

/// Registers a timer through the plugin and returns its id: the plugin's
/// `register_timer` runs in `on_main_thread`, which the `process` it asks for
/// reaches.
fn register_timer_from_on_main_thread(probe: &Probe, inst: &mut Active<f32>) -> u32 {
    probe.command(CMD_REGISTER_TIMER);
    drive_block(inst, 64, &ClapProcessContext::default());
    assert!(callback_requested(inst.loaded_mut()));
    inst.loaded_mut().on_main_thread(main_thread());
    let cap = probe.capture();
    assert!(cap.timer_registered, "host register_timer() returned false");
    cap.timer_id
}

/// **A timer the plugin registers from inside `on_timer`, while the host is
/// firing another, is accepted and fires on a later pass; the host does not
/// deadlock on its timer table.** The pass that fires the first timer takes
/// its due list before any callback and fires with no lock held, so the
/// plugin's `register_timer` from the callback finds the table free: the
/// second timer is not in that pass (the pass fires one) and is in the next
/// (the first timer and the second fire: two). A call into the host
/// afterwards (`on_main_thread`) returns, which shows nothing is left locked.
///
/// Drives the path `poll_timers` takes (`fire_due_timers`); the production
/// per-block pump (`collect_due_timers`, then `fire_timer`) takes the same
/// table in the same two steps and is not driven here. The inner timer's own
/// fire count is the one thing the capture adds: the visits of `on_timer`
/// cannot tell which timer fired.
/// Spec: tutti.fund.context#11
#[test]
fn a_timer_registered_from_on_timer_is_accepted_and_fires_on_a_later_pass() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    let outer = register_timer_from_on_main_thread(&probe, &mut inst);

    probe.command(CMD_REGISTER_TIMER_IN_ON_TIMER);
    assert_eq!(inst.loaded_mut().poll_timers(main_thread()), 1);
    let cap = probe.capture();
    assert!(
        cap.timer_ext_present && cap.inner_timer_id != 0,
        "the host must accept `register_timer` from inside `on_timer` and write an id"
    );
    assert_ne!(cap.inner_timer_id, outer, "each timer has its own id");
    assert_eq!(
        cap.inner_timer_fires, 0,
        "a timer registered during a pass is not in that pass"
    );

    assert_eq!(
        inst.loaded_mut().poll_timers(main_thread()),
        2,
        "the next pass fires the first timer and the one it registered"
    );
    let cap = probe.capture();
    assert_eq!(cap.inner_timer_fires, 1, "the inner timer fired once");
    assert_eq!(cap.sites[Site::OnTimer as usize].visits, 3);

    inst.loaded_mut().on_main_thread(main_thread());
}

/// **A timer the plugin unregisters from inside its own `on_timer` is
/// accepted and never fires again; the host does not deadlock on its timer
/// table.** The unregister runs in the callback, where the pass holds no
/// lock on the table, so the host takes it and the next pass finds the timer
/// gone. A call into the host afterwards (`on_main_thread`) returns.
///
/// Drives the path `poll_timers` takes (`fire_due_timers`); the production
/// per-block pump (`collect_due_timers`, then `fire_timer`) is not driven here.
/// Spec: tutti.fund.context#11
#[test]
fn a_timer_unregistered_from_its_own_on_timer_is_accepted_and_does_not_fire_again() {
    let probe = Probe::acquire();
    let mut inst = probe.activate();
    register_timer_from_on_main_thread(&probe, &mut inst);

    probe.command(CMD_UNREGISTER_TIMER_IN_ON_TIMER);
    assert_eq!(inst.loaded_mut().poll_timers(main_thread()), 1);
    let cap = probe.capture();
    assert!(
        cap.timer_unregistered,
        "the host refused `unregister_timer` from inside the timer's `on_timer`"
    );
    assert_eq!(cap.sites[Site::OnTimer as usize].visits, 1);

    assert_eq!(
        inst.loaded_mut().poll_timers(main_thread()),
        0,
        "the timer unregistered in its callback must not fire again"
    );
    assert_eq!(probe.capture().sites[Site::OnTimer as usize].visits, 1);

    inst.loaded_mut().on_main_thread(main_thread());
}
