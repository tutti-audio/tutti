//! A plugin's edit controller is told every value the plugin runs with, once: the
//! shared plugin's VST3, hosted in a real `plugin-server` and in this process.
//!
//! A plugin hosted in process is driven from the main thread, which the default
//! harness's threads are not, so the target sets `harness = false` and owns
//! `main()` (`tutti_fixtures::main_thread_cases`). It is a binary of its own: the
//! shared plugin's entry points do not link into the binary that links the
//! reference probe. **Build `plugin-server` and `plugin-probe` first**
//! (`cargo build -p tutti-plugin-server -p tutti-plugin-probe`); a missing one
//! is a failure, never a skip.

/// An allocation inside an `RtScope` aborts the running test.
#[global_allocator]
static ALLOC: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

#[path = "../support/loading.rs"]
mod loading;

#[path = "plugin_inform.rs"]
mod inform;

use tutti_plugin_db::Hosting;

macro_rules! both_hostings {
    (both: [$($case:ident,)*], in_process: [$($only:ident,)*],) => {
        const CASES: &[(&str, fn())] = &[
            $(
                (
                    concat!("in_process::", stringify!($case)),
                    || inform::$case(Hosting::InProcess),
                ),
                (
                    concat!("served::", stringify!($case)),
                    || inform::$case(Hosting::OutOfProcess),
                ),
            )*
            $(
                (
                    concat!("in_process::", stringify!($only)),
                    || inform::$only(Hosting::InProcess),
                ),
            )*
        ];
    };
}

inform::cases!(both_hostings);

fn main() {
    tutti_fixtures::main_thread_cases(CASES);
}
