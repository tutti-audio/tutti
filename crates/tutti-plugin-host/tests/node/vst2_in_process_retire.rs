//! **A removed in-process VST2 node is dropped on the control side, never on the audio thread.**
//!
//! The node holds the plugin's `Processor` and so its `RenderHandle`. Dropping the last
//! `RenderHandle` (the instance having closed first) hands the core to its owner's `MainWork`
//! (`MainWorkHandle::defer`), which allocates: it must never run on the audio thread. What
//! keeps it off is the graph: the executor moves a retired unit into the commit box it sends
//! back (`tutti-graph`'s `exec.rs`, the `retired` pushes in `apply_pending`), the editor's
//! `collect` drops it on the control side, and a unit dropped inside the audio scope panics in
//! a debug build (`NodeBox`'s `ControlDrop` field).
//!
//! The test removes the node while the engine renders, applies the removal and renders the next
//! blocks under `RtScope`, reads the plugin's close count (the plugin's own view: 0,
//! nothing closed on the audio side), then collects on the control thread and reads it again
//! (1).

use tutti_graph::{
    Editor, OutputPort, PortSource,
    testing::{WireDeclared, declare_outputs},
};

use std::path::PathBuf;
use tutti_buffers::MaxBlock;
use tutti_vst2_host::Vst2Loaded;

use tutti_graph_node::{NodeKey, Prepare, TransportPosition, Unforkable};
use tutti_plugin_host::load_client;
use tutti_units::{SampleRate, Samples};

const RATE: f64 = 48_000.0;
const BLOCK: usize = 64;

/// The probe's count of `effClose`s, read from the image the host loaded (the linked rlib is a
/// separate image with separate statics); the image is kept mapped.
fn close_count(path: &PathBuf) -> u32 {
    // SAFETY: the path is the cdylib this crate's dev-dependency built.
    let lib = unsafe { libloading::Library::new(path) }.expect("re-open the probe");
    // SAFETY: the symbol is the probe's `#[no_mangle]` export.
    let sym: libloading::Symbol<*mut std::ffi::c_void> =
        unsafe { lib.get(b"tutti_vst2_probe_close_count\0") }.expect("probe export");
    // SAFETY: the export has this signature.
    let f: extern "C" fn() -> u32 = unsafe { std::mem::transmute(*sym) };
    let n = f();
    std::mem::forget(lib);
    n
}

fn block(exec: &mut tutti_graph::Executor, left: &mut [f32], right: &mut [f32]) {
    exec.process(
        BLOCK,
        &TransportPosition::default(),
        &[],
        &mut [left, right],
    );
}

#[test]
fn a_removed_vst2_node_is_dropped_on_the_control_side() {
    let main = tutti_fixtures::main_thread();
    let path = tutti_fixtures::vst2_probe().to_path_buf();
    let (unit, handle) = load_client::<Vst2Loaded, f32>(
        main,
        &tutti_fixtures::pumped_work(),
        &tutti_plugin_types::PluginRef::file(&path),
        SampleRate::of(RATE),
    )
    .expect("the probe loads in process");

    let key = NodeKey(1);
    let (mut editor, mut exec) = Editor::new(Prepare::new(
        SampleRate::of(RATE),
        MaxBlock::of(Samples::new(BLOCK)),
    ));
    editor.insert(key, "vst2", Unforkable(unit.bind(tutti_fixtures::tempo())));
    editor
        .wire_declared_outputs((0..2).map(|port| PortSource::Node(OutputPort::new(key, port))))
        .unwrap();
    editor.commit().expect("commits");
    let mut left = vec![0.0f32; BLOCK];
    let mut right = vec![0.0f32; BLOCK];
    for _ in 0..4 {
        block(&mut exec, &mut left, &mut right);
    }
    assert_ne!(left[0], 0.0, "the plugin renders before the removal");

    // The node is the last holder of the instance once the handle goes.
    drop(handle);
    let before = close_count(&path);

    editor.remove(key);
    declare_outputs(&mut editor, tutti_buffers::ChannelLayout::clamped(2));
    editor.commit().expect("the removal commits");
    // The executor applies the removal under `RtScope`: the unit moves into the commit box (a
    // drop here would abort the test binary); the blocks that follow render under it too.
    exec.apply_pending();
    for _ in 0..4 {
        block(&mut exec, &mut left, &mut right);
    }
    assert_eq!(
        close_count(&path),
        before,
        "the audio side closed the plugin: the unit was dropped there"
    );

    // The control side collects: the unit drops here, on the thread that made the instance.
    let retired = editor.collect();
    assert_eq!(retired, vec![key], "the commit box brought the unit back");
    assert_eq!(
        close_count(&path),
        before + 1,
        "the control-side drop closed the plugin, once"
    );
}

/// The probe loaded with its main-thread work going to `work`, then dropped whole on a
/// thread that is not the one that made it: the close it owes goes to `work`'s collector.
fn loaded_and_dropped_off_main(work: &tutti_plugin_types::MainWorkHandle, path: &std::path::Path) {
    let (unit, handle) = load_client::<Vst2Loaded, f32>(
        tutti_fixtures::main_thread(),
        work,
        &tutti_plugin_types::PluginRef::file(path),
        SampleRate::of(RATE),
    )
    .expect("the probe loads in process");
    std::thread::spawn(move || drop((unit, handle)))
        .join()
        .expect("the drop does not panic");
}

/// **A collector closes only the plugins loaded onto its own handle.** Two collectors each
/// get a plugin that is then dropped off the main thread: running one closes one plugin,
/// running the other closes the other, and a second run closes nothing.
#[test]
fn a_collector_runs_only_its_own_plugins_closes() {
    let main = tutti_fixtures::main_thread();
    let path = tutti_fixtures::vst2_probe().to_path_buf();
    let ((a, work_a), (b, work_b)) = (
        tutti_plugin_types::MainWork::new(),
        tutti_plugin_types::MainWork::new(),
    );
    let before = close_count(&path);
    loaded_and_dropped_off_main(&work_a, &path);
    loaded_and_dropped_off_main(&work_b, &path);
    assert_eq!(
        close_count(&path),
        before,
        "no close ran off the main thread"
    );

    a.run(main);
    assert_eq!(close_count(&path), before + 1, "a closed a's plugin alone");
    b.run(main);
    assert_eq!(close_count(&path), before + 2, "b closed b's");
    a.run(main);
    b.run(main);
    assert_eq!(close_count(&path), before + 2, "each close ran once");
}
