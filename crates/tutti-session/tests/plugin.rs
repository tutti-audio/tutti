//! Plugins in a session, over the test plugin of `tutti-plugin` in its CLAP form, rendered
//! without a sound card.
//!
//! A plugin's server is this program, started from its main thread, so there is no harness: the
//! cases run one after another on `main`. Build the plugin first:
//! `cargo build -p tutti-session-test-plugin`. Name a part of a case to run that one alone.

#[cfg(not(target_family = "wasm"))]
mod cases {
    use std::future::Future;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::sync::{Arc, mpsc};
    use std::task::{Context, Wake, Waker};
    use std::thread;
    use std::time::{Duration, Instant};

    use tutti_session::tutti_graph::Samples;
    use tutti_session::tutti_plugin_client::Timeouts;
    use tutti_session::{
        ChildProgram, IntoPatch, Key, Offline, PatchError, Plugin, PluginControls, PluginErrorKind,
        PluginSource, Plugins, SavedPlugin, ServerProgram, Session, Speakers, WaitTimeoutError,
        plugin, wire,
    };
    use tutti_units::Normalized;

    const SYNTH: Key<PluginControls> = Key::new(1);
    const OTHER: Key<PluginControls> = Key::new(2);

    const DEADLINE: Duration = Duration::from_secs(60);

    /// What every case loads: the test plugin in a file of its own.
    pub(crate) struct TestPlugin {
        program: ChildProgram,
        file: PathBuf,
    }

    impl TestPlugin {
        pub(crate) fn new(program: ChildProgram) -> Self {
            let name = format!(
                "{}tutti_session_test_plugin{}",
                std::env::consts::DLL_PREFIX,
                std::env::consts::DLL_SUFFIX
            );
            let program_path = std::env::current_exe().expect("this program has a path");
            let library = program_path
                .ancestors()
                .skip(1)
                .map(|folder| folder.join(&name))
                .find(|path| path.is_file())
                .expect("run `cargo build -p tutti-session-test-plugin` first");
            let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("session-plugin");
            std::fs::create_dir_all(&folder).expect("a folder for the plugin");
            let file = folder.join("test.clap");
            std::fs::copy(library, &file).expect("the plugin is copied");
            Self { program, file }
        }

        fn session(&self) -> (Session, Offline<u32>) {
            let plugins = Plugins::new(&self.program);
            Session::builder()
                .plugins(plugins)
                .offline()
                .expect("a session")
        }

        fn load(&self, session: &Session) -> Plugin {
            let mut loading = session.load_plugin(self.file.as_path());
            loading.wait_timeout(DEADLINE).expect("the plugin loads")
        }
    }

    /// The plugin at `SYNTH`, heard. It puts out a level whatever it is given.
    fn sound(synth: &Plugin) -> impl IntoPatch<u32> + use<> {
        (plugin(SYNTH, synth), wire(SYNTH, Speakers))
    }

    fn render(offline: &mut Offline<u32>) -> f32 {
        let mut peak = 0.0_f32;
        offline.render(Samples::new(4_096), |block| {
            peak = block
                .plane(0)
                .iter()
                .fold(peak, |peak, value| peak.max(value.abs()));
        });
        peak
    }

    fn gain(session: &Session, synth: &Plugin, key: Key<PluginControls>) -> f64 {
        let controls = session.controls(key).expect("the plugin is patched");
        let gain = synth.parameter_named("Gain").expect("it has a gain");
        let gain = controls.now().params.param(gain).expect("and a knob of it");
        gain.load().get()
    }

    fn set_gain(session: &Session, synth: &Plugin, key: Key<PluginControls>, value: f64) {
        let controls = session.controls(key).expect("the plugin is patched");
        let gain = synth.parameter_named("Gain").expect("it has a gain");
        let gain = controls.now().params.param(gain).expect("and a knob of it");
        gain.store(Normalized::new(value).expect("in range"));
    }

    fn assert_near(value: f64, expected: f64) {
        assert!((value - expected).abs() < 1e-6, "{value}, not {expected}");
    }

    /// Stops the plugins' processes where they are, as one that hangs.
    #[cfg(target_os = "linux")]
    fn stop_children() {
        for id in list_running_children() {
            let stopped = std::process::Command::new("kill")
                .args(["-STOP", &id])
                .status()
                .expect("kill runs");
            assert!(stopped.success());
        }
    }

