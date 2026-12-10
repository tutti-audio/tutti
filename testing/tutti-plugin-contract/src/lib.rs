//! The host contract: the same cases against every plugin format, driven
//! through `Loaded`, `Processor`, `Controller` and `Control` on the format's
//! real host and the one test plugin (`tutti-shared-plugin`).
//!
//! A format is a [`Format`] and a test file,
//! `contract!(Format, gaps = N, hostings = [InProcess, OutOfProcess])`, with
//! `only = [case, ..]` after it for a case only that format can run (a flag no
//! other format has) and `in_process_only = [case, ..]` for one that reads the
//! plugin through the format's own host. The
//! expected figures are in [`spec`], not imported from the plugin. A case a
//! format cannot pass is a [`Gap`]: it must fail with the stated text, and `N`
//! must equal the number of gaps, so none is added unnoticed. `hostings` lists
//! the hostings to run, `InProcess` and `OutOfProcess` (`cargo xtask
//! check-hosting` fails a listing that leaves out a marker the format's loaded
//! type implements), and each one listed is a run of every case:
//! [`InProcessRun`] loads the plugin through the format's own host (tests
//! under `in_process::`), and [`OutOfProcessRun`] serves it from a
//! `plugin-server` process (`out_of_process::`). A case is generic over
//! [`Hosting`] and drives the plugin through `Loaded`, `Processor` and
//! [`Shell`]; what only one hosting can read is a bound only its arm meets
//! ([`RendersHere`], [`ForwardsInputFlags`]), and a case that reads the plugin
//! through the format's own host is bounded `H: Hosting<F, L = F::L>`. Only
//! [`InProcessRun`] meets either, so those cases run in process alone. A served
//! plugin renders in chunks and a chunk late: [`Render`] cuts a block at the
//! chunk edges and hands back the frames that are the block's own, so a case
//! holds the served audio to the figures of a plugin that renders in place.
#![allow(
    clippy::disallowed_methods,
    reason = "test support: it starts the threads its tests race"
)]

mod active;
mod cases;
mod format;
mod formats;
mod hosting;
mod plugin;
pub mod spec;
mod transcript;

pub use active::{Active, BLOCK, MAX_BLOCK, RATE, Render, Width, prepare};
pub use cases::*;
pub use format::{Format, Gap, ParamTiming, run};
#[cfg(target_os = "macos")]
pub use formats::Au;
pub use formats::{Clap, Vst2, Vst3, Vst3Cpp};
pub use hosting::{ForwardsInputFlags, Hosting, InProcessRun, OutOfProcessRun, RendersHere};
#[cfg(target_os = "macos")]
pub use plugin::au_bundle;
pub use plugin::{
    bundle_of, clap as clap_path, library, plugin_file, vst3_cpp_module, vst3_module,
};
pub use transcript::{
    CLOSED_ON_CREATOR, Kind, Logged, PoolSeen, Pulled, Shell, ThroughController, Told, Transcript,
    close_record_path, find_blob, patch_level, patch_lines, patch_mode, replace_blob, select,
    select_pool_on_load, select_table, set_level, set_mode, set_ports, set_pulls, state_with_fault,
    state_with_rings, transcript,
};
pub use tutti_fixtures::RtAllocCheck;

