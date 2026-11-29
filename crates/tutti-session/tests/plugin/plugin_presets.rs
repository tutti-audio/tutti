//! A hosted plugin's presets through its info and the session's jobs:
//! what the format can do with them, a list that loads by id, a file that
//! loads by path, and the typed answers of a load.
//!
//! CLAP over the reference plugin in a real `plugin-server` (with `TUTTI_CLAP_PROBE_PRESET_LOAD=1` it takes a preset
//! file with the suffix `.tutti-preset` and sets its Cutoff, observed through
//! its saved state); VST2 over the reference plugin in process, whose program
//! count the environment sets.

#[cfg(feature = "clap")]
mod clap {
    use crate::loading::{LoadKeyed as _, Perform as _, Spec};
    use crate::support::clap_probe;
    use tutti_buffers::MaxBlock;
    use tutti_plugin_types::PluginRef;
    use tutti_plugin_types::{PresetError, PresetSupport};
    use tutti_session::{AnyPlugin, Key, Peer as _, PeerError, PluginInstance, Session};
    use tutti_units::Samples;

    fn loaded() -> (Session, PluginInstance, Key<AnyPlugin>) {
        // The plugin's file is probed before its variables are set.
        crate::loading::prime(&PluginRef::file(clap_probe()));
        tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
        // The reference plugin answers `clap.preset-load` only when asked.
        tutti_fixtures::set_env("TUTTI_CLAP_PROBE_PRESET_LOAD", "1");
        let mut s = Session::builder()
            .max_block(MaxBlock::of(Samples::new(512)))
            .build()
            .expect("an offline session builds");
        let (plugin, node) = s
            .load_plugin_keyed(
                tutti_fixtures::main_thread(),
                Spec::new(PluginRef::file(clap_probe())),
                "fx",
            )
            .expect("the reference CLAP plugin loads");
        (s, plugin, node)
    }

    fn saved<K: tutti_session::AppKey, C: tutti_session::Clock<Float = f32>>(
        s: &Session<K, C>,
        key: &K,
    ) -> Vec<u8> {
        s.save_state(key, tutti_plugin_types::StateUse::Project)
            .unwrap()
            .perform()
            .expect("the plugin saves")
            .bytes()
            .to_vec()
    }

    /// **CLAP loads a preset from a file and lists none.** Its support is
    /// `LoadByPath` with an empty list that needs no read; a file it accepts
    /// changes its state, and one it declines ends `Refused` and leaves the
    /// state alone, so the load reached the plugin and the plugin's answer
    /// reached the future.
    #[test]
    fn clap_loads_a_preset_file_and_lists_nothing() {
        let (s, plugin, node) = loaded();
        let info = plugin.info();
        let presets = info.presets();
        assert_eq!(presets.support(), PresetSupport::LoadByPath);
        assert!(
            presets.is_read() && presets.is_empty(),
            "CLAP enumerates nothing"
        );
        assert_eq!(
            s.current_preset(&node, tutti_fixtures::main_thread()),
            None,
            "and has no current-preset query"
        );

        let before = saved(&s, &"fx");
        let refused = s
            .load_preset_file(&"fx", "/nowhere/not-a-preset.txt")
            .unwrap()
            .perform();
        assert_eq!(
            refused,
            Err(PeerError::Refused(PresetError::Refused)),
            "the plugin declined a file of the wrong kind"
        );
        assert_eq!(saved(&s, &"fx"), before, "a refused load changes nothing");

        let taken = s
            .load_preset_file(&"fx", "/nowhere/bright.tutti-preset")
            .unwrap()
            .perform();
        assert!(taken.is_ok(), "{taken:?}");
        assert_ne!(
            saved(&s, &"fx"),
            before,
            "an accepted preset file moved the plugin's own state"
        );
    }

    /// The mirror's value of the plugin's first parameter (Cutoff).
    fn cutoff<K: tutti_session::AppKey, C: tutti_session::Clock<Float = f32>>(
        s: &Session<K, C>,
        node: Key<AnyPlugin>,
    ) -> Option<f64> {
        let plugin = s.plugin_view(node).unwrap();
        let params = plugin.params();
        let first = params.iter().next()?.id();
        params.get(first).ok().map(|p| p.normalized().get())
    }

