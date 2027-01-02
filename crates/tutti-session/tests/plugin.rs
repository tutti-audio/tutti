//! Plugins in a session, over the test plugin of `tutti-plugin` in its CLAP form, rendered
//! without a sound card.
//!
//! A plugin's server is this program, started from its main thread, so there is no harness: the
//! cases run one after another on `main`. Build the plugin first:
//! `cargo build -p tutti-session-test-plugin`. Name a part of a case to run that one alone.

#[cfg(not(target_family = "wasm"))]
#[path = "plugin_support/app_window.rs"]
mod app_window;

#[cfg(not(target_family = "wasm"))]
mod cases {
    use std::future::Future;
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::ptr::NonNull;
    use std::sync::{Arc, mpsc};
    use std::task::{Context, Wake, Waker};
    use std::thread;
    use std::time::{Duration, Instant};

    #[cfg(feature = "export")]
    use std::io::Cursor;
    use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
    #[cfg(target_os = "linux")]
    use tutti_session::ServerProgram;
    #[cfg(feature = "export")]
    use tutti_session::tutti_buffers::AudioBuf;
    #[cfg(feature = "export")]
    use tutti_session::tutti_export::{ExportOptions, WavOptions, WavSampleFormat};
    #[cfg(feature = "export")]
    use tutti_session::tutti_graph::SampleRate;
    use tutti_session::tutti_graph::Samples;
    #[cfg(target_os = "linux")]
    use tutti_session::tutti_plugin_client::Timeouts;
    use tutti_session::tutti_plugin_client::raw_window_handle::{
        RawWindowHandle, WaylandWindowHandle, XlibWindowHandle,
    };
    use tutti_session::tutti_plugin_slot::Epoch;
    use tutti_session::tutti_plugin_slot::tutti_plugin_types::Activation;
    use tutti_session::tutti_timeline::At;
    use tutti_session::tutti_timeline::tutti_units::Beat;
    use tutti_session::tutti_ump::Message;
    use tutti_session::tutti_ump::midi1::{MidiChannel, channel_voice::NoteNumber};
    use tutti_session::tutti_ump::midi2::{ChannelVoice, Velocity};
    use tutti_session::{
        ChildProgram, Event, Events, IntoPatch, Key, Offline, PatchError, Plugin, PluginControls,
        PluginErrorKind, PluginEvent, PluginSource, Plugins, SavedPlugin, Session, Speakers,
        WaitTimeoutError, node, plugin, wire,
    };
    #[cfg(feature = "export")]
    use tutti_session::{ClipConfig, ClipControls, ClipSound, ExportConfig, ExportError, clip};
    use tutti_session::{EditorSize, PluginNotice, Task, TryWaitError};
    use tutti_session::{NotesControls, notes};
    use tutti_shared_plugin::transcript::{self, Saved};

    use super::app_window::{AppWindow, Handle};
    use tutti_units::{Amplitude, Hz, Normalized};

    /// The test plugin's script that passes its input on late.
    const PASSES_ITS_INPUT_LATE: u32 = 1;

