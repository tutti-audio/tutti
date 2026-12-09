//! A VST3 factory's `kClassesDiscardable` is the listing's cacheability.

use tutti_fixtures::main_thread;
use tutti_plugin_types::{Cacheability, Describe};
use tutti_vst3_host::Vst3Loaded;

/// A factory that sets `kClassesDiscardable` describes as uncacheable and still
/// lists its class; one that does not describes as cacheable.
///
/// Spec: tutti.load.describe#4
#[test]
fn a_factory_that_discards_its_class_list_describes_uncacheable() {
    let flagged = tutti_fixtures::cdylib("tutti_module_plugin", "tutti-module-plugin");
    let listing = Vst3Loaded::describe(main_thread(), &flagged).expect("the fixture describes");
    assert_eq!(listing.cacheability(), Cacheability::Uncacheable);
    assert_eq!(listing.plugins().len(), 1, "the fixture lists one class");

    let shared = tutti_fixtures::cdylib("tutti_shared_plugin", "tutti-shared-plugin");
    let listing =
        Vst3Loaded::describe(main_thread(), &shared).expect("the shared plugin describes");
    assert_eq!(listing.cacheability(), Cacheability::Cacheable);
    assert!(!listing.plugins().is_empty());
}