    /// **A preset the session loads moves the parameter mirror at the update
    /// after the future resolved.** The plugin reports no value change for a
    /// preset file (it only sets Cutoff), so the mirror read at load keeps the
    /// old value unless the session reads it again: the landed load leaves a
    /// note, and the updates after it bring the mirror to the plugin's new
    /// Cutoff.
    #[test]
    fn a_loaded_preset_file_moves_the_mirror() {
        let (mut s, _plugin, node) = loaded();
        tutti_fixtures::wait_until("the read to land", tutti_fixtures::HANG_GUARD, || {
            let _ = s.update();
            s.plugin_view(node).is_ok_and(|p| p.params().is_ready())
        });
        let before = cutoff(&s, node).expect("Cutoff is read");

        let main = tutti_fixtures::main_thread();
        s.load_preset_file(&"fx", "/nowhere/bright.tutti-preset")
            .unwrap()
            .perform()
            .expect("the plugin takes the preset");

        tutti_fixtures::wait_until(
            "the mirror to leave the value before the preset",
            tutti_fixtures::HANG_GUARD,
            || {
                let _ = s.update_on(main);
                cutoff(&s, node) != Some(before)
            },
        );
    }

    /// **A preset awaited off the main thread moves the mirror once the main
    /// thread updates.** The load is a `Send` future a spawned thread awaits
    /// (the bridge's reader fills it); the landing note it leaves is read at
    /// the next update, where the session reads the plugin's parameters again.
    #[test]
    fn a_preset_file_awaited_off_main_moves_the_mirror_at_the_next_update() {
        let (mut s, _plugin, node) = loaded();
        let main = tutti_fixtures::main_thread();
        let deadline = tutti_platform::Instant::now() + std::time::Duration::from_secs(10);
        while !s.plugin_view(node).is_ok_and(|p| p.params().is_ready()) {
            assert!(tutti_platform::Instant::now() < deadline, "no read landed");
            let _ = s.update_on(main);
            std::thread::yield_now();
        }
        let before = cutoff(&s, node).expect("Cutoff is read");

        let load = s
            .load_preset_file(&"fx", "/nowhere/bright.tutti-preset")
            .unwrap();
        std::thread::spawn(move || tutti_fixtures::block_on(load))
            .join()
            .expect("the awaiting thread ends")
            .expect("the plugin takes the preset");

        let deadline = tutti_platform::Instant::now() + std::time::Duration::from_secs(5);
        while cutoff(&s, node) == Some(before) {
            assert!(
                tutti_platform::Instant::now() < deadline,
                "the mirror still reads {before} after the preset moved Cutoff"
            );
            let _ = s.update_on(main);
            std::thread::yield_now();
        }
    }
}

#[cfg(feature = "vst3")]
mod vst3 {
    use crate::loading::{
        Block as _, Hosted as _, LoadFromKeyed as _, OpenFrom as _, Perform as _,
    };
    use tutti_buffers::ChannelLayout;
    use tutti_plugin_db::Hosting;
    use tutti_plugin_types::PluginRef;
    use tutti_plugin_types::PresetId;
    use tutti_session::PresetStartError;
    use tutti_session::{Peer as _, Session};
    use tutti_units::SampleRate;

    /// **A served plugin's list is read by the load, which runs on the main
    /// thread.** The shared plugin's VST3 declares one program list, `Factory`,
    /// of three programs. The handle's info lists them, in the plugin's order
    /// and bank, as soon as the load returns, and so does the info of a clone.
    #[test]
    fn a_served_list_is_read_at_the_load() {
        tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
        let module = tutti_fixtures::vst3_module();
        let bundle = tutti_plugin_types::bundle::bundle_dir_of(
            &module,
            tutti_plugin_types::bundle::ModuleKind::Vst3,
        )
        .expect("a .vst3 bundle around the module");
        let plugin = PluginRef::file(bundle.to_path_buf());
        let (catalog, id, _dir) = crate::loading::catalog_of(&plugin);
        let s = Session::builder()
            .outputs_floor(ChannelLayout::STEREO)
            .sample_rate(SampleRate::DEFAULT)
            .block_dates(tutti_session::BlockDates::Frames)
            .build()
            .expect("an offline session builds");
        let opened = s
            .load_out_of_process(&id, &catalog)
            .block()
            .expect("the shared plugin loads");
        let loaded = opened.instance();

        assert!(loaded.info().presets().support().can_list());
        for info in [loaded.info(), loaded.clone().info()] {
            assert!(info.presets().is_read());
            let listed: Vec<_> = info
                .presets()
                .iter()
                .map(|p| {
                    (
                        p.id().clone(),
                        p.name().to_owned(),
                        p.bank().map(str::to_owned),
                    )
                })
                .collect();
            let expected: Vec<_> = ["Init", "Pad", "Lead"]
                .iter()
                .zip(0u32..)
                .map(|(name, index)| {
                    (
                        PresetId::Program { list_id: 1, index },
                        (*name).to_owned(),
                        Some("Factory".to_owned()),
                    )
                })
                .collect();
            assert_eq!(listed, expected);
        }
    }

