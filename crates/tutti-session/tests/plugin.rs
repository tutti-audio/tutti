//! Plugins in a session, over the test plugin of `tutti-plugin` in its CLAP form, rendered
//! without a sound card.
//!
//! A plugin's server is this program, started from its main thread, so there is no harness: the
//! cases run one after another on `main`. Build the plugin first:
//! `cargo build -p tutti-session-test-plugin`. Name a part of a case to run that one alone.

#[cfg(not(target_family = "wasm"))]
mod cases {
    use std::path::{Path, PathBuf};
    use std::thread;
    use std::time::{Duration, Instant};

    use tutti_session::tutti_graph::Samples;
    use tutti_session::tutti_plugin_client::Timeouts;
    use tutti_session::{
        ChildProgram, IntoPatch, Key, Offline, PatchError, Plugin, PluginControls, PluginErrorKind,
        Plugins, ServerProgram, Session, Speakers, plugin, wire,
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

    /// Waits until `is_so` is true, which something of another thread or process makes it.
    fn wait_until(what: &str, is_so: impl Fn() -> bool) {
        let start = Instant::now();
        while !is_so() {
            assert!(start.elapsed() < DEADLINE, "never: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The processes that this one started and that still run.
    #[cfg(target_os = "linux")]
    fn count_running_children() -> usize {
        let own = std::process::id().to_string();
        let processes = std::fs::read_dir("/proc").expect("the processes");
        processes
            .filter_map(|process| {
                let stat = std::fs::read_to_string(process.ok()?.path().join("stat")).ok()?;
                // "pid (name) state parent ..", and a name may hold anything.
                let mut fields = stat.rsplit_once(") ")?.1.split(' ');
                let state = fields.next()?;
                let parent = fields.next()?;
                (parent == own && state != "Z").then_some(())
            })
            .count()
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
        use std::os::unix::fs::PermissionsExt;

        wait_until("the cases before are gone", || {
            count_running_children() == 0
        });
        // A server that never answers, so that the load is still under way when it is dropped.
        let program = test.file.with_file_name("silent-server");
        std::fs::write(&program, "#!/bin/sh\nexec sleep 600 >/dev/null 2>&1\n").expect("a program");
        let permissions = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&program, permissions).expect("a program to run");
        let timeouts = Timeouts::new().with_spawn(Duration::from_secs(600));
        let plugins = Plugins::new(ServerProgram::at(program)).with_timeouts(timeouts);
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