/// The case list, once: a test per case in each listed hosting (`in_process::`
/// and `out_of_process::`, the module the conformance report reads the hosting
/// from), and the names a [`Gap`] may use.
///
/// `only = [..]` names cases only this format has, run in every hosting;
/// `in_process_only = [..]` names the cases of this format that only the
/// in-process hosting can run. A case that reads the plugin through the
/// format's own host (the parameter surface) or reads what only that hosting
/// can (the allocation scan) is bounded by what only [`InProcessRun`]
/// satisfies, so it is in the list's in-process part.
#[macro_export]
macro_rules! contract {
    ($fmt:ty, gaps = $gaps:expr, hostings = [$($hosting:ident),+ $(,)?]
     $(, only = [$($only:ident),+ $(,)?])?
     $(, in_process_only = [$($in_process_only:ident),+ $(,)?])?) => {
        // One allocator per test binary, for `process_does_not_allocate`.
        #[global_allocator]
        static ALLOCATOR: $crate::RtAllocCheck = $crate::RtAllocCheck;

        #[test]
        fn the_gaps_are_the_declared_ones() {
            use $crate::Format as _;
            assert_eq!(
                <$fmt>::GAPS.len() + <$fmt>::SERVED_GAPS.len(),
                $gaps,
                "the number of declared gaps"
            );
        }

        $crate::contract!(@hostings [$($hosting),+] $fmt,
            [$($($only),+)?],
            [
                $($($in_process_only,)+)?
                a_host_gesture_reaches_the_plugin_as_the_format_defines,
                parameters_listed,
                presets_listed_in_order,
                an_unlisted_preset_is_answered_as_the_format_defines,
                own_bypass_is_declared_and_written,
                the_bypass_parameter_is_not_a_listed_control,
                a_control_carries_what_the_plugin_declares_of_it,
                parameter_conversion_is_the_formats_own,
                parameter_round_trip,
                unlisted_parameter_is_none,
                undeclared_parameter_write_is_refused,
                read_only_parameter_write_is_refused,
                state_round_trip,
                loaded_write_reaches_the_audio,
                loaded_write_survives_a_save,
                reopen_is_a_fresh_instance,
                corrupt_state_leaves_plugin_usable,
                the_last_handle_dropped_off_the_main_thread_closes_on_the_main_thread,
                process_does_not_allocate,
                a_block_alone_tells_the_plugins_learn_nothing
            ],
            [
                buses_reported,
                routing_tag_oracle,
                reconfigure_keeps_rendering,
                latency_applied,
                reset_clears_the_delay_line,
                automation_to_a_read_only_parameter_is_not_applied,
                automation_to_an_undeclared_parameter_is_not_applied,
                automation_point_offset,
                note_at_offset,
                arrival_is_ordered_and_sized,
                f64_carries_same_audio,
                overflowing_log_fails_the_oracle,
                active_write_applied,
                latency_reported,
                tail_reported,
                tail_markers_reported,
                the_control_surface_answers_alike_loaded_and_active,
                the_document_state_notice_raises_nothing,
                a_gesture_is_reported_in_order,
                the_plugins_declared_tables_are_listed,
                a_changed_controller_table_reaches_the_app_unasked,
                the_plugins_own_midi_learn_is_told_every_live_controller,
                automation_segment_and_step,
                transport_reaches_the_plugin,
                the_automation_mode_reaches_the_plugin,
                transport_change_is_told_at_its_frame,
                events_after_a_transport_change_keep_their_frames,
                a_seek_inside_a_block_is_told_at_its_frame,
                a_loop_wrap_inside_a_block_is_told_at_its_frame,
                halves_of_two_activations_are_stuck,
                widths_report_the_declared_precision
            ]);
    };
    (@hostings [] $fmt:ty, $only:tt, $in_process:tt, $shared:tt) => {};
    (@hostings [$hosting:ident $(, $more:ident)*] $fmt:ty,
     $only:tt, $in_process:tt, $shared:tt) => {
        $crate::contract!(@hosting $hosting, $fmt, $only, $in_process, $shared);
        $crate::contract!(@hostings [$($more),*] $fmt, $only, $in_process, $shared);
    };
    (@hosting InProcess, $fmt:ty, $only:tt, $in_process:tt, $shared:tt) => {
        mod in_process {
            $crate::contract!(@cases $crate::InProcessRun, $fmt, $only, $in_process, $shared);
        }
    };
    (@hosting OutOfProcess, $fmt:ty, $only:tt, $in_process:tt, $shared:tt) => {
        mod out_of_process {
            $crate::contract!(@cases $crate::OutOfProcessRun, $fmt, $only, [], $shared);
        }
    };
    (@cases $arm:ty, $fmt:ty, [$($only:ident),*], [$($in_process:ident),*],
     [$($case:ident),*]) => {
        $( #[test] fn $case() {
            $crate::run::<$fmt>(
                <$arm as $crate::Hosting<$fmt>>::GAPS, stringify!($case), $crate::$case::<$fmt, $arm>)
        } )*
        $( #[test] fn $in_process() {
            $crate::run::<$fmt>(
                <$arm as $crate::Hosting<$fmt>>::GAPS, stringify!($in_process), $crate::$in_process::<$fmt, $arm>)
        } )*
        $( #[test] fn $only() {
            $crate::run::<$fmt>(
                <$arm as $crate::Hosting<$fmt>>::GAPS, stringify!($only), $crate::$only::<$fmt, $arm>)
        } )*

        #[test]
        fn the_gaps_name_cases() {
            let cases = [$(stringify!($case),)* $(stringify!($in_process),)*
                         $(stringify!($only)),*];
            for (name, gap) in <$arm as $crate::Hosting<$fmt>>::GAPS {
                assert!(cases.contains(name), "gap `{name}` ({}) names no case", gap.why);
            }
        }
    };
}