    /// **A declared plugin loads a preset its own plugin listed.** The list is
    /// read from the key's plugin; a preset of another plugin instance is
    /// refused at the call.
    #[test]
    fn a_declared_plugin_loads_a_preset_its_plugin_listed() {
        tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
        let module = tutti_fixtures::vst3_module();
        let bundle = tutti_plugin_types::bundle::bundle_dir_of(
            &module,
            tutti_plugin_types::bundle::ModuleKind::Vst3,
        )
        .expect("a .vst3 bundle around the module");
        let (catalog, id, _dir) =
            crate::loading::catalog_of(&PluginRef::file(bundle.to_path_buf()));
        let main = tutti_fixtures::main_thread();
        let mut s = Session::builder()
            .outputs_floor(ChannelLayout::STEREO)
            .sample_rate(SampleRate::DEFAULT)
            .block_dates(tutti_session::BlockDates::Frames)
            .build()
            .expect("an offline session builds");
        // Both declared in one patch, which declares every key it keeps.
        let open = |s: &Session| {
            s.open_from(main, &catalog, &id, Hosting::OutOfProcess, None)
                .expect("the shared plugin loads")
        };
        let (first, second) = (open(&s), open(&s));
        let mut declared =
            tutti_session::Declarations::<&'static str, tutti_session::Graph>::default();
        declared.extend([
            tutti_session::PluginDecl::new("node", first),
            tutti_session::PluginDecl::new("other", second),
        ]);
        s.patch(declared).expect("both plugins are declared");
        let node = s.plugin_key(&"node").expect("declared");

        let listed = s.plugin_view(node).unwrap().presets(main);
        let preset = listed.iter().nth(1).expect("the plugin lists programs");
        s.load_preset(&"node", &preset)
            .expect("a preset of the key's own plugin")
            .perform()
            .expect("the plugin takes it");
        assert!(matches!(
            s.load_preset(&"other", &preset),
            Err(PresetStartError::OtherPlugin)
        ));
    }

    /// **A crash recovery loads the plugin again, so a preset listed before
    /// the crash is refused `OtherPlugin` after it**: the new plugin is another
    /// instance, and the listing belongs to the one that died.
    #[test]
    fn a_preset_listed_before_a_crash_recovery_is_another_plugins() {
        tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
        let module = tutti_fixtures::vst3_module();
        let bundle = tutti_plugin_types::bundle::bundle_dir_of(
            &module,
            tutti_plugin_types::bundle::ModuleKind::Vst3,
        )
        .expect("a .vst3 bundle around the module");
        let (catalog, id, _dir) =
            crate::loading::catalog_of(&PluginRef::file(bundle.to_path_buf()));
        let main = tutti_fixtures::main_thread();
        let mut s = Session::builder()
            .outputs_floor(ChannelLayout::STEREO)
            .plugin_recovery(tutti_session::RecoveryPolicy::default())
            .sample_rate(SampleRate::DEFAULT)
            .block_dates(tutti_session::BlockDates::Frames)
            .build()
            .expect("an offline session builds");
        let (_, node) = s
            .load_from_keyed(main, &catalog, &id, Hosting::OutOfProcess, "fx")
            .unwrap();
        let deadline = tutti_platform::Instant::now() + std::time::Duration::from_secs(60);
        let preset = s
            .plugin_view(node)
            .unwrap()
            .presets(main)
            .iter()
            .nth(1)
            .expect("the plugin lists programs");
        assert!(s.load_preset(&"fx", &preset).is_ok(), "listed by this one");

        let before = s.plugin_view(node).unwrap().diagnostics().server_pid();
        s.plugin_view(node).unwrap().diagnostics().terminate(
            tutti_plugin_types::TerminationReason::Hung {
                blocks: 16,
                held: std::time::Duration::from_secs(5),
            },
        );
        loop {
            let _ = s.update_on(main);
            let now = s.plugin_view(node).unwrap().diagnostics().server_pid();
            if now.is_some() && now != before {
                break;
            }
            assert!(
                tutti_platform::Instant::now() < deadline,
                "the plugin never recovered"
            );
            std::thread::yield_now();
        }
        assert!(matches!(
            s.load_preset(&"fx", &preset),
            Err(PresetStartError::OtherPlugin)
        ));
    }
}

