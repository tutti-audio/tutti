//! `clap.thread-pool`: the host runs a plugin's tasks on the helpers the block
//! is lent (`ClapProcessContext::helpers`), and refuses every request it must.
//!
//! The reference plugin's thread-pool probe asks for N tasks per `process`
//! and records, right after `request_exec` returns, whether every index ran
//! exactly once and on how many threads (`tutti_clap_test_plugin::thread_pool`).
//! Its switches live in the image the host loaded, so they are reached across
//! the `dlopen` seam, and set before load (the extension is read then).
//!
//! The binary's `#[global_allocator]` (in `main.rs`) makes `assert_no_alloc` abort on an allocation;
//! without it the no-alloc test below would pass unconditionally.

use std::path::Path;
use std::time::Duration;
use tutti_platform::Instant;
use tutti_rt::Mutex;

use tutti_buffers::InputOutput;
use tutti_clap_host::{ClapLoaded, ClapProcessContext, LoadOptions};
use tutti_clap_test_plugin::ThreadPoolCapture;
use tutti_graph::Pool;
use tutti_graph::WorkerPool;
use tutti_graph_node::{CallerOnly, Helpers};

use crate::support::active::{Activate, Active, ActiveExt};
use crate::support::main_thread;

/// The probe's switches are process-global; one test drives them at a time.
static PROBE_LOCK: Mutex<()> = Mutex::new(());

const FRAMES: usize = 64;
const SAMPLE_RATE: f64 = 48_000.0;

/// The plugin image the host loads, opened once and never closed (a
/// `dlclose` before the host's load would discard the switches).
fn probe_lib() -> &'static libloading::Library {
    use std::sync::OnceLock;
    static LIB: OnceLock<libloading::Library> = OnceLock::new();
    LIB.get_or_init(|| unsafe {
        libloading::Library::new(tutti_fixtures::clap_probe()).expect("re-open reference plugin")
    })
}

fn switch_u32(symbol: &[u8], value: u32) {
    unsafe {
        let f: libloading::Symbol<unsafe extern "C" fn(u32)> =
            probe_lib().get(symbol).expect("switch symbol present");
        f(value);
    }
}

fn switch_bool(symbol: &[u8], value: bool) {
    unsafe {
        let f: libloading::Symbol<unsafe extern "C" fn(bool)> =
            probe_lib().get(symbol).expect("switch symbol present");
        f(value);
    }
}

fn capture() -> ThreadPoolCapture {
    unsafe {
        let f: libloading::Symbol<unsafe extern "C" fn() -> ThreadPoolCapture> = probe_lib()
            .get(b"tutti_test_plugin_thread_pool_capture\0")
            .expect("capture symbol present");
        f()
    }
}

/// Arm the probe for `tasks` tasks of `task_us` each, and load + activate.
fn load(tasks: u32, task_us: u32, nested: bool) -> Active<f32> {
    switch_u32(b"tutti_test_plugin_set_thread_pool_tasks\0", tasks);
    switch_u32(b"tutti_test_plugin_set_thread_pool_task_us\0", task_us);
    switch_bool(b"tutti_test_plugin_set_thread_pool_nested\0", nested);
    switch_bool(b"tutti_test_plugin_set_thread_pool_log\0", false);
    switch_bool(b"tutti_test_plugin_set_thread_pool_foreign\0", false);
    unsafe {
        let f: libloading::Symbol<unsafe extern "C" fn()> = probe_lib()
            .get(b"tutti_test_plugin_reset_thread_pool\0")
            .expect("reset symbol present");
        f();
    }
    let path = Path::new(tutti_fixtures::clap_probe());
    let loaded = ClapLoaded::load(
        main_thread(),
        &tutti_fixtures::detached_work(),
        path,
        LoadOptions::new().library(path),
    )
    .expect("reference plugin loads");
    assert!(
        loaded.supports_thread_pool(),
        "the armed probe offers clap.thread-pool"
    );
    loaded
        .activate_at::<f32>(SAMPLE_RATE, 512)
        .map_err(|(_, e)| e)
        .expect("reference plugin activates")
}