    /// A server that never answers, so that a load over it stays under way.
    #[cfg(target_os = "linux")]
    fn silent_program(beside: &Path) -> ServerProgram {
        use std::os::unix::fs::PermissionsExt;

        let program = beside.with_file_name("silent-server");
        let script = "#!/bin/sh\nexec sleep 600 >/dev/null 2>&1\n";
        std::fs::write(&program, script).expect("a program");
        let permissions = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&program, permissions).expect("a program to run");
        ServerProgram::at(program)
    }

    #[cfg(target_os = "linux")]
    fn silent_timeouts() -> Timeouts {
        Timeouts::new().with_spawn(Duration::from_secs(600))
    }

    fn save(synth: &Plugin) -> SavedPlugin {
        synth.save().wait_timeout(DEADLINE).expect("it saves")
    }

    /// A project with the plugin at a gain of its own.
    fn save_with_gain(test: &TestPlugin, value: f64) -> SavedPlugin {
        let (session, mut offline) = test.session();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        set_gain(&session, &synth, SYNTH, value);
        render(&mut offline);
        save(&synth)
    }

    fn saved_gain(saved: &SavedPlugin) -> f64 {
        let gain = saved.slot.params.iter().find(|param| param.name == "Gain");
        gain.expect("the gain is saved").value.get()
    }

    /// Waits until `is_so` is true, which something of another thread or process makes it.
    fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
        let start = Instant::now();
        while !is_so() {
            assert!(start.elapsed() < DEADLINE, "never: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The processes that this one started and that still run.
    #[cfg(target_os = "linux")]
    fn list_running_children() -> Vec<String> {
        let own = std::process::id().to_string();
        let processes = std::fs::read_dir("/proc").expect("the processes");
        processes
            .filter_map(|process| {
                let process = process.ok()?;
                let stat = std::fs::read_to_string(process.path().join("stat")).ok()?;
                // "pid (name) state parent ..", and a name may hold anything.
                let mut fields = stat.rsplit_once(") ")?.1.split(' ');
                let state = fields.next()?;
                let parent = fields.next()?;
                let is_running = parent == own && state != "Z";
                is_running.then(|| process.file_name().to_string_lossy().into_owned())
            })
            .collect()
    }

    #[cfg(target_os = "linux")]
    fn count_running_children() -> usize {
        list_running_children().len()
    }

    /// The threads of this process whose name begins with `name`.
    #[cfg(target_os = "linux")]
    fn count_threads(name: &str) -> usize {
        let threads = std::fs::read_dir("/proc/self/task").expect("the threads");
        threads
            .filter_map(|thread| std::fs::read_to_string(thread.ok()?.path().join("comm")).ok())
            .filter(|thread| thread.starts_with(name))
            .count()
    }

    fn loads_a_plugin(test: &TestPlugin) {
        let (session, _offline) = test.session();
        let synth = test.load(&session);
        let gain = synth.parameter_named("Gain").expect("it has a gain");
        assert_eq!(synth.parameter_name(gain).as_deref(), Some("Gain"));
        assert_eq!(synth.parameter_named("No Such Knob"), None);
    }

    fn says_that_it_loads_no_plugin(test: &TestPlugin) {
        let (session, _offline) = Session::builder().offline::<u32>().expect("a session");
        let error = session
            .load_plugin(test.file.as_path())
            .wait()
            .expect_err("there is nothing to load with");
        assert_eq!(error.kind(), PluginErrorKind::Unsupported);
        assert!(
            error.to_string().contains("SessionBuilder::plugins"),
            "{error}"
        );
    }

    fn says_why_a_file_that_is_not_there_does_not_load(test: &TestPlugin) {
        let (session, _offline) = test.session();
        let mut loading = session.load_plugin(test.file.with_file_name("missing.clap"));
        let error = loading.wait_timeout(DEADLINE).expect_err("no such file");
        assert!(error.to_string().contains("missing.clap"), "{error}");
        #[cfg(target_os = "linux")]
        wait_until("the server ends", || count_running_children() == 0);
    }

    #[cfg(target_os = "linux")]
    fn ends_the_process_and_the_threads_with_the_last_handle(test: &TestPlugin) {
        wait_until("the cases before are gone", || {
            count_running_children() == 0 && count_threads("tutti-plugin") == 0
        });
        let (session, offline) = test.session();
        assert_eq!(count_threads("tutti-plugin"), 0, "no plugin yet");
        let synth = test.load(&session);
        let second = test.load(&session);
        assert_eq!(count_running_children(), 2);
        // One thread for all the plugins of a session, and one that wakes it.
        assert_eq!(count_threads("tutti-plugin"), 2);
        let clone = synth.clone();
        drop(synth);
        drop(second);
        wait_until("the second server ends", || count_running_children() == 1);
        // A plugin outlives its session.
        drop(offline);
        drop(session);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(count_running_children(), 1);
        assert_eq!(count_threads("tutti-plugin"), 2);
        drop(clone);
        wait_until("the server and the threads end", || {
            count_running_children() == 0 && count_threads("tutti-plugin") == 0
        });
    }

    #[cfg(target_os = "linux")]
    fn stops_a_load_whose_task_is_dropped(test: &TestPlugin) {
        wait_until("the cases before are gone", || {
            count_running_children() == 0
        });
        let plugins = Plugins::new(silent_program(&test.file)).with_timeouts(silent_timeouts());
        let (session, _offline) = Session::builder()
            .plugins(plugins)
            .offline::<u32>()
            .expect("a session");
        let loading = session.load_plugin(test.file.as_path());
        wait_until("the server starts", || count_running_children() == 1);
        drop(loading);
        wait_until("it ends", || count_running_children() == 0);
    }

    fn plays_a_plugin_in_a_patch(test: &TestPlugin) {
        let (session, mut offline) = test.session();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        assert!(render(&mut offline) > 0.0);
        set_gain(&session, &synth, SYNTH, 0.75);
        assert_near(gain(&session, &synth, SYNTH), 0.75);
        // The knobs are saved with the plugin, not with the session.
        assert!(session.values().get(SYNTH.id()).is_none());
        // Under another key it is the same plugin, with its knobs.
        session
            .patch((plugin(OTHER, &synth), wire(OTHER, Speakers)))
            .expect("it moves");
        assert!(render(&mut offline) > 0.0);
        assert_near(gain(&session, &synth, OTHER), 0.75);
    }

    fn refuses_one_plugin_under_two_keys(test: &TestPlugin) {
        let (session, mut offline) = test.session();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        let refused = session.patch((sound(&synth), plugin(OTHER, &synth)));
        assert!(
            matches!(
                refused,
                Err(PatchError::DuplicatePlugin {
                    first: 1,
                    second: 2
                })
            ),
            "{refused:?}"
        );
        assert!(render(&mut offline) > 0.0);

        // The same file loaded again is another plugin.
        let twin = test.load(&session);
        session
            .patch((sound(&synth), plugin(OTHER, &twin)))
            .expect("they are two plugins");
    }

    fn refuses_the_plugin_of_another_session(test: &TestPlugin) {
        let (session, _offline) = test.session();
        let (other, _other_offline) = test.session();
        let synth = test.load(&session);
        let refused = other.patch(sound(&synth));
        assert!(
            matches!(refused, Err(PatchError::PluginElsewhere(1))),
            "{refused:?}"
        );
    }

    fn leaves_the_plugin_where_it_plays_when_a_patch_is_refused(test: &TestPlugin) {
        let (session, mut offline) = test.session();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        assert!(render(&mut offline) > 0.0);
        // Under another key it would get a new node, which is made before the graph sees the
        // circle that its wire closes.
        let refused = session.patch((plugin(OTHER, &synth), wire(OTHER, OTHER)));
        assert!(
            matches!(refused, Err(PatchError::Circle { .. })),
            "{refused:?}"
        );
        assert!(render(&mut offline) > 0.0);
        session.patch(sound(&synth)).expect("it patches");
        assert!(render(&mut offline) > 0.0);
    }

    fn gives_another_plugin_no_value_of_the_one_before(test: &TestPlugin) {
        let (session, mut offline) = test.session();
        let first = test.load(&session);
        let second = test.load(&session);
        session.patch(sound(&second)).expect("it patches");
        let own = gain(&session, &second, SYNTH);
        session.patch(sound(&first)).expect("it patches");
        set_gain(&session, &first, SYNTH, 0.9);
        render(&mut offline);
        session.patch(sound(&second)).expect("it patches");
        assert_near(gain(&session, &second, SYNTH), own);
    }

    fn opens_a_saved_project_with_its_values(test: &TestPlugin) {
        let written = serde_json::to_string(&save_with_gain(test, 0.75)).expect("serde");
        let saved: SavedPlugin = serde_json::from_str(&written).expect("serde");
        assert_near(saved_gain(&saved), 0.75);

        let (session, mut offline) = test.session();
        let synth = session.load_saved_plugin(&saved);
        // At once, before anything is loaded.
        assert_eq!(*synth.source(), saved.source);
        assert!(synth.parameter_named("Gain").is_some());
        session.patch(sound(&synth)).expect("it patches");
        assert_near(gain(&session, &synth, SYNTH), 0.75);
        wait_until("it plays", || render(&mut offline) > 0.0);
        assert_near(saved_gain(&save(&synth)), 0.75);
        assert_near(gain(&session, &synth, SYNTH), 0.75);
    }

    fn saves_a_plugin_that_is_loading(test: &TestPlugin) {
        let project = save_with_gain(test, 0.75);
        let (session, _offline) = test.session();
        let synth = session.load_saved_plugin(&project);
        // Saved over and over from before the plugin's process runs until well after.
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(500) {
            assert_near(saved_gain(&save(&synth)), 0.75);
        }
    }

    fn keeps_what_it_was_given_of_a_plugin_that_is_not_there(test: &TestPlugin) {
        let mut project = save_with_gain(test, 0.75);
        project.source = PluginSource::new("/no/such/plugin.clap");
        let (session, mut offline) = test.session();
        let synth = session.load_saved_plugin(&project);
        session.patch(sound(&synth)).expect("it patches");
        render(&mut offline);
        assert_eq!(save(&synth).slot.params, project.slot.params);

        // Also in a session that loads no plugins at all.
        let (without, _offline) = Session::builder().offline::<u32>().expect("a session");
        let synth = without.load_saved_plugin(&project);
        assert_eq!(save(&synth), project);
    }

    /// A save keeps its plugin, and ends after the session and every handle are gone.
    fn ends_a_save_after_everything_else_is_dropped(test: &TestPlugin) {
        let (session, offline) = test.session();
        let synth = test.load(&session);
        let mut saving = synth.save();
        drop((synth, session, offline));
        let saved = saving.wait_timeout(DEADLINE).expect("it saves");
        assert!(saved.slot.state.is_some());
    }

    #[cfg(target_os = "linux")]
    fn fails_a_save_of_a_plugin_that_hangs_with_what_is_known(test: &TestPlugin) {
        wait_until("the cases before are gone", || {
            count_running_children() == 0
        });
        // A save counts as one of the calls that may take long.
        let limit = Duration::from_secs(5);
        let timeouts = Timeouts::new().with_call(limit).with_load(limit);
        let plugins = Plugins::new(&test.program).with_timeouts(timeouts);
        let (session, _offline) = Session::builder()
            .plugins(plugins)
            .offline::<u32>()
            .expect("a session");
        let synth = test.load(&session);
        save(&synth);
        stop_children();
        let failed = synth.save().wait_timeout(DEADLINE);
        let Err(WaitTimeoutError::Failed(error)) = failed else {
            panic!("{failed:?}");
        };
        assert!(error.saved().slot.state.is_some(), "the last state");
        assert!(!error.saved().slot.params.is_empty());
    }

    /// A task that is done wakes code of the app, which may call the session.
    fn lets_what_a_save_wakes_patch(test: &TestPlugin) {
        struct Patches {
            session: Session,
            synth: Plugin,
            patched: mpsc::Sender<bool>,
        }

        impl Wake for Patches {
            fn wake(self: Arc<Self>) {
                let patched = self.session.patch(sound(&self.synth)).is_ok();
                let _ = self
                    .patched
                    .send(patched && self.synth.parameter_named("Gain").is_some());
            }
        }

        let (session, _offline) = test.session();
        let synth = test.load(&session);
        let (patched, is_patched) = mpsc::channel();
        let app = Patches {
            session: session.clone(),
            synth: synth.clone(),
            patched,
        };
        let waker = Waker::from(Arc::new(app));
        let mut context = Context::from_waker(&waker);
        // A save that the plugin answers before it is first polled wakes nothing: ask again.
        // Kept, as a task that is dropped wakes nothing.
        let pending = (0..100).find_map(|_| {
            let mut saving = synth.save();
            let first = Pin::new(&mut saving).poll(&mut context);
            first.is_pending().then_some(saving)
        });
        assert!(
            pending.is_some(),
            "every save is answered before it is polled"
        );
        assert_eq!(is_patched.recv_timeout(DEADLINE), Ok(true));
    }

    #[cfg(target_os = "linux")]
    fn stops_the_load_of_a_saved_plugin_that_is_dropped(test: &TestPlugin) {
        let project = save_with_gain(test, 0.5);
        wait_until("the cases before are gone", || {
            count_running_children() == 0
        });
        let plugins = Plugins::new(silent_program(&test.file)).with_timeouts(silent_timeouts());
        let (session, _offline) = Session::builder()
            .plugins(plugins)
            .offline::<u32>()
            .expect("a session");
        let synth = session.load_saved_plugin(&project);
        wait_until("it starts", || count_running_children() == 1);
        drop(synth);
        wait_until("it ends", || count_running_children() == 0);
    }

    type Case = (&'static str, fn(&TestPlugin));

    pub(crate) const CASES: &[Case] = &[
        ("loads_a_plugin", loads_a_plugin),
        ("plays_a_plugin_in_a_patch", plays_a_plugin_in_a_patch),
        (
            "refuses_one_plugin_under_two_keys",
            refuses_one_plugin_under_two_keys,
        ),
        (
            "refuses_the_plugin_of_another_session",
            refuses_the_plugin_of_another_session,
        ),
        (
            "leaves_the_plugin_where_it_plays_when_a_patch_is_refused",
            leaves_the_plugin_where_it_plays_when_a_patch_is_refused,
        ),
        (
            "opens_a_saved_project_with_its_values",
            opens_a_saved_project_with_its_values,
        ),
        (
            "saves_a_plugin_that_is_loading",
            saves_a_plugin_that_is_loading,
        ),
        (
            "keeps_what_it_was_given_of_a_plugin_that_is_not_there",
            keeps_what_it_was_given_of_a_plugin_that_is_not_there,
        ),
        (
            "ends_a_save_after_everything_else_is_dropped",
            ends_a_save_after_everything_else_is_dropped,
        ),
        ("lets_what_a_save_wakes_patch", lets_what_a_save_wakes_patch),
        (
            "gives_another_plugin_no_value_of_the_one_before",
            gives_another_plugin_no_value_of_the_one_before,
        ),
        ("says_that_it_loads_no_plugin", says_that_it_loads_no_plugin),
        (
            "says_why_a_file_that_is_not_there_does_not_load",
            says_why_a_file_that_is_not_there_does_not_load,
        ),
        #[cfg(target_os = "linux")]
        (
            "ends_the_process_and_the_threads_with_the_last_handle",
            ends_the_process_and_the_threads_with_the_last_handle,
        ),
        #[cfg(target_os = "linux")]
        (
            "fails_a_save_of_a_plugin_that_hangs_with_what_is_known",
            fails_a_save_of_a_plugin_that_hangs_with_what_is_known,
        ),
        #[cfg(target_os = "linux")]
        (
            "stops_the_load_of_a_saved_plugin_that_is_dropped",
            stops_the_load_of_a_saved_plugin_that_is_dropped,
        ),
        #[cfg(target_os = "linux")]
        (
            "stops_a_load_whose_task_is_dropped",
            stops_a_load_whose_task_is_dropped,
        ),
    ];
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    // First: in the process of a plugin this never returns.
    let program = tutti_session::ChildProgram::init().expect("this program serves plugins");
    let filter = std::env::args()
        .skip(1)
        .find(|argument| !argument.starts_with('-'));
    let test = cases::TestPlugin::new(program);
    let mut failed = Vec::new();
    for &(name, case) in cases::CASES {
        if filter
            .as_deref()
            .is_some_and(|filter| !name.contains(filter))
        {
            continue;
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| case(&test)));
        println!("{name}: {}", if result.is_ok() { "ok" } else { "FAILED" });
        if result.is_err() {
            failed.push(name);
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}

#[cfg(target_family = "wasm")]
fn main() {}