#[cfg(feature = "vst2")]
mod vst2 {
    use crate::loading::{Hosted as _, LoadFromKeyed as _, LoadKeyed as _, OpenPlugin as _, Spec};
    use tutti_buffers::ChannelLayout;
    use tutti_fixtures::ScopedEnv;
    use tutti_plugin_db::Hosting;
    use tutti_plugin_types::PluginRef;
    use tutti_plugin_types::PresetId;
    use tutti_plugin_types::PresetSupport;
    use tutti_session::{AnyPlugin, Key, Peer as _, PluginInstance, PresetStartError, Session};
    use tutti_units::SampleRate;

    /// Awaits `call` as a test on a thread the harness spawned does: a plugin in
    /// this process answers at the main thread's tick, so the session ticks
    /// first.
    fn perform<F: std::future::IntoFuture>(s: &mut Session, call: F) -> F::Output {
        let _ = s.update_on(tutti_fixtures::main_thread());
        tutti_fixtures::block_on(call)
    }

    fn probe_with(programs: &str) -> (Session, PluginInstance, Key<AnyPlugin>, ScopedEnv) {
        let mut env = ScopedEnv::new();
        env.set("TUTTI_VST2_PROBE_PROGRAMS", programs);
        let mut s = Session::builder()
            .outputs_floor(ChannelLayout::STEREO)
            .sample_rate(SampleRate::DEFAULT)
            .block_dates(tutti_session::BlockDates::Frames)
            .build()
            .expect("an offline session builds");
        let (plugin, node) = s
            .load_plugin_keyed(
                tutti_fixtures::main_thread(),
                Spec::new(PluginRef::file(tutti_fixtures::vst2_probe().to_path_buf())),
                "fx",
            )
            .expect("the in-process VST2 loads");
        (s, plugin, node, env)
    }

    /// **A listed preset loads by the id it was listed with.** A list of the
    /// probe's three programs, read when the plugin loaded; the third loaded
    /// from its handle and confirmed by the plugin's own current-program query;
    /// an id the plugin never listed is not a handle, and a file load lands
    /// `Unsupported`.
    #[test]
    fn a_listed_preset_loads_by_its_id() {
        let (mut s, plugin, node, _env) = probe_with("3");
        let main = tutti_fixtures::main_thread();
        let info = plugin.info();
        let presets = info.presets();
        assert_eq!(presets.support(), PresetSupport::Full);
        assert!(presets.is_read(), "an in-process list is read at the load");
        assert_eq!(presets.len(), 3, "the probe declared three programs");

        let third = presets.iter().nth(2).expect("three entries");
        let id = third.id().clone();
        let load = s.load_preset(&"fx", &third).unwrap();
        perform(&mut s, load).expect("the plugin takes it");
        assert_eq!(
            s.current_preset(&node, main),
            Some(id.clone()),
            "the plugin took it"
        );

        assert!(presets.get(&id).is_some());
        assert!(presets.get(&PresetId::Number(77)).is_none());
        assert!(
            matches!(
                s.load_preset_file(&"fx", "/x.tutti-preset"),
                Err(PresetStartError::Unsupported)
            ),
            "a list-and-load format takes no file"
        );
    }

    /// **A plugin that declares no programs has no preset support**, not an
    /// empty browser: the format was asked and declined, and a file is
    /// `Unsupported` too.
    #[test]
    fn a_plugin_with_no_programs_has_no_presets() {
        let (s, plugin, _node, _env) = probe_with("0");
        let info = plugin.info();
        assert_eq!(info.presets().support(), PresetSupport::None);
        assert!(info.presets().is_empty());
        assert!(matches!(
            s.load_preset_file(&"fx", "/x.tutti-preset"),
            Err(PresetStartError::Unsupported)
        ));
    }