/// One block lent `helpers`, on stack buffers only (so it can run inside a
/// no-alloc gate).
fn block(inst: &mut Active<f32>, helpers: Option<&dyn Helpers>) {
    let (inl, inr) = ([0.0f32; FRAMES], [0.0f32; FRAMES]);
    let (mut outl, mut outr) = ([0.0f32; FRAMES], [0.0f32; FRAMES]);
    let outs: &mut [&mut [f32]] = &mut [&mut outl[..], &mut outr[..]];
    let ins: &[&[f32]] = &[&inl[..], &inr[..]];
    let mut buffer =
        InputOutput::from_slices(tutti_plugin_types::Samples::new(ins[0].len()), ins, outs)
            .expect("equal channels");
    inst.process(
        &mut buffer,
        &ClapProcessContext {
            helpers,
            ..Default::default()
        },
    )
    .expect("block processes");
}

/// `request_exec` with the last processing instance's host, from this thread
/// (`1` accepted, `0` refused, `-1` not offered).
fn request_now(tasks: u32) -> i32 {
    unsafe {
        let f: libloading::Symbol<unsafe extern "C" fn(u32) -> i32> = probe_lib()
            .get(b"tutti_test_plugin_thread_pool_request_now\0")
            .expect("request-now symbol present");
        f(tasks)
    }
}

fn pool(participants: usize) -> WorkerPool {
    WorkerPool::builder()
        .num_threads(participants)
        .build()
        .expect("a worker pool")
}

/// Blocks until the capture shows a request spread over several threads,
/// or a hang guard (not the expected time).
fn until_spread(mut one: impl FnMut()) -> ThreadPoolCapture {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut blocks = 0;
    while (blocks < 50 || capture().spread == 0) && Instant::now() < deadline {
        one();
        blocks += 1;
    }
    capture()
}

/// With no helpers lent (a block inside a spread block), every request is
/// refused, so the plugin runs its tasks itself (`ext/thread-pool.h`: `false`
/// means the host did not run them).
/// Spec: tutti.services.pool#2, tutti.ext-clap-thread-pool.model#4
#[test]
fn with_no_helpers_every_request_is_refused() {
    let _l = PROBE_LOCK.lock();
    let mut inst = load(8, 0, false);
    for _ in 0..4 {
        block(&mut inst, None);
    }
    let cap = capture();
    assert!(cap.host_offers, "the host offers clap.thread-pool");
    assert_eq!((cap.requests, cap.accepted, cap.refused), (4, 0, 4));
}

/// One participant is a pool of one included: `CallerOnly` runs the job once
/// on the caller, so every index runs exactly once and the request is served.
/// Spec: tutti.ext-clap-thread-pool.model#2
#[test]
fn one_participant_runs_every_task_once() {
    let _l = PROBE_LOCK.lock();
    let mut inst = load(8, 0, false);
    for _ in 0..4 {
        block(&mut inst, Some(&CallerOnly));
    }
    let cap = capture();
    assert_eq!(
        (cap.requests, cap.accepted, cap.refused),
        (4, 4, 0),
        "{cap:?}"
    );
    assert_eq!(cap.accepted_incomplete, 0, "{cap:?}");
    assert_eq!(cap.max_threads, 1, "{cap:?}");
}

/// With helpers, every request is accepted; when `request_exec` returns,
/// every task index has run exactly once; and the helpers take part.
/// Spec: clap.ext.thread_pool.host.request_exec, clap.ext.thread_pool.exec, tutti.services.pool#1, tutti.ext-clap-thread-pool.model#2, tutti.ext-clap-thread-pool.header#3, tutti.ext-clap-thread-pool.header#4
#[test]
#[cfg_attr(miri, ignore = "threads and a dlopen'd plugin")]
fn helpers_run_every_task_once_before_the_request_returns() {
    let _l = PROBE_LOCK.lock();
    let mut inst = load(16, 50, false);
    let helpers = pool(4);
    let cap = until_spread(|| block(&mut inst, Some(&helpers)));
    assert!(cap.requests >= 50);
    assert_eq!(cap.accepted, cap.requests, "every request accepted");
    assert_eq!(cap.refused, 0);
    assert_eq!(cap.accepted_incomplete, 0, "a request returned early");
    assert!(
        cap.spread > 0,
        "no request's tasks reached a helper: {cap:?}"
    );
    assert!(cap.max_threads <= 4);
}

/// Helpers that answer `true` having run nothing.
struct RunsNothing;

impl Helpers for RunsNothing {
    fn participants(&self) -> usize {
        2
    }
    fn try_run(&self, _wake: usize, _job: &(dyn Fn(usize) + Sync)) -> bool {
        true
    }
}

