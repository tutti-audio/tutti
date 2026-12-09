//! A plugin as a load: `load_plugin(id, &catalog)`, awaited, gives a
//! `LoadedPlugin`; a `PluginDecl` of it in `session.patch` puts it in the graph, and the plugin
//! closes with the last clone of its `PluginInstance`. The reference CLAP bundle in a real
//! `plugin-server`; the in-process half is `tests/main_thread/plugin_load_main.rs`.
//!
//! Build the server and the probe first: `cargo build -p tutti-plugin-server
//! -p tutti-plugin-probe`.

use std::time::Duration;

use tutti_buffers::{ChannelLayout, InterleavedMut, MaxBlock};
use tutti_platform::Instant;
use tutti_plugin::catalog::ResolvedHosting;
use tutti_plugin_db::Catalog;
use tutti_plugin_types::{PluginId, PluginRef};
use tutti_session::{
    Declarations, Graph, LoadError, MainOutput, Mention, PatchError, Peer, PluginCause, PluginDecl,
    PluginPatchError, Presence, Session, SwapPluginError, Wires,
};
use tutti_units::Samples;

use crate::loading::{Block as _, Hosted as _};
use crate::support::clap_probe;
use std::future::IntoFuture as _;

const BLOCK: usize = 512;

fn first_id() -> PluginId {
    PluginId::Clap(
        tutti_clap_test_plugin::PLUGIN_ID
            .to_str()
            .expect("utf-8")
            .into(),
    )
}

fn second_id() -> PluginId {
    PluginId::Clap(
        tutti_clap_test_plugin::SECOND_PLUGIN_ID
            .to_str()
            .expect("utf-8")
            .into(),
    )
}

/// A catalog that scanned the reference bundle (both of its plugins), probed
/// before the plugin's variables are set.
fn catalog() -> (Catalog, tempfile::TempDir) {
    let (catalog, _id, dir) = crate::loading::catalog_of(&PluginRef::file(clap_probe()));
    (catalog, dir)
}

/// An offline session whose served plugins render their closed-form tags
/// (`TagOnly`: output channel `c` of port `p` holds `probe_tag(p, c)`).
fn session() -> Session {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tutti_fixtures::set_env("TUTTI_PLUGIN_SERVER", tutti_fixtures::plugin_server());
        tutti_fixtures::set_env("TUTTI_CLAP_PROBE_RENDER_MODE", "2");
    });
    Session::builder()
        .max_block(MaxBlock::of(Samples::new(BLOCK)))
        .build()
        .expect("an offline session builds")
}