    /// **A preset listed by one plugin is not loaded into another**: the load
    /// is refused at the call and nothing is sent.
    #[test]
    fn a_preset_of_another_plugin_is_refused_at_the_call() {
        let (mut s, plugin, _node, _env) = probe_with("3");
        let foreign = plugin
            .info()
            .presets()
            .iter()
            .next()
            .expect("a listed preset");
        // Listed before the second plugin loads.
        let second = s
            .open_plugin(
                tutti_fixtures::main_thread(),
                Spec::new(PluginRef::file(tutti_fixtures::vst2_probe().to_path_buf())),
            )
            .expect("a second VST2 loads");
        // A patch declares every key it keeps: the second plugin takes the key
        // `other`, and the first's `fx` goes with the patch.
        let mut declared =
            tutti_session::Declarations::<&'static str, tutti_session::Graph>::default();
        declared.extend([tutti_session::PluginDecl::new("other", second)]);
        s.patch(declared).expect("the second plugin is declared");
        let refused = s.load_preset(&"other", &foreign);
        assert!(
            matches!(refused, Err(PresetStartError::OtherPlugin)),
            "{:?}",
            refused.map(|_| ())
        );
    }

    /// A session with the probe's three programs loaded from a catalog the
    /// test keeps: its catalog and id stay in hand for a second load.
    fn declared() -> (
        Session,
        tutti_plugin_db::Catalog,
        tutti_plugin_types::PluginId,
        PluginInstance,
        Key<AnyPlugin>,
        ScopedEnv,
        tempfile::TempDir,
    ) {
        let mut env = ScopedEnv::new();
        env.set("TUTTI_VST2_PROBE_PROGRAMS", "3");
        let mut s = Session::builder()
            .outputs_floor(ChannelLayout::STEREO)
            .sample_rate(SampleRate::DEFAULT)
            .block_dates(tutti_session::BlockDates::Frames)
            .build()
            .expect("an offline session builds");
        let plugin = PluginRef::file(tutti_fixtures::vst2_probe().to_path_buf());
        let (catalog, id, dir) = crate::loading::catalog_of(&plugin);
        let main = tutti_fixtures::main_thread();
        let (plugin, node) = s
            .load_from_keyed(main, &catalog, &id, Hosting::Auto, "fx")
            .expect("the VST2 loads");
        (s, catalog, id, plugin, node, env, dir)
    }

    /// **A preset of a second plugin is refused until the node has it.** A
    /// second plugin loads in process and waits, in no node. A preset listed
    /// from its info is not the node's plugin's: it is refused at the call and
    /// nothing is sent, while one the node's own plugin listed still loads. Once
    /// the node swaps to the second plugin the two change places.
    #[test]
    fn a_preset_of_a_second_plugin_is_refused_until_the_node_swaps_to_it() {
        let (mut s, catalog, id, first, node, _env, _dir) = declared();
        let main = tutti_fixtures::main_thread();
        let old = first.info().presets().iter().next().unwrap();
        let second = s
            .load_in_process(&id, &catalog)
            .run(main)
            .expect("a second VST2 loads");
        let incoming = second.instance();
        let new = incoming.info().presets().iter().nth(2).unwrap();
        assert_ne!(new, old, "another plugin instance listed it");

        let before = s.current_preset(&node, main);
        let refused = s.load_preset(&"fx", &new);
        assert!(
            matches!(refused, Err(PresetStartError::OtherPlugin)),
            "{:?}",
            refused.map(|_| ())
        );
        let _ = s.update_on(main);
        assert_eq!(s.current_preset(&node, main), before, "nothing was sent");

        let load = s.load_preset(&"fx", &old).unwrap();
        perform(&mut s, load).expect("the node's own plugin lists it");

        s.swap_plugin(node, second, main)
            .expect("the second plugin swaps in");
        assert!(
            matches!(
                s.load_preset(&"fx", &old),
                Err(PresetStartError::OtherPlugin)
            ),
            "the first plugin's list is another instance's now"
        );
        let load = s.load_preset(&"fx", &new).unwrap();
        perform(&mut s, load).expect("the node's new plugin lists it");
    }
}