/// Helpers that run the job on a second thread while the caller runs it too
/// (two participants drawing from one counter), then answer `true`.
struct Overlapping;

impl Helpers for Overlapping {
    fn participants(&self) -> usize {
        2
    }
    fn try_run(&self, _wake: usize, job: &(dyn Fn(usize) + Sync)) -> bool {
        std::thread::scope(|s| {
            s.spawn(|| job(1));
            job(0);
        });
        true
    }
}

/// Helpers that call the job twice on the caller, then answer `true`.
struct Twice;

impl Helpers for Twice {
    fn participants(&self) -> usize {
        2
    }
    fn try_run(&self, _wake: usize, job: &(dyn Fn(usize) + Sync)) -> bool {
        job(0);
        job(0);
        true
    }
}

/// The caller drains what the helpers left: helpers that answer `true` having
/// run nothing still have every index run exactly once, and so do helpers
/// whose participants overlap or run the job twice.
/// Spec: clap.ext.thread_pool.exec, tutti.ext-clap-thread-pool.model#2
#[test]
#[cfg_attr(miri, ignore = "threads and a dlopen'd plugin")]
fn an_early_true_still_runs_every_index_exactly_once() {
    let _l = PROBE_LOCK.lock();
    let mut inst = load(8, 0, false);
    for _ in 0..4 {
        block(&mut inst, Some(&RunsNothing));
    }
    let cap = capture();
    assert_eq!((cap.requests, cap.accepted), (4, 4), "{cap:?}");
    assert_eq!(cap.accepted_incomplete, 0, "{cap:?}");
    assert_eq!(cap.max_threads, 1, "the caller ran them all: {cap:?}");
    for _ in 0..4 {
        block(&mut inst, Some(&Overlapping));
    }
    let cap = capture();
    assert_eq!((cap.requests, cap.accepted), (8, 8), "{cap:?}");
    assert_eq!(cap.accepted_incomplete, 0, "{cap:?}");
    // The probe flags an index whose run count is not exactly 1, so a
    // duplicate run counts as incomplete.
    for _ in 0..4 {
        block(&mut inst, Some(&Twice));
    }
    let cap = capture();
    assert_eq!((cap.requests, cap.accepted), (12, 12), "{cap:?}");
    assert_eq!(cap.accepted_incomplete, 0, "no index ran twice: {cap:?}");
}

/// A request from inside a task — on a helper, or on the caller while its
/// request runs — is refused: the header says it "can't be called ... from
/// the thread pool".
///
/// Spec: tutti.services.pool#4, tutti.services.pool#5, tutti.ext-clap-thread-pool.header#2
#[test]
#[cfg_attr(miri, ignore = "threads and a dlopen'd plugin")]
fn a_request_from_inside_a_task_is_refused() {
    let _l = PROBE_LOCK.lock();
    let mut inst = load(8, 0, true);
    let helpers = pool(4);
    for _ in 0..50 {
        block(&mut inst, Some(&helpers));
    }
    let cap = capture();
    assert_eq!(cap.accepted, 50);
    assert_eq!(cap.nested_refused, 50, "{cap:?}");
    assert_eq!(cap.nested_accepted, 0);
}