/// Updates and renders a block at a time until `done` holds, the output's
/// channel 0 being its argument.
fn render_until(s: &mut Session, what: &str, mut done: impl FnMut(&[f32]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut block = vec![0.0f32; BLOCK * 2];
    loop {
        let _ = s.update();
        s.render(&mut InterleavedMut::new(&mut block, ChannelLayout::STEREO).unwrap());
        let left: Vec<f32> = block.iter().step_by(2).copied().collect();
        if done(&left) {
            return;
        }
        assert!(Instant::now() < deadline, "{what} never happened");
        std::thread::yield_now();
    }
}

/// **A load gives a node whose handle observes it, and the node renders.** The
/// handle reads the plugin the id names, served and live; the node over it
/// renders the plugin's tag (`probe_tag(0, 0)`, 1) on every frame once the
/// server's first blocks arrive.
#[test]
fn a_load_gives_a_node_whose_handle_observes_it_and_renders() {
    let (catalog, _dir) = catalog();
    let mut s = session();
    let opened = s
        .load_out_of_process(&second_id(), &catalog)
        .block()
        .expect("the reference plugin loads");
    let plugin = opened.instance();
    assert_eq!(
        crate::loading::clap_id(plugin.info().plugin()),
        tutti_clap_test_plugin::SECOND_PLUGIN_ID.to_str().unwrap(),
        "the plugin the id names, not the file's first"
    );
    assert_eq!(plugin.info().hosting(), ResolvedHosting::OutOfProcess);
    assert_eq!(plugin.info().id(), &second_id());
    assert!(matches!(plugin.presence(), Presence::Live));
    assert!(!plugin.changed(), "the file is as it was loaded");

    s.patch((
        PluginDecl::new("plugin", opened),
        Mention::new("plugin")
            .output(0)
            .connect(MainOutput::input(0)),
    ))
    .expect("the plugin enters");
    let node = s.plugin_key(&"plugin").unwrap();
    assert!(
        s.plugin_view(node)
            .unwrap()
            .diagnostics()
            .server_pid()
            .is_some(),
        "an out-of-process plugin has its server"
    );
    render_until(&mut s, "the plugin's tag", |left| {
        left.iter().all(|&x| x == 1.0)
    });
}

/// **An out-of-process load is awaited off the main thread, and its node adds
/// and renders on the session's.** The load is `Send`: a thread that is no main
/// thread awaits the launch of the server, and the node it returns carries the module's
/// stamp, takes the session that built the load, and renders the plugin's tag.
#[test]
fn an_out_of_process_load_runs_on_a_spawned_thread_and_its_node_renders() {
    let (catalog, _dir) = catalog();
    let mut s = session();
    let load = s.load_out_of_process(&second_id(), &catalog);
    let opened = std::thread::spawn(move || {
        assert!(
            tutti_plugin_types::MainThreadMarker::new().is_none(),
            "the load runs where no main thread is proved"
        );
        load.block()
    })
    .join()
    .expect("the load's thread ends")
    .expect("the reference plugin loads off the main thread");
    let plugin = opened.instance();
    assert_eq!(plugin.info().hosting(), ResolvedHosting::OutOfProcess);
    assert_eq!(plugin.info().id(), &second_id());
    assert_eq!(
        plugin.asset().name(),
        tutti_plugin_db::canonical_path(&clap_probe())
            .display()
            .to_string(),
        "the stamp is of the plugin's module"
    );
    assert!(!plugin.changed(), "the module is as it was stamped");

    let mut declared = Declarations::<&'static str, Graph>::default();
    declared.extend([Mention::new("plugin").connect(MainOutput).unfaded()]);
    declared.extend([PluginDecl::new("plugin", opened)]);
    s.patch(declared).expect("its session adds it");
    render_until(&mut s, "the plugin's tag", |left| {
        left.iter().all(|&x| x == 1.0)
    });
}

/// **A load that cannot run returns its error, named**: an id the catalog does
/// not hold is `Unresolved` where the load is built, never a default plugin, and a state of another
/// plugin ends the awaited load in `OtherPeer`, before anything opens.
#[test]
fn a_failed_load_returns_its_error() {
    let (catalog, _dir) = catalog();
    let s = session();
    let absent = PluginId::Clap("com.example.absent".into());
    let error = s
        .load_plugin(&absent, &catalog)
        .expect_err("no such plugin");
    assert!(matches!(error, LoadError::Unresolved(_)), "{error:?}");

    let entry = catalog
        .entries()
        .find(|entry| entry.id == Some(&first_id()))
        .expect("the plugin is listed");
    let other = tutti_session::PeerState::of_plugin(entry.plugin_ref(), Vec::new());
    let refused = s
        .load_out_of_process(&second_id(), &catalog)
        .initial_state(tutti_session::Saved::new(other.clone()))
        .block();
    assert!(
        matches!(refused, Err(LoadError::OtherPeer(_))),
        "{refused:?}"
    );
    let _own = s
        .load_out_of_process(&first_id(), &catalog)
        .initial_state(tutti_session::Saved::new(other))
        .block()
        .expect("its own plugin's state loads");
}

/// **A plugin loaded by one session is refused `Stale` by another, by a patch
/// and by `swap_plugin`**: the other session's rate and collector of main-thread
/// work are not the plugin's. The refused patch hands nothing back and drops
/// the load, so its instance reads `Closed`; the refused swap hands the load
/// back, and the session that loaded it takes it.
#[test]
fn a_plugin_of_another_session_is_refused_stale() {
    let (catalog, _dir) = catalog();
    let mut a = session();
    let mut b = session();
    let main = tutti_fixtures::main_thread();
    let refused = a
        .load_out_of_process(&first_id(), &catalog)
        .block()
        .unwrap();
    let dropped = refused.instance();
    assert!(
        matches!(
            b.patch(PluginDecl::new("plugin", refused)),
            Err(PatchError::Plugin(PluginPatchError::Stale {
                key: "plugin"
            }))
        ),
        "patch in another session"
    );
    assert!(
        matches!(dropped.presence(), Presence::Closed),
        "the refused load is released"
    );
    assert_eq!(b.plugins().count(), 0, "no node was added");

    let opened = a
        .load_out_of_process(&first_id(), &catalog)
        .block()
        .unwrap();
    let hosted = b
        .load_out_of_process(&first_id(), &catalog)
        .block()
        .unwrap();
    b.patch(PluginDecl::new("hosted", hosted)).unwrap();
    let at = b.plugin_key(&"hosted").unwrap();
    let Err(SwapPluginError::Stale(opened)) = b.swap_plugin(at, opened, main) else {
        panic!("swap in another session");
    };
    assert!(
        a.patch(PluginDecl::new("opened", opened)).is_ok(),
        "the session that loaded it takes it"
    );
}

/// The cases that name the server by its process id.
#[cfg(target_os = "linux")]
mod process {
    use super::*;

    fn alive(pid: u32) -> bool {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }

    /// **Dropping an unadded node reaps the server**, though its handle lives:
    /// the handle holds readings, not the plugin, and reads `Closed`.
    #[test]
    fn dropping_an_unadded_node_reaps_the_server() {
        let (catalog, _dir) = catalog();
        let mut s = session();
        let opened = s
            .load_out_of_process(&first_id(), &catalog)
            .block()
            .unwrap();
        let plugin = opened.instance();
        let pid = plugin.info().server_pid().expect("a served plugin");
        assert!(alive(pid));
        let clone = plugin.clone();
        drop(plugin);
        let _ = s.update();
        assert!(alive(pid), "the node holds the plugin");
        drop(opened);
        render_until(&mut s, "the server's end", |_| !alive(pid));
        assert!(matches!(clone.presence(), Presence::Closed));
    }

    /// The pids of this process's child processes, from every thread's list.
    fn children() -> Vec<u32> {
        let mut pids = Vec::new();
        for task in std::fs::read_dir("/proc/self/task").expect("the thread list") {
            let Ok(list) = std::fs::read_to_string(task.unwrap().path().join("children")) else {
                continue;
            };
            pids.extend(
                list.split_whitespace()
                    .filter_map(|pid| pid.parse::<u32>().ok()),
            );
        }
        pids
    }

    /// **A load future dropped while the server launches releases the server**:
    /// the launch finishes, finds its reply refused, and closes the plugin it
    /// opened, which reaps the server. The child process is what is observed.
    #[test]
    fn a_dropped_load_future_releases_its_server() {
        let (catalog, _dir) = catalog();
        let s = session();
        assert!(children().is_empty(), "no child before the launch");
        let mut load = Box::pin(s.load_out_of_process(&first_id(), &catalog).into_future());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(
            std::future::Future::poll(load.as_mut(), &mut cx).is_pending(),
            "the launch takes the server's time"
        );
        tutti_fixtures::wait_until("the server to start", Duration::from_secs(120), || {
            !children().is_empty()
        });
        drop(load);
        tutti_fixtures::wait_until("the server to be reaped", Duration::from_secs(120), || {
            children().is_empty()
        });
    }

    /// **A load whose session is gone fails as shut down, and starts nothing**:
    /// the future holds the executor weakly.
    #[test]
    fn a_load_of_a_dropped_session_fails_shut_down_and_starts_no_server() {
        let (catalog, _dir) = catalog();
        let s = session();
        let load = s.load_out_of_process(&first_id(), &catalog);
        drop(s);
        let error = tutti_fixtures::block_on(load).expect_err("the session is gone");
        assert!(
            matches!(&error, LoadError::Plugin(e) if matches!(**e, tutti_plugin_types::IpcError::ShutDown)),
            "{error:?}"
        );
        assert!(children().is_empty(), "no server was launched");
    }

    /// **A node keeps its plugin alive after the app drops its handle**, and the
    /// node's removal is what releases it, the handle reading `Closed`.
    #[test]
    fn a_node_keeps_its_plugin_alive_after_the_app_drops_its_handle() {
        let (catalog, _dir) = catalog();
        let mut s = session();
        let opened = s
            .load_out_of_process(&first_id(), &catalog)
            .block()
            .unwrap();
        let watch = opened.instance();
        let pid = watch.info().server_pid().expect("a served plugin");
        let mut declared = Declarations::<&'static str, Graph>::default();
        declared.extend([Mention::new("plugin").connect(MainOutput).unfaded()]);
        declared.extend([PluginDecl::new("plugin", opened)]);
        s.patch(declared).unwrap();
        let node = s.plugin_key(&"plugin").unwrap();
        let kept = watch.clone();
        drop(watch);
        render_until(&mut s, "the plugin's tag", |left| {
            left.iter().all(|&x| x == 1.0)
        });
        assert!(alive(pid), "the node holds the plugin");
        assert!(matches!(kept.presence(), Presence::Live));

        s.remove(node).unwrap();
        render_until(&mut s, "the server's end", |_| !alive(pid));
        assert!(matches!(kept.presence(), Presence::Closed));
    }

    /// **A plugin that died before it had a node is lost, and refuses one**: the
    /// handle reads `Lost`, and neither a node nor a swap takes it.
    #[test]
    fn a_plugin_dead_before_its_node_is_lost_and_refuses_one() {
        let (catalog, _dir) = catalog();
        let mut s = session();
        let main = tutti_fixtures::main_thread();
        let opened = s
            .load_out_of_process(&first_id(), &catalog)
            .block()
            .unwrap();
        let plugin = opened.instance();
        let pid = plugin.info().server_pid().expect("a served plugin");
        let killed = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .expect("kill runs");
        assert!(killed.success());
        render_until(&mut s, "the loss", |_| !plugin.presence().is_live());
        assert!(matches!(
            plugin.presence(),
            Presence::Lost(PluginCause::Died(_))
        ));
        let host = s
            .load_out_of_process(&first_id(), &catalog)
            .block()
            .unwrap();
        s.patch(PluginDecl::new("host", host)).unwrap();
        let node = s.plugin_key(&"host").unwrap();
        let Err(SwapPluginError::Lost(dead)) = s.swap_plugin(node, opened, main) else {
            panic!("a lost plugin is refused by a swap");
        };
        assert!(matches!(
            s.patch(PluginDecl::new("dead", dead)),
            Err(PatchError::Plugin(PluginPatchError::Lost { key: "dead" }))
        ));
    }

    /// **`changed()` reads the plugin's module, not its bundle directory.** A
    /// bundle's directory keeps its modification time when the module inside is
    /// rewritten; the handle stamps the module, so setting the module's time
    /// moves it.
    #[test]
    fn changed_reads_the_module_inside_a_bundle() {
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("plugin-load-bundle.{}", std::process::id()));
        let arch = tutti_plugin_types::bundle::native_arch_subdirs()[0];
        let module_dir = dir.join("Probe.clap/Contents").join(arch);
        std::fs::create_dir_all(&module_dir).unwrap();
        let module = module_dir.join("Probe.so");
        std::fs::copy(clap_probe(), &module).unwrap();
        let (catalog, id, _scratch) =
            crate::loading::catalog_of(&PluginRef::file(dir.join("Probe.clap")));
        let s = session();
        let opened = s
            .load_out_of_process(&id, &catalog)
            .block()
            .expect("the bundle loads");
        let plugin = opened.instance();
        assert_eq!(plugin.asset().name(), module.display().to_string());
        assert!(!plugin.changed(), "as loaded");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&module)
            .unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(4_000_000_000))
            .unwrap();
        assert!(plugin.changed(), "the module was rewritten");
    }
}