    const TONE: Key<OscillatorControls> = Key::new(3);
    const SYNTH: Key<PluginControls> = Key::new(1);
    const OTHER: Key<PluginControls> = Key::new(2);
    const KEYS: Key<NotesControls> = Key::new(5);
    #[cfg(feature = "export")]
    const COUNT: Key<ClipControls> = Key::new(4);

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
            // Of its own for each run: another one may still have its file loaded.
            let file = folder.join(format!("test-{}.clap", std::process::id()));
            std::fs::copy(library, &file).expect("the plugin is copied");
            Self { program, file }
        }

        /// Takes the plugin's file away, where the system lets it go.
        pub(crate) fn remove_file(&self) {
            let _ = std::fs::remove_file(&self.file);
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

    fn make_tone() -> (Oscillator<f32>, OscillatorControls) {
        let level = Amplitude::new(0.1).expect("in range");
        Oscillator::new(OscillatorWave::Sine, Hz::new(440.0), level)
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

    /// Lets the processes that [`stop_children`] stopped go on.
    #[cfg(target_os = "linux")]
    fn continue_children() {
        for id in list_running_children() {
            let continued = std::process::Command::new("kill")
                .args(["-CONT", &id])
                .status()
                .expect("kill runs");
            assert!(continued.success());
        }
    }

    /// A server that never answers, so that a load over it stays under way.
    #[cfg(target_os = "linux")]
    fn silent_program(beside: &Path) -> ServerProgram {
        static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        // A file of its own, as one that runs cannot be written.
        let number = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let program = beside.with_file_name(format!("silent-server-{number}"));
        // Written by another process: a file that this one has open to write is in every process
        // that another thread starts meanwhile, and cannot be run until those are gone.
        let script = "#!/bin/sh\nexec sleep 600 >/dev/null 2>&1\n";
        let made = std::process::Command::new("sh")
            .args(["-c", "printf '%s' \"$1\" > \"$0\" && chmod 755 \"$0\""])
            .arg(&program)
            .arg(script)
            .status()
            .expect("sh runs");
        assert!(made.success());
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

    /// The epoch of the plugin that the node at `key` was made for.
    fn made_for(session: &Session, key: Key<PluginControls>) -> Epoch {
        let controls = session.controls(key).expect("the plugin is patched");
        controls.now().node_epoch()
    }

    /// A project whose plugin passes its input on [`LATE`] samples late, which the ports that are
    /// saved with it do not say: a node made before it is loaded does not fit it.
    fn save_late(test: &TestPlugin) -> SavedPlugin {
        let mut saved = save_with_gain(test, 0.5);
        let state = saved.slot.state.as_mut().expect("a state");
        let had = transcript::parse(&state.component).expect("the test plugin's state");
        state.component = transcript::encode(&Saved {
            word: PASSES_ITS_INPUT_LATE,
            values: had.values,
            ..Saved::default()
        });
        saved
    }

    /// Waits until `is_so` is true, which something of another thread or process makes it.
    fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
        let start = Instant::now();
        while !is_so() {
            assert!(start.elapsed() < DEADLINE, "never: {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits for `ready` of the plugin, which ends within [`DEADLINE`].
    fn ready(synth: &Plugin) -> Result<(), PluginErrorKind> {
        let mut readying = synth.ready();
        match readying.wait_timeout(DEADLINE) {
            Ok(()) => Ok(()),
            Err(WaitTimeoutError::Failed(error)) => Err(error.kind()),
            Err(error) => panic!("never ready: {error:?}"),
        }
    }

    /// The next event of a plugin that `is_it` takes, with its key.
    fn next_plugin_event(
        events: &mut Events<Event<u32>>,
        mut is_it: impl FnMut(&PluginEvent) -> bool,
    ) -> u32 {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < DEADLINE, "the event was not sent");
            let soon = Duration::from_millis(100);
            if let Ok(Event::Plugin { id, event, .. }) = events.wait_next_timeout(soon)
                && is_it(&event)
            {
                return id;
            }
        }
    }

    fn is_ready_once_the_node_is_made_for_the_plugin(test: &TestPlugin) {
        let project = save_late(test);
        let (session, _offline) = test.session();
        let mut events = session.events();
        let synth = session.load_saved_plugin(&project);
        session.patch(sound(&synth)).expect("it patches");
        let first = made_for(&session, SYNTH);
        assert_eq!(ready(&synth), Ok(()));
        // The node was made again by then, and the event says under which key the plugin is.
        assert_ne!(made_for(&session, SYNTH), first);
        let id = next_plugin_event(&mut events, |event| matches!(event, PluginEvent::Loaded));
        assert_eq!(&id, SYNTH.id());
    }

    fn keeps_what_failed_until_a_patch_has_the_plugin(test: &TestPlugin) {
        let mut project = save_with_gain(test, 0.5);
        project.source = PluginSource::new(test.file.with_file_name("gone.clap"));
        let (session, _offline) = test.session();
        let mut events = session.events();
        let synth = session.load_saved_plugin(&project);
        let error = ready(&synth).expect_err("there is no such file");
        assert!(
            events.try_next().is_none(),
            "there is no key to say it with"
        );
        session.patch(sound(&synth)).expect("it patches");
        let id = next_plugin_event(
            &mut events,
            |event| matches!(event, PluginEvent::Failed(failed) if failed.kind() == error),
        );
        assert_eq!(&id, SYNTH.id());
    }

    #[cfg(target_os = "linux")]
    fn tells_a_plugin_that_ended_and_loads_it_again(test: &TestPlugin) {
        let (session, mut offline) = test.session();
        let mut events = session.events();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        set_gain(&session, &synth, SYNTH, 0.25);
        assert!(render(&mut offline) > 0.0);
        save(&synth);
        for id in list_running_children() {
            let killed = std::process::Command::new("kill")
                .args(["-KILL", &id])
                .status()
                .expect("kill runs");
            assert!(killed.success());
        }
        let id = next_plugin_event(&mut events, |event| matches!(event, PluginEvent::Ended(_)));
        assert_eq!(&id, SYNTH.id());
        assert!(ready(&synth).is_err());
        // The knobs turn with no plugin there, and a save has them.
        set_gain(&session, &synth, SYNTH, 0.75);
        assert_near(saved_gain(&save(&synth)), 0.75);
        assert_eq!(count_running_children(), 0);

        let mut reloading = synth.reload();
        reloading.wait_timeout(DEADLINE).expect("it loads again");
        assert_eq!(ready(&synth), Ok(()));
        assert_near(gain(&session, &synth, SYNTH), 0.75);
        render(&mut offline);
        assert!(render(&mut offline) > 0.0);
        assert_eq!(count_running_children(), 1);
        next_plugin_event(&mut events, |event| matches!(event, PluginEvent::Loaded));
    }

    /// A reload of a plugin that plays: the new process takes the old one's place.
    fn reloads_a_plugin_that_plays(test: &TestPlugin) {
        let (session, mut offline) = test.session();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        set_gain(&session, &synth, SYNTH, 0.25);
        render(&mut offline);
        #[cfg(target_os = "linux")]
        let first = list_running_children();
        let mut reloading = synth.reload();
        let mut again = synth.reload();
        reloading.wait_timeout(DEADLINE).expect("it loads again");
        let busy = match again.wait_timeout(DEADLINE) {
            Err(WaitTimeoutError::Failed(error)) => error.kind(),
            other => panic!("one load at a time: {other:?}"),
        };
        assert_eq!(busy, PluginErrorKind::Busy);
        assert_eq!(ready(&synth), Ok(()));
        assert_near(gain(&session, &synth, SYNTH), 0.25);
        render(&mut offline);
        assert!(render(&mut offline) > 0.0);
        #[cfg(target_os = "linux")]
        {
            wait_until("the old process ends", || count_running_children() == 1);
            assert_ne!(list_running_children(), first);
        }
    }

    fn says_that_a_session_with_no_plugins_has_none_ready(test: &TestPlugin) {
        let project = save_with_gain(test, 0.5);
        let (session, _offline) = Session::builder().offline::<u32>().expect("a session");
        let synth = session.load_saved_plugin(&project);
        assert_eq!(ready(&synth), Err(PluginErrorKind::Unsupported));
        let mut reloading = synth.reload();
        let error = reloading.wait_timeout(DEADLINE).expect_err("nothing loads");
        assert!(
            matches!(error, WaitTimeoutError::Failed(ref error)
                if error.kind() == PluginErrorKind::Unsupported),
            "{error:?}"
        );
    }

    fn saves_that_a_plugin_is_bypassed(test: &TestPlugin) {
        // A bypass is the plugin's own knob where it has one, and else a setting of the slot.
        let is_bypassed = |saved: &SavedPlugin| {
            let slot = &saved.slot;
            let mut knobs = slot.params.iter();
            slot.bypass == Some(true)
                || knobs.any(|knob| Some(knob.id) == slot.bypass_param && knob.value.get() >= 0.5)
        };
        let (session, mut offline) = test.session();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        render(&mut offline);
        assert!(!is_bypassed(&save(&synth)));
        synth.set_bypass(true);
        render(&mut offline);
        assert!(is_bypassed(&save(&synth)));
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

    fn makes_the_node_again_when_the_plugin_changes(test: &TestPlugin) {
        let project = save_late(test);
        let (session, mut offline) = test.session();
        // A level through the plugin, which passes it on once it is loaded, so that both wires
        // are looked at. Loaded first: nothing is to pass between the next load and the patch.
        let source = test.load(&session);
        let synth = session.load_saved_plugin(&project);
        let into = (plugin(OTHER, &source), wire(OTHER, SYNTH));
        let heard = (sound(&synth), into);
        session.patch(heard).expect("it patches");
        let first = made_for(&session, SYNTH);
        let mut recording = session
            .record(SYNTH, Beat::ZERO..Beat::new(4.0))
            .expect("it records");
        // No patch and no render: the session does it by itself once the plugin is loaded.
        wait_until("the node is made again", || {
            made_for(&session, SYNTH) != first
        });
        session.transport().play(At::NextBlock).expect("it plays");
        // More than the range: the recording is set back by the plugin's latency, so the last
        // of it comes that much later.
        offline.render(Samples::new(100_000), |_| {});
        let mut frames = 0;
        let mut peak = 0.0_f32;
        while let Some(block) = recording.wait_next() {
            frames += block.frames().get();
            let samples = block.as_interleaved().samples();
            peak = samples
                .iter()
                .fold(peak, |peak, value| value.abs().max(peak));
        }
        assert_eq!(frames, 96_000, "the recording went on over the new node");
        assert!(peak > 0.0, "and hears it");
    }

    fn makes_the_node_again_where_a_patch_has_moved_it(test: &TestPlugin) {
        let project = save_late(test);
        let (session, _offline) = test.session();
        let synth = session.load_saved_plugin(&project);
        session.patch(sound(&synth)).expect("it patches");
        let first = made_for(&session, SYNTH);
        // A node that takes its time to be made, after the plugin's, so that the plugin changes
        // while the patch runs and the session finds it under its new key.
        let slow = node(TONE, (), |()| {
            std::thread::sleep(Duration::from_secs(2));
            make_tone()
        });
        session
            .patch((plugin(OTHER, &synth), slow, wire(OTHER, Speakers)))
            .expect("it moves");
        wait_until("the node is made again", || {
            made_for(&session, OTHER) != first
        });
        assert!(session.controls(SYNTH).is_err());
    }

    #[cfg(feature = "export")]
    /// A tenth of a second of the song in samples of 32 bits, and what the export said.
    fn export(offline: Offline<u32>) -> Result<Vec<f32>, ExportError<u32>> {
        export_beats(offline, 0.2)
    }

    #[cfg(feature = "export")]
    fn export_beats(offline: Offline<u32>, beats: f64) -> Result<Vec<f32>, ExportError<u32>> {
        let options = ExportOptions::new(WavOptions::new(WavSampleFormat::F32));
        let config = ExportConfig::new(options, Beat::ZERO..Beat::new(beats));
        let mut exporting = offline.export(config, Cursor::new(Vec::new()));
        let (file, _) = match exporting.wait_timeout(DEADLINE) {
            Ok(written) => written,
            Err(WaitTimeoutError::Failed(error)) => return Err(error),
            Err(error) => panic!("the export does not end: {error}"),
        };
        let bytes = file.into_inner();
        let data = bytes.windows(4).position(|name| name == b"data");
        let samples = bytes[data.expect("a WAV file") + 8..]
            .as_chunks::<4>()
            .0
            .iter();
        let samples = samples.map(|&four| f32::from_le_bytes(four));
        Ok(samples.collect())
    }

    #[cfg(feature = "export")]
    fn exports_a_plugin_that_is_loading(test: &TestPlugin) {
        let project = save_with_gain(test, 0.5);
        let (session, offline) = test.session();
        let synth = session.load_saved_plugin(&project);
        session.patch(sound(&synth)).expect("it patches");
        let samples = export(offline).expect("it exports");
        assert!(samples[0] > 0.0, "the plugin is there from the first frame");
    }

    #[cfg(feature = "export")]
    fn refuses_to_export_a_plugin_that_is_missing(test: &TestPlugin) {
        let mut project = save_with_gain(test, 0.5);
        project.source = PluginSource::new(test.file.with_file_name("missing.clap"));
        let (session, offline) = test.session();
        let synth = session.load_saved_plugin(&project);
        session.patch(sound(&synth)).expect("it patches");
        let refused = export(offline);
        assert!(
            matches!(refused, Err(ExportError::Node { id: Some(1), .. })),
            "{refused:?}"
        );
    }

    #[cfg(feature = "export")]
    #[cfg(target_os = "linux")]
    fn refuses_to_export_a_plugin_that_ended(test: &TestPlugin) {
        let (session, offline) = test.session();
        let mut events = session.events();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        for id in list_running_children() {
            let killed = std::process::Command::new("kill")
                .args(["-KILL", &id])
                .status()
                .expect("kill runs");
            assert!(killed.success());
        }
        next_plugin_event(&mut events, |event| matches!(event, PluginEvent::Ended(_)));
        let refused = export(offline);
        assert!(
            matches!(refused, Err(ExportError::Node { id: Some(1), .. })),
            "{refused:?}"
        );
    }

    #[cfg(feature = "export")]
    /// A plugin whose latency `Tone` changes, which it asks to be restarted for.
    fn save_with_latency_knob(test: &TestPlugin) -> SavedPlugin {
        const SCRIPT: usize = 4;
        const LATENCY_KNOB: f64 = 124.0 / 255.0;
        let mut saved = save_with_gain(test, 0.5);
        let state = saved.slot.state.as_mut().expect("a state");
        let mut had = transcript::parse(&state.component).expect("the test plugin's state");
        had.values[SCRIPT] = LATENCY_KNOB;
        state.component = transcript::encode(&Saved {
            values: had.values,
            ..Saved::default()
        });
        let mut params = saved.slot.params.iter_mut();
        let script = params.find(|param| param.name == "Script");
        script.expect("the script is saved").value =
            Normalized::new(LATENCY_KNOB).expect("in range");
        saved
    }

    /// A knob turned right before an export restarts the plugin before the song, not within it,
    /// also where the restart is one that the slot keeps for later: the file is as that of a knob
    /// turned long before. The plugin puts out 1 on the left and 2 on the right beside a clip
    /// that counts the frames, which says whether the song is where it belongs with the new
    /// latency, and whether the plugin ever stopped.
    #[cfg(feature = "export")]
    fn restarts_a_plugin_before_the_song_of_an_export(test: &TestPlugin) {
        const FRAMES: usize = 24_000;
        let ramp = |frame: usize| (frame + 1) as f32 / 65_536.0;
        let project = save_with_latency_knob(test);
        for turned in ["long before", "just before", "back just after a restart"] {
            let (session, mut offline) = test.session();
            let synth = session.load_saved_plugin(&project);
            ready(&synth).expect("it loads");
            let values: Vec<f32> = (0..FRAMES).map(ramp).collect();
            let counted = ClipSound::from(AudioBuf::from_mono(SampleRate::HZ_48000, &values));
            let counting = clip(COUNT, counted, ClipConfig::new(Beat::ZERO));
            let patch = (sound(&synth), counting, wire(COUNT, Speakers));
            session.patch(patch).expect("it patches");
            let tone = synth.parameter_named("Tone").expect("it has a tone");
            let turn = |value: f64| {
                let controls = session.controls(SYNTH).expect("the plugin is patched");
                let knob = controls.now().params.param(tone).expect("a knob");
                let before = knob.load();
                knob.store(Normalized::new(value).expect("in range"));
                before.get()
            };
            let loaded = made_for(&session, SYNTH);
            let was = turn(1.0);
            let mut last = loaded;
            if turned != "just before" {
                let since = Instant::now();
                while made_for(&session, SYNTH) == loaded {
                    assert!(since.elapsed() < DEADLINE, "the plugin does not restart");
                    offline.render(Samples::new(512), |_| {});
                    thread::sleep(Duration::from_millis(1));
                }
                ready(&synth).expect("it plays");
            }
            if turned == "back just after a restart" {
                // Less than a second after it: the restart this asks for is kept.
                last = made_for(&session, SYNTH);
                turn(was);
            }
            let samples = export(offline).expect("it exports");
            assert_ne!(made_for(&session, SYNTH), last, "no restart: {turned}");
            let frames = samples.as_chunks::<2>().0;
            let wrong = frames.iter().enumerate().find(|(frame, [left, right])| {
                let beside = |of: f32, by: f32| (of - by - ramp(*frame)).abs() > 1e-5;
                beside(*left, 1.0) || beside(*right, 2.0)
            });
            let wrong = wrong.map(|(frame, &[left, right])| (frame, ramp(frame), left, right));
            assert_eq!(wrong, None, "turned {turned}");
        }
    }

    #[cfg(feature = "export")]
    fn restarts_a_plugin_before_an_export_begins(test: &TestPlugin) {
        let project = save_with_latency_knob(test);
        let (session, mut offline) = test.session();
        let synth = session.load_saved_plugin(&project);
        ready(&synth).expect("it loads");
        session.patch(sound(&synth)).expect("it patches");
        let tone = synth.parameter_named("Tone").expect("it has a tone");
        let turn = |value: f64| {
            let controls = session.controls(SYNTH).expect("the plugin is patched");
            let knob = controls.now().params.param(tone).expect("a knob");
            knob.store(Normalized::new(value).expect("in range"));
        };
        let first = made_for(&session, SYNTH);
        let as_loaded = {
            let controls = session.controls(SYNTH).expect("the plugin is patched");
            let knob = controls.now().params.param(tone).expect("a knob");
            knob.load().get()
        };
        turn(1.0);
        wait_until("it restarts at once", || {
            render(&mut offline);
            made_for(&session, SYNTH) != first
        });
        let restarted = made_for(&session, SYNTH);
        // Within a second of that restart, so the slot keeps the next one.
        turn(as_loaded);
        render(&mut offline);
        // The plugin asks from its process, which takes a moment to arrive.
        thread::sleep(Duration::from_millis(200));
        export(offline).expect("it exports");
        assert_ne!(made_for(&session, SYNTH), restarted, "restarted first");
        // The work saw the change while the export made the nodes, and does not wait for another.
        ready(&synth).expect("it is ready after the export");
    }

    /// A gate of the test plugin, at which every activation of its copy waits.
    struct Gate {
        shut: PathBuf,
        waiting: PathBuf,
    }

    impl Gate {
        fn shut(test: &TestPlugin) -> Gate {
            let beside = |suffix: &str| {
                let mut path = test.file.clone().into_os_string();
                path.push(suffix);
                PathBuf::from(path)
            };
            let gate = Gate {
                shut: beside(".activate-gate"),
                waiting: beside(".activate-waiting"),
            };
            // Left by an activation that waited here before.
            let _ = std::fs::remove_file(&gate.waiting);
            std::fs::write(&gate.shut, []).expect("a gate");
            gate
        }

        #[cfg(target_os = "linux")]
        fn await_the_plugin(&self) {
            wait_until("the plugin comes to the gate", || self.waiting.exists());
        }

        fn open(&self) {
            std::fs::remove_file(&self.shut).expect("the gate");
        }
    }

    impl Drop for Gate {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.shut);
        }
    }

    /// A reload that fails leaves the plugin that plays as it was, which is ready and can be
    /// exported.
    fn plays_on_after_a_reload_that_fails(test: &TestPlugin) {
        let file = test.file.with_file_name("removed.clap");
        std::fs::copy(&test.file, &file).expect("a copy");
        let (session, mut offline) = test.session();
        let mut loading = session.load_plugin(file.as_path());
        let synth = loading.wait_timeout(DEADLINE).expect("it loads");
        session.patch(sound(&synth)).expect("it patches");
        assert!(render(&mut offline) > 0.0);
        // Moved, which Windows allows of a library that is loaded, where it does not remove one.
        let moved = file.with_file_name("moved.clap");
        std::fs::rename(&file, moved).expect("the file is moved away");
        let mut reloading = synth.reload();
        let error = reloading
            .wait_timeout(DEADLINE)
            .expect_err("no file at the path");
        assert!(matches!(error, WaitTimeoutError::Failed(_)), "{error:?}");
        assert_eq!(ready(&synth), Ok(()));
        assert!(render(&mut offline) > 0.0);
        #[cfg(feature = "export")]
        assert!(export(offline).expect("it exports")[0] > 0.0);
    }

    /// A node that the session could not make again is made by the app's next patch, and the
    /// plugin is ready then.
    fn is_ready_again_once_a_patch_makes_the_node(test: &TestPlugin) {
        // The project says that the plugin has a second note input, which it does not.
        let mut project = save_with_gain(test, 0.5);
        let had = project.slot.activation.take().expect("it was activated");
        let mut ports = had.ports().clone();
        ports.event_inputs.push(ports.event_inputs[0].clone());
        let claimed = Activation::new(had.latency(), had.tail(), ports, had.layout().clone());
        project.slot.activation = Some(claimed.expect("the audio ports are as they were"));
        let (session, offline) = test.session();
        let mut events = session.events();
        // The node is made from what was saved, before the plugin says what it is.
        let gate = Gate::shut(test);
        let synth = session.load_saved_plugin(&project);
        let patch = (sound(&synth), notes(KEYS));
        session
            .patch((patch, wire(KEYS, SYNTH.event_input(1))))
            .expect("the saved ports take it");
        gate.open();
        next_plugin_event(&mut events, |event| {
            matches!(event, PluginEvent::NotRemade(_))
        });
        assert_eq!(ready(&synth), Err(PluginErrorKind::Refused));
        // With the plugin in no patch, there is no node to be wrong.
        session.patch(notes(KEYS)).expect("it patches");
        assert_eq!(ready(&synth), Ok(()));
        session.patch(sound(&synth)).expect("it patches");
        assert_eq!(ready(&synth), Ok(()));
        #[cfg(feature = "export")]
        assert!(export(offline).expect("it exports")[0] > 0.0);
        #[cfg(not(feature = "export"))]
        drop(offline);
    }

    /// What a node lost before its plugin was loaded is counted on by the node made for it.
    fn counts_on_over_a_node_made_again(test: &TestPlugin) {
        let project = save_late(test);
        let (session, mut offline) = test.session();
        let gate = Gate::shut(test);
        let synth = session.load_saved_plugin(&project);
        let patch = (sound(&synth), notes(KEYS), wire(KEYS, SYNTH));
        session.patch(patch).expect("it patches");
        let first = made_for(&session, SYNTH);
        let key = NoteNumber::new(60).expect("a key");
        let on = ChannelVoice::note_on(key, Velocity::MAX);
        let keys = session.controls(KEYS).expect("the notes are patched");
        keys.now()
            .send(Message::midi2(MidiChannel::MIN, on))
            .expect("the note is sent");
        offline.render(Samples::new(512), |_| {});
        let lost = || {
            let controls = session.controls(SYNTH).expect("the plugin is patched");
            controls.now().losses.input.get().lost
        };
        assert_eq!(lost(), 1, "the note had no plugin to go to");
        gate.open();
        assert_eq!(ready(&synth), Ok(()));
        assert_ne!(made_for(&session, SYNTH), first);
        assert_eq!(lost(), 1);
    }

    /// A dropped reload stops where the new plugin is about to be activated: what is there stays,
    /// be it a plugin that plays or one that has ended.
    #[cfg(target_os = "linux")]
    fn stops_a_reload_whose_task_is_dropped(test: &TestPlugin) {
        wait_until("the cases before are gone", || {
            count_running_children() == 0
        });
        let (session, mut offline) = test.session();
        let mut events = session.events();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        render(&mut offline);
        save(&synth);
        let drop_at_the_gate = || {
            let gate = Gate::shut(test);
            let reloading = synth.reload();
            gate.await_the_plugin();
            drop(reloading);
            // What stops it is done while the new plugin waits.
            thread::sleep(Duration::from_millis(500));
            gate.open();
        };

        let first = list_running_children();
        while events.try_next().is_some() {}
        drop_at_the_gate();
        wait_until("the new process ends", || list_running_children() == first);
        assert_eq!(ready(&synth), Ok(()));
        assert!(render(&mut offline) > 0.0);

        for id in first {
            let killed = std::process::Command::new("kill")
                .args(["-KILL", &id])
                .status()
                .expect("kill runs");
            assert!(killed.success());
        }
        next_plugin_event(&mut events, |event| {
            assert!(!matches!(event, PluginEvent::Loaded), "it was dropped");
            matches!(event, PluginEvent::Ended(_))
        });
        drop_at_the_gate();
        wait_until("the new process ends", || count_running_children() == 0);
        assert!(ready(&synth).is_err());
        while let Some(event) = events.try_next() {
            assert!(
                !matches!(
                    event,
                    Event::Plugin {
                        event: PluginEvent::Loaded,
                        ..
                    }
                ),
                "it was dropped"
            );
        }
        // And one asked right after a dropped one is not refused.
        drop(synth.reload());
        let mut reloading = synth.reload();
        reloading.wait_timeout(DEADLINE).expect("it loads again");
        assert_eq!(ready(&synth), Ok(()));
    }

    /// Closing the session stops a load that is under way.
    #[cfg(all(feature = "export", target_os = "linux"))]
    fn stops_a_reload_of_a_closed_session(test: &TestPlugin) {
        wait_until("the cases before are gone", || {
            count_running_children() == 0
        });
        let (session, offline) = test.session();
        let synth = test.load(&session);
        let gate = Gate::shut(test);
        let mut reloading = synth.reload();
        gate.await_the_plugin();
        drop(offline);
        let error = reloading.wait_timeout(DEADLINE).expect_err("closed");
        assert!(
            matches!(error, WaitTimeoutError::Failed(ref error)
                if error.kind() == PluginErrorKind::Gone),
            "{error:?}"
        );
        gate.open();
        wait_until("the new process ends", || count_running_children() == 1);
    }

    /// An export that takes the place of the session's thread in making nodes again leaves
    /// `ready` to end once it is over.
    #[cfg(feature = "export")]
    fn is_ready_after_an_export_that_made_the_node_again(test: &TestPlugin) {
        let project = save_late(test);
        let (session, offline) = test.session();
        let synth = session.load_saved_plugin(&project);
        session.patch(sound(&synth)).expect("it patches");
        let mut readying = synth.ready();
        // Long enough for all that the plugin has to report to arrive while the export has the
        // nodes: nothing of the plugin's wakes its work after that.
        export_beats(offline, 16.0).expect("it exports");
        readying
            .wait_timeout(Duration::from_secs(15))
            .expect("it is ready");
    }

    /// A file that says how long it is after every write, on the thread of the export.
    #[cfg(feature = "export")]
    struct Watched {
        file: Cursor<Vec<u8>>,
        watch: Box<dyn FnMut(usize) + Send>,
    }

    #[cfg(feature = "export")]
    impl std::io::Write for Watched {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let written = self.file.write(bytes)?;
            (self.watch)(self.file.get_ref().len());
            Ok(written)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.file.flush()
        }
    }

    #[cfg(feature = "export")]
    impl std::io::Seek for Watched {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            self.file.seek(to)
        }
    }

    /// Exports a tenth of a second, and has `watch` see the file grow.
    #[cfg(feature = "export")]
    fn export_watched(
        offline: Offline<u32>,
        watch: impl FnMut(usize) + Send + 'static,
    ) -> Result<(), ExportError<u32>> {
        let options = ExportOptions::new(WavOptions::new(WavSampleFormat::F32));
        let config = ExportConfig::new(options, Beat::ZERO..Beat::new(0.2));
        let file = Watched {
            file: Cursor::new(Vec::new()),
            watch: Box::new(watch),
        };
        match offline.export(config, file).wait_timeout(DEADLINE) {
            Ok(_) => Ok(()),
            Err(WaitTimeoutError::Failed(error)) => Err(error),
            Err(error) => panic!("the export does not end: {error}"),
        }
    }

    /// A plugin that ends as the last block of an export is written fails it: `Ok` would say of a
    /// file that the plugin played all of it.
    #[cfg(all(feature = "export", target_os = "linux"))]
    fn refuses_the_file_of_a_plugin_that_ended_at_its_end(test: &TestPlugin) {
        /// The bytes of the samples: 4800 frames of two channels of 32 bits.
        const SAMPLES: usize = 4_800 * 2 * 4;
        wait_until("the cases before are gone", || {
            count_running_children() == 0
        });
        let (session, offline) = test.session();
        let mut events = session.events();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        let mut is_done = false;
        let refused = export_watched(offline, move |written| {
            if is_done || written < SAMPLES {
                return;
            }
            is_done = true;
            for id in list_running_children() {
                let killed = std::process::Command::new("kill")
                    .args(["-KILL", &id])
                    .status()
                    .expect("kill runs");
                assert!(killed.success());
            }
            next_plugin_event(&mut events, |event| matches!(event, PluginEvent::Ended(_)));
        });
        assert!(
            matches!(refused, Err(ExportError::Node { id: Some(1), .. })),
            "{refused:?}"
        );
    }

    /// While an export runs it alone makes nodes again: the session's thread leaves them, so that
    /// a node changes between two blocks of the file that the export knows of.
    #[cfg(feature = "export")]
    fn leaves_the_nodes_to_an_export(test: &TestPlugin) {
        let project = save_with_latency_knob(test);
        let (session, offline) = test.session();
        let synth = session.load_saved_plugin(&project);
        ready(&synth).expect("it loads");
        session.patch(sound(&synth)).expect("it patches");
        let (sent, is_kept) = mpsc::channel();
        let watched = (session.clone(), synth.clone());
        let mut first = None;
        let mut is_done = false;
        export_watched(offline, move |written| {
            let (session, synth) = &watched;
            if is_done || written < 4_096 {
                return;
            }
            let Some(first) = first else {
                // The next block gives the plugin a knob for which it asks to be restarted.
                first = Some(made_for(session, SYNTH));
                let tone = synth.parameter_named("Tone").expect("it has a tone");
                let controls = session.controls(SYNTH).expect("the plugin is patched");
                let knob = controls.now().params.param(tone).expect("a knob");
                knob.store(Normalized::new(1.0).expect("in range"));
                return;
            };
            // The export stands here, after that block, while the plugin is restarted.
            is_done = true;
            thread::sleep(Duration::from_secs(1));
            let _ = sent.send(made_for(session, SYNTH) == first);
        })
        .expect("it exports");
        assert_eq!(
            is_kept.try_recv(),
            Ok(true),
            "no node changes between blocks"
        );
    }

    /// Whether `wait` panics, for a task that cannot have ended.
    #[cfg(target_os = "linux")]
    fn is_refused_a_wait(program: &Path, file: &Path) -> impl Fn() -> bool + Send + 'static {
        let plugins = Plugins::new(silent_program(program)).with_timeouts(silent_timeouts());
        let (silent, offline) = Session::builder()
            .plugins(plugins)
            .offline::<u32>()
            .expect("a session");
        let file = file.to_owned();
        move || {
            let _open = &offline;
            let loading = silent.load_plugin(file.as_path());
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(loading.wait()))).is_err()
        }
    }

    /// What a node is built from that waits for a plugin while it is built.
    #[cfg(target_os = "linux")]
    struct BuildWaits {
        wait: tutti_rt_lock::Mutex<Box<dyn Fn() + Send>>,
    }

    #[cfg(target_os = "linux")]
    impl PartialEq for BuildWaits {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    /// Ends the process unless the call `what` is next to say that its `wait` panicked: one that
    /// does not panic hangs, with locks held that a trial that failed would wait for.
    #[cfg(target_os = "linux")]
    fn assert_refused(said: &mpsc::Receiver<(&'static str, bool)>, what: &'static str) {
        let next = said.recv_timeout(DEADLINE);
        if next != Ok((what, true)) {
            eprintln!("the `wait` of `{what}` is to panic, and did not: {next:?}");
            std::process::exit(1);
        }
    }

    /// `wait` panics where it would never return: in the function that builds a node, and in a
    /// waker that runs on the thread of the plugins, for each task of a plugin.
    #[cfg(target_os = "linux")]
    fn panics_rather_than_wait_where_it_would_hang(test: &TestPlugin) {
        struct Waits<W>(W);

        impl<W: Fn() + Send + Sync> Wake for Waits<W> {
            fn wake(self: Arc<Self>) {
                (self.0)();
            }
        }

        let (session, _offline) = test.session();
        let synth = test.load(&session);

        let (sent, said) = mpsc::channel();
        let wait = is_refused_a_wait(&test.file, &test.file);
        let build = BuildWaits {
            wait: tutti_rt_lock::Mutex::new(Box::new(move || {
                let _ = sent.send(("load_plugin in a node", wait()));
            })),
        };
        let patching = session.clone();
        thread::spawn(move || {
            let building = node(TONE, build, |build| {
                (build.wait.lock())();
                make_tone()
            });
            patching.patch(building).expect("it patches");
        });
        assert_refused(&said, "load_plugin in a node");

        let (sent, said) = mpsc::channel();
        let wait = tutti_rt_lock::Mutex::new(is_refused_a_wait(&test.file, &test.file));
        let waiting = synth.clone();
        let (go, continued) = mpsc::channel();
        let continued = tutti_rt_lock::Mutex::new(continued);
        let waits = Waits(move || {
            // Not before the processes all run again, which a stop below would else undo.
            let _ = continued.lock().recv_timeout(DEADLINE);
            let say = |call, waits: &dyn Fn()| {
                let waits = std::panic::AssertUnwindSafe(waits);
                let _ = sent.send((call, std::panic::catch_unwind(waits).is_err()));
            };
            let _ = sent.send(("load_plugin", (wait.lock())()));
            say("ready", &|| drop(waiting.ready().wait()));
            // Stopped, so that the server cannot have answered by the time of the wait. One of
            // the children can be gone by now, which is no matter.
            for id in list_running_children() {
                let _ = std::process::Command::new("kill")
                    .args(["-STOP", &id])
                    .output();
            }
            say("save", &|| drop(waiting.save().wait()));
            continue_children();
            say("open_window", &|| drop(waiting.open_window("Synth").wait()));
            say("close_window", &|| drop(waiting.close_window().wait()));
            say("reload", &|| drop(waiting.reload().wait()));
        });
        let waker = Waker::from(Arc::new(waits));
        let mut context = Context::from_waker(&waker);
        stop_children();
        let mut saving = synth.save();
        assert!(Pin::new(&mut saving).poll(&mut context).is_pending());
        continue_children();
        let _ = go.send(());
        for call in [
            "load_plugin",
            "ready",
            "save",
            "open_window",
            "close_window",
            "reload",
        ] {
            assert_refused(&said, call);
        }
    }

    /// A save that is not answered when the plugins' thread gives the plugin up ends with what
    /// was known of it.
    #[cfg(target_os = "linux")]
    fn ends_a_save_that_nobody_answers_with_what_is_known(test: &TestPlugin) {
        struct Panics;

        impl Wake for Panics {
            fn wake(self: Arc<Self>) {
                panic!("a waker of the app's that panics, as this case has it do");
            }
        }

        let (session, _offline) = test.session();
        let synth = test.load(&session);
        let waker = Waker::from(Arc::new(Panics));
        let mut context = Context::from_waker(&waker);
        stop_children();
        let mut first = synth.save();
        let mut second = synth.save();
        assert!(Pin::new(&mut first).poll(&mut context).is_pending());
        continue_children();
        let known = match second.wait_timeout(DEADLINE) {
            Ok(saved) => saved,
            Err(WaitTimeoutError::Failed(error)) => error.into_saved(),
            Err(error) => panic!("the save does not end: {error:?}"),
        };
        assert_eq!(known.source, *synth.source());
    }

    type Case = (&'static str, fn(&TestPlugin));

    /// Runs the window's messages until `task` ends, as the thread of a window has to.
    fn pumped<T>(
        window: &AppWindow,
        mut task: Task<T, tutti_session::PluginError>,
    ) -> Result<T, tutti_session::PluginError> {
        let since = Instant::now();
        loop {
            window.pump();
            match task.try_wait() {
                Ok(value) => return Ok(value),
                Err(TryWaitError::Failed(error)) => return Err(error),
                Err(TryWaitError::Pending) => {}
                Err(error) => panic!("the task has no result: {error}"),
            }
            assert!(since.elapsed() < DEADLINE, "the task does not end");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn is_refused<T>(task: Task<T, tutti_session::PluginError>) -> bool {
        let waits = std::panic::AssertUnwindSafe(|| drop(task.wait()));
        std::panic::catch_unwind(waits).is_err()
    }

    /// Which `wait`s panic on this thread: those of `open_window`, `resize_window`,
    /// `close_window` and `reload`, in that order, and then of an `open_in` that fails.
    fn refused_waits(synth: &Plugin) -> [bool; 5] {
        let size = EditorSize::new(400, 300);
        [
            is_refused(synth.open_window("Synth")),
            is_refused(synth.resize_window(size)),
            is_refused(synth.close_window()),
            is_refused(synth.reload()),
            is_refused(synth.open_in(&Handle(None), 1.0)),
        ]
    }

    /// [`refused_waits`] on a thread that has called nothing yet.
    fn refused_waits_elsewhere(synth: &Plugin) -> [bool; 5] {
        let synth = synth.clone();
        let there = thread::spawn(move || refused_waits(&synth));
        there.join().expect("another thread waits")
    }

    /// The one that [`refused_waits`] gives where only its own `open_in` is refused.
    const ONLY_OPEN_IN: [bool; 5] = [false, false, false, false, true];

    /// What windows are asked for where none can be opened: of a plugin that is loading and of one
    /// that is there, and with a window of the app that is not there yet.
    fn asks_for_windows_of_a_plugin_that_is_there(test: &TestPlugin) {
        // A window of X11 by its number, which is not opened into here.
        let of_x11 = Handle(Some(RawWindowHandle::Xlib(XlibWindowHandle::new(1))));
        let not_there = Handle(None);

        let project = save_with_gain(test, 0.5);
        let (session, _offline) = test.session();
        // A saved plugin has its handle while it loads.
        let synth = session.load_saved_plugin(&project);
        assert!(!synth.can_open_in(&of_x11), "it is loading");
        let error = synth
            .open_window("Synth")
            .wait()
            .expect_err("it is loading");
        assert_eq!(error.kind(), PluginErrorKind::Busy, "{error}");
        ready(&synth).expect("it is ready");
        assert!(synth.can_open_in(&of_x11), "a window of X11, on any system");
        let of_wayland = Handle(Some(RawWindowHandle::Wayland(WaylandWindowHandle::new(
            NonNull::dangling(),
        ))));
        assert!(!synth.can_open_in(&of_wayland), "one of Wayland");
        assert!(!synth.can_open_in(&not_there), "no window");

        // No thread has called `open_in` yet, but for the call in `refused_waits` itself.
        assert_eq!(refused_waits_elsewhere(&synth), ONLY_OPEN_IN);
        ready(&synth).expect("it is ready");
        let resized = synth.resize_window(EditorSize::new(400, 300)).wait();
        assert!(resized.is_err(), "none is open to resize");
        synth.close_window().wait().expect("none is open");

        let error = pumped_without_a_window(synth.open_in(&not_there, 1.0));
        assert!(error.is_err(), "no window to open into");
        // One that has ended is refused too: whether it has by then is a race.
        let ended = synth.open_in(&not_there, 1.0);
        wait_until("the open ends", || ended.is_finished());
        assert!(is_refused(ended), "an ended one");
        // After one that failed, as another thread still may wait.
        assert_eq!(refused_waits(&synth), [true; 5]);
        ready(&synth).expect("it is ready");
        assert_eq!(refused_waits_elsewhere(&synth), ONLY_OPEN_IN);
    }

    fn pumped_without_a_window<T>(
        mut task: Task<T, tutti_session::PluginError>,
    ) -> Result<T, tutti_session::PluginError> {
        match task.wait_timeout(DEADLINE) {
            Ok(value) => Ok(value),
            Err(WaitTimeoutError::Failed(error)) => Err(error),
            Err(error) => panic!("the task does not end: {error}"),
        }
    }

    /// Where there is no display, as on a server, a window does not open.
    fn opens_no_window_without_a_display(test: &TestPlugin) {
        if !cfg!(target_os = "linux") || std::env::var_os("DISPLAY").is_some() {
            println!("left out: there is a display");
            return;
        }
        let (session, _offline) = test.session();
        let synth = test.load(&session);
        let error = synth.open_window("Synth").wait().expect_err("no display");
        assert_eq!(error.kind(), PluginErrorKind::Unsupported, "{error}");
    }

    /// The plugin's window goes inside one of the app, is resized there, and is closed by
    /// `close_window` and by `reload`, which says so. It needs a display.
    fn opens_the_plugins_window_inside_the_apps(test: &TestPlugin) {
        let Some(window) = AppWindow::new() else {
            assert!(
                std::env::var_os("CI").is_none() || !cfg!(any(target_os = "linux", windows)),
                "CI is to give these cases a display"
            );
            println!("left out: no window can be made here");
            return;
        };
        let (session, _offline) = test.session();
        let mut events = session.events();
        let synth = test.load(&session);
        session.patch(sound(&synth)).expect("it patches");
        assert!(synth.can_open_in(&window.handle()), "a window to open into");
        assert_eq!(window.inside(), None);

        // A window of the plugin's own needs no thread of the app's.
        synth.open_window("Synth").wait().expect("it opens");
        let resized = synth.resize_window(EditorSize::new(400, 300)).wait();
        let error = resized.expect_err("the user resizes it");
        assert_eq!(error.kind(), PluginErrorKind::InvalidInput, "{error}");
        synth.close_window().wait().expect("it closes");

        let opening = synth.open_in(&window.handle(), 1.0);
        let size = pumped(&window, opening).expect("it opens");
        assert_eq!(
            window.inside(),
            Some((size.width, size.height)),
            "the plugin's window is inside"
        );
        let again = synth.open_in(&window.handle(), 1.0);
        let error = pumped(&window, again).expect_err("it is open");
        assert_eq!(error.kind(), PluginErrorKind::InvalidInput, "{error}");

        let asked = EditorSize::new(size.width + 40, size.height + 30);
        let resized = pumped(&window, synth.resize_window(asked)).expect("it resizes");
        assert_eq!(
            window.inside(),
            Some((resized.width, resized.height)),
            "it has the size that it is said to"
        );
        assert_ne!(resized, size, "the test plugin's window can be resized");

        pumped(&window, synth.close_window()).expect("it closes");
        assert_eq!(window.inside(), None, "the window is closed");

        // With the plugin's window inside, and after its close.
        pumped(&window, synth.open_in(&window.handle(), 1.0)).expect("it opens again");
        assert_eq!(refused_waits(&synth), [true; 5]);
        pumped(&window, synth.ready()).expect("it is ready");
        pumped(&window, synth.close_window()).expect("it closes");
        assert_eq!(refused_waits(&synth), [true; 5]);
        pumped(&window, synth.ready()).expect("it is ready");
        pumped(&window, synth.close_window()).expect("it closes");
        pumped(&window, synth.open_in(&window.handle(), 1.0)).expect("and opens");
        while events.try_next().is_some() {}
        pumped(&window, synth.reload()).expect("it loads again");
        assert_eq!(window.inside(), None, "a reload closes the window");
        let mut closed = 0;
        next_plugin_event(&mut events, |event| {
            window.pump();
            closed += usize::from(matches!(
                event,
                PluginEvent::Notice(PluginNotice::EditorClosed)
            ));
            matches!(event, PluginEvent::Loaded)
        });
        assert_eq!(closed, 1, "it says that the window closed");
    }

    /// A project whose plugin puts out the number of the key that is down, and whose `Tone`,
    /// once turned, changes its latency.
    fn save_notes(test: &TestPlugin) -> SavedPlugin {
        const PUTS_OUT_THE_KEY: u32 = 3;
        let mut saved = save_with_latency_knob(test);
        let state = saved.slot.state.as_mut().expect("a state");
        let had = transcript::parse(&state.component).expect("the test plugin's state");
        state.component = transcript::encode(&Saved {
            word: PUTS_OUT_THE_KEY,
            values: had.values,
            ..Saved::default()
        });
        saved
    }

    /// A plugin that restarts itself ends the note it has down, once: it does not come back, the
    /// note off that follows does nothing, the next note sounds, and the recording goes on over
    /// the restart with no frame lost.
    fn ends_a_note_once_where_the_plugin_restarts_itself(test: &TestPlugin) {
        let project = save_notes(test);
        let (session, mut offline) = test.session();
        let synth = session.load_saved_plugin(&project);
        ready(&synth).expect("it loads");
        let patch = (sound(&synth), notes(KEYS), wire(KEYS, SYNTH));
        session.patch(patch).expect("it patches");
        let mut recording = session
            .record(SYNTH, Beat::ZERO..Beat::new(4.0))
            .expect("it records");
        session.transport().play(At::NextBlock).expect("it plays");
        let keys = session.controls(KEYS).expect("the notes are patched");
        let send = |on: bool, key: u8| {
            let key = NoteNumber::new(key).expect("a key");
            let message = match on {
                true => ChannelVoice::note_on(key, Velocity::MAX),
                false => ChannelVoice::note_off(key, Velocity::MAX),
            };
            let message = Message::midi2(MidiChannel::MIN, message);
            keys.now().send(message).expect("the note is sent");
        };
        let run = |offline: &mut Offline<u32>| offline.render(Samples::new(2_048), |_| {});
        run(&mut offline);
        send(true, 60);
        run(&mut offline);
        let first = made_for(&session, SYNTH);
        let tone = synth.parameter_named("Tone").expect("it has a tone");
        let controls = session.controls(SYNTH).expect("the plugin is patched");
        let knob = controls.now().params.param(tone).expect("a knob");
        knob.store(Normalized::new(1.0).expect("in range"));
        let since = Instant::now();
        while made_for(&session, SYNTH) == first {
            assert!(since.elapsed() < DEADLINE, "the plugin does not restart");
            // Little enough that the restart is over within the recording.
            offline.render(Samples::new(256), |_| {});
            thread::sleep(Duration::from_millis(20));
        }
        ready(&synth).expect("it plays");
        run(&mut offline);
        send(false, 60);
        run(&mut offline);
        send(true, 62);
        run(&mut offline);
        send(false, 62);
        offline.render(Samples::new(100_000), |_| {});

        let mut left = Vec::new();
        while let Some(block) = recording.wait_next() {
            let samples = block.as_interleaved().samples();
            left.extend(samples.iter().step_by(2).copied());
        }
        assert_eq!(left.len(), 96_000, "the recording lost nothing");
        // What was heard for long enough to be a level, and not a step of a fade.
        let held = left
            .chunk_by(|one, next| one == next)
            .filter(|run| run.len() >= 512);
        let mut levels: Vec<f32> = held.map(|run| run[0]).collect();
        levels.dedup();
        assert_eq!(levels, [0.0, 60.0, 0.0, 62.0, 0.0]);
    }

    pub(crate) const CASES: &[Case] = &[
        (
            "ends_a_note_once_where_the_plugin_restarts_itself",
            ends_a_note_once_where_the_plugin_restarts_itself,
        ),
        (
            "asks_for_windows_of_a_plugin_that_is_there",
            asks_for_windows_of_a_plugin_that_is_there,
        ),
        (
            "opens_no_window_without_a_display",
            opens_no_window_without_a_display,
        ),
        (
            "opens_the_plugins_window_inside_the_apps",
            opens_the_plugins_window_inside_the_apps,
        ),
        (
            "plays_on_after_a_reload_that_fails",
            plays_on_after_a_reload_that_fails,
        ),
        (
            "is_ready_again_once_a_patch_makes_the_node",
            is_ready_again_once_a_patch_makes_the_node,
        ),
        (
            "counts_on_over_a_node_made_again",
            counts_on_over_a_node_made_again,
        ),
        #[cfg(target_os = "linux")]
        (
            "stops_a_reload_whose_task_is_dropped",
            stops_a_reload_whose_task_is_dropped,
        ),
        #[cfg(all(feature = "export", target_os = "linux"))]
        (
            "stops_a_reload_of_a_closed_session",
            stops_a_reload_of_a_closed_session,
        ),
        #[cfg(feature = "export")]
        (
            "is_ready_after_an_export_that_made_the_node_again",
            is_ready_after_an_export_that_made_the_node_again,
        ),
        #[cfg(all(feature = "export", target_os = "linux"))]
        (
            "refuses_the_file_of_a_plugin_that_ended_at_its_end",
            refuses_the_file_of_a_plugin_that_ended_at_its_end,
        ),
        #[cfg(feature = "export")]
        (
            "leaves_the_nodes_to_an_export",
            leaves_the_nodes_to_an_export,
        ),
        #[cfg(target_os = "linux")]
        (
            "panics_rather_than_wait_where_it_would_hang",
            panics_rather_than_wait_where_it_would_hang,
        ),
        #[cfg(target_os = "linux")]
        (
            "ends_a_save_that_nobody_answers_with_what_is_known",
            ends_a_save_that_nobody_answers_with_what_is_known,
        ),
        ("loads_a_plugin", loads_a_plugin),
        #[cfg(feature = "export")]
        (
            "exports_a_plugin_that_is_loading",
            exports_a_plugin_that_is_loading,
        ),
        #[cfg(feature = "export")]
        (
            "refuses_to_export_a_plugin_that_is_missing",
            refuses_to_export_a_plugin_that_is_missing,
        ),
        #[cfg(all(feature = "export", target_os = "linux"))]
        (
            "refuses_to_export_a_plugin_that_ended",
            refuses_to_export_a_plugin_that_ended,
        ),
        #[cfg(feature = "export")]
        (
            "restarts_a_plugin_before_the_song_of_an_export",
            restarts_a_plugin_before_the_song_of_an_export,
        ),
        #[cfg(feature = "export")]
        (
            "restarts_a_plugin_before_an_export_begins",
            restarts_a_plugin_before_an_export_begins,
        ),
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
            "makes_the_node_again_when_the_plugin_changes",
            makes_the_node_again_when_the_plugin_changes,
        ),
        (
            "makes_the_node_again_where_a_patch_has_moved_it",
            makes_the_node_again_where_a_patch_has_moved_it,
        ),
        (
            "gives_another_plugin_no_value_of_the_one_before",
            gives_another_plugin_no_value_of_the_one_before,
        ),
        ("says_that_it_loads_no_plugin", says_that_it_loads_no_plugin),
        (
            "is_ready_once_the_node_is_made_for_the_plugin",
            is_ready_once_the_node_is_made_for_the_plugin,
        ),
        (
            "keeps_what_failed_until_a_patch_has_the_plugin",
            keeps_what_failed_until_a_patch_has_the_plugin,
        ),
        #[cfg(target_os = "linux")]
        (
            "tells_a_plugin_that_ended_and_loads_it_again",
            tells_a_plugin_that_ended_and_loads_it_again,
        ),
        ("reloads_a_plugin_that_plays", reloads_a_plugin_that_plays),
        (
            "says_that_a_session_with_no_plugins_has_none_ready",
            says_that_a_session_with_no_plugins_has_none_ready,
        ),
        (
            "saves_that_a_plugin_is_bypassed",
            saves_that_a_plugin_is_bypassed,
        ),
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
        // A thread for each, as one that has called `open_in` is refused some waits from then on.
        let result = std::thread::scope(|scope| scope.spawn(|| case(&test)).join());
        println!("{name}: {}", if result.is_ok() { "ok" } else { "FAILED" });
        if result.is_err() {
            failed.push(name);
        }
    }
    test.remove_file();
    assert!(failed.is_empty(), "failed: {failed:?}");
}

#[cfg(target_family = "wasm")]
fn main() {}
