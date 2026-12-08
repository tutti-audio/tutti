//! A VST3 module whose factory sets `kComponentNonDiscardable`, opened twice through
//! `tutti-vst3-flags-plugin`, which counts its module entries and exits in the loaded image.

use tutti_vst3_ffi::Module;

fn first_class_name(module: &Module) -> String {
    module
        .class_info(0)
        .expect("the fixture lists one class")
        .name
}

/// A non-discardable module's exit ran and its image stayed mapped after the drop.
///
/// Spec: tutti.load.vst3#4, tutti.load.module#1
#[test]
fn a_non_discardable_module_is_exited_and_stays_mapped_after_its_drop() {
    let path = tutti_fixtures::cdylib("tutti_vst3_flags_plugin", "tutti-vst3-flags-plugin");

    let first = Module::open(&path, crate::active::panics()).expect("the fixture opens");
    assert_eq!(first_class_name(&first), "entries=1 exits=0");
    drop(first);

    // A fresh image would read entries=1; entries=2 means the first image survived the
    // drop, and exits=1 that its exit point ran.
    let second = Module::open(&path, crate::active::panics()).expect("the fixture reopens");
    assert_eq!(first_class_name(&second), "entries=2 exits=1");
}