/// The plugin's `process` called from a participant of a job already
/// running on the same pool — a parallel graph block's worker — has its
/// request refused rather than waiting on the job it was made from: the
/// block returns (no deadlock), and the plugin runs its tasks itself.
///
/// Spec: tutti.services.pool#2, tutti.ext-clap-thread-pool.header#1
#[test]
#[cfg_attr(miri, ignore = "threads and a dlopen'd plugin")]
fn a_request_from_a_pool_worker_is_refused() {
    let _l = PROBE_LOCK.lock();
    let shared = pool(4);
    let mut inst = load(16, 0, false);
    let slot = Mutex::new(&mut inst);
    let processed = std::sync::atomic::AtomicU32::new(0);
    for _ in 0..50 {
        // The outer job stands for a graph block: the participant that
        // takes the plugin runs its `process` inside the job.
        shared.run(4, &|_| {
            if let Some(mut inst) = slot.try_lock() {
                block(&mut inst, Some(&shared));
                processed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
    }
    let cap = capture();
    assert_eq!(processed.into_inner(), cap.requests);
    assert!(cap.requests >= 50, "{cap:?}");
    assert_eq!((cap.accepted, cap.refused), (0, cap.requests), "{cap:?}");
}

/// A request naming another instance's host is refused, even from inside
/// this instance's `process` on the thread serving its request.
///
/// Spec: tutti.services.pool#2, tutti.ext-clap-thread-pool.amb#2
#[test]
fn a_request_naming_another_instance_is_refused() {
    let _l = PROBE_LOCK.lock();
    let mut a = load(4, 0, false);
    let mut b = load(4, 0, false);
    block(&mut b, Some(&CallerOnly));
    switch_bool(b"tutti_test_plugin_set_thread_pool_foreign\0", true);
    // `a` names `b`'s host, then `b` names `a`'s.
    block(&mut a, Some(&CallerOnly));
    block(&mut b, Some(&CallerOnly));
    switch_bool(b"tutti_test_plugin_set_thread_pool_foreign\0", false);
    let cap = capture();
    assert_eq!(
        (cap.requests, cap.accepted, cap.refused),
        (3, 1, 2),
        "{cap:?}"
    );
}

/// A request made after `process` returned is refused, even on the thread
/// that called `process` and with the instance's own host: the request is
/// served only for the span of the call.
/// Spec: clap.ext.thread_pool.host.request_exec, tutti.services.pool#2, tutti.ext-clap-thread-pool.header#5
#[test]
fn a_request_after_process_returns_is_refused() {
    let _l = PROBE_LOCK.lock();
    let mut inst = load(4, 0, false);
    block(&mut inst, Some(&CallerOnly));
    assert_eq!(capture().accepted, 1, "the block itself is served");
    assert_eq!(request_now(4), 0, "a request outside `process` is refused");
    let from_another = std::thread::spawn(|| request_now(4)).join().unwrap();
    assert_eq!(from_another, 0, "and from another thread");
}

/// The helpers, gated: every participant's share of a job runs inside
/// `assert_no_alloc`, helpers included.
struct GatedHelpers(WorkerPool);

impl Helpers for GatedHelpers {
    fn participants(&self) -> usize {
        self.0.participants()
    }
    fn try_run(&self, wake: usize, job: &(dyn Fn(usize) + Sync)) -> bool {
        self.0
            .try_run(wake, &|i| assert_no_alloc::assert_no_alloc(|| job(i)))
    }
}

fn gated(participants: usize) -> GatedHelpers {
    GatedHelpers(
        WorkerPool::builder()
            .num_threads(participants)
            .spin_budget(Duration::from_micros(1))
            .idle(Duration::from_micros(1))
            .build()
            .expect("a worker pool"),
    )
}

/// Serving requests allocates nothing on the audio thread or on the
/// helpers that run the tasks.
#[test]
#[cfg_attr(miri, ignore = "threads and a dlopen'd plugin")]
fn serving_requests_does_not_allocate() {
    let _l = PROBE_LOCK.lock();
    let mut inst = load(16, 20, false);
    let helpers = gated(4);
    // Warm-up outside the gate: the first block starts processing.
    block(&mut inst, Some(&helpers));
    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..200 {
            block(&mut inst, Some(&helpers));
        }
    });
    let cap = capture();
    assert_eq!(cap.accepted, 201);
    assert_eq!(cap.accepted_incomplete, 0);
}

/// A task that logs through `clap.log` is held to the audio thread's rules on
/// whichever thread runs it, since the audio thread waits for it: the line
/// is counted as lost, not formatted, printed and kept (which allocates
/// and locks).
#[test]
#[cfg_attr(miri, ignore = "threads and a dlopen'd plugin")]
fn a_task_that_logs_does_not_allocate() {
    let _l = PROBE_LOCK.lock();
    let mut inst = load(16, 20, false);
    let helpers = gated(4);
    block(&mut inst, Some(&helpers));
    switch_bool(b"tutti_test_plugin_set_thread_pool_log\0", true);
    let lost = tutti_plugin_types::Control::log_lines_lost(inst.loaded()).lost;
    assert_no_alloc::assert_no_alloc(|| {
        for _ in 0..200 {
            block(&mut inst, Some(&helpers));
        }
    });
    switch_bool(b"tutti_test_plugin_set_thread_pool_log\0", false);
    let cap = capture();
    assert_eq!(cap.accepted, 201);
    assert!(cap.spread > 0, "no task reached a helper: {cap:?}");
    assert_eq!(
        tutti_plugin_types::Control::log_lines_lost(inst.loaded()).lost - lost,
        200 * 16
    );
}
