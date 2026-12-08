//! The host contract: the same cases against every plugin format, driven
//! through `Loaded`, `Processor`, `Controller` and `Control` on the format's
//! real host and the one test plugin (`tutti-shared-plugin`).
//!
//! A format is a [`Format`] and a test file,
//! `contract!(Format, gaps = N, hostings = [InProcess, OutOfProcess])`, with
//! `only = [case, ..]` after it for a case only that format can run (a flag no
//! other format has). The
//! expected figures are in [`spec`], not imported from the plugin. A case a
//! format cannot pass is a [`Gap`]: it must fail with the stated text, and `N`
//! must equal the number of gaps, so none is added unnoticed. `hostings` names
//! the markers the format's loaded type implements: each one
//! listed is checked at compile time, and `cargo xtask check-hosting` fails an
//! impl the list leaves out.
#![allow(
    clippy::disallowed_methods,
    reason = "test support: it starts the threads its tests race"
)]

mod active;
mod cases;
mod format;
mod formats;
mod plugin;
pub mod spec;
mod transcript;

pub use active::{Active, BLOCK, RATE, Render, Width, prepare};
pub use cases::*;
pub use format::{Format, Gap, ParamTiming, run};
#[cfg(target_os = "macos")]
pub use formats::Au;
pub use formats::{Clap, Vst2, Vst3, Vst3Cpp};
#[cfg(target_os = "macos")]
pub use plugin::au_bundle;
pub use plugin::{bundle_of, clap as clap_path, library, vst3_cpp_module, vst3_module};
pub use transcript::{
    CLOSED_ON_CREATOR, Kind, Logged, Pulled, Shell, ThroughController, Told, Transcript,
    close_record_path, find_blob, patch_level, patch_lines, patch_mode, replace_blob, select,
    select_table, set_level, set_mode, set_ports, set_pulls, state_with_fault, state_with_rings,
    transcript,
};
pub use tutti_fixtures::RtAllocCheck;
pub use tutti_plugin_types::{InProcess, OutOfProcess};

/// The case list, once: a test per case, and the names a [`Gap`] may use.
#[macro_export]
macro_rules! contract {
    ($fmt:ty, gaps = $gaps:expr, hostings = [$($hosting:ident),+ $(,)?]
     $(, only = [$($only:ident),+ $(,)?])?) => {
        const _: fn() = || {
            $({
                fn hosted<T: $crate::$hosting>() {}
                hosted::<<$fmt as $crate::Format>::L>();
            })+
        };
        $crate::contract!(@each $fmt, $gaps, [$($($only),+)?],
            routing_tag_oracle,
            reconfigure_keeps_rendering,
            buses_reported,
            latency_reported,
            latency_applied,
            reset_clears_the_delay_line,
            tail_reported,
            tail_markers_reported,
            the_control_surface_answers_alike_loaded_and_active,
            a_gesture_is_reported_in_order,
            the_document_state_notice_raises_nothing,
            a_host_gesture_reaches_the_plugin_as_the_format_defines,
            parameters_listed,
            presets_listed_in_order,
            an_unlisted_preset_is_answered_as_the_format_defines,
            own_bypass_is_declared_and_written,
            the_bypass_parameter_is_not_a_listed_control,
            a_control_carries_what_the_plugin_declares_of_it,
            the_plugins_declared_tables_are_listed,
            a_changed_controller_table_reaches_the_app_unasked,
            the_plugins_own_midi_learn_is_told_every_live_controller,
            parameter_conversion_is_the_formats_own,
            parameter_round_trip,
            unlisted_parameter_is_none,
            undeclared_parameter_write_is_refused,
            read_only_parameter_write_is_refused,
            automation_to_a_read_only_parameter_is_not_applied,
            automation_to_an_undeclared_parameter_is_not_applied,
            active_write_applied,
            automation_point_offset,
            automation_segment_and_step,
            note_at_offset,
            arrival_is_ordered_and_sized,
            transport_reaches_the_plugin,
            the_automation_mode_reaches_the_plugin,
            transport_change_is_told_at_its_frame,
            a_seek_inside_a_block_is_told_at_its_frame,
            a_loop_wrap_inside_a_block_is_told_at_its_frame,
            events_after_a_transport_change_keep_their_frames,
            state_round_trip,
            loaded_write_reaches_the_audio,
            loaded_write_survives_a_save,
            reopen_is_a_fresh_instance,
            corrupt_state_leaves_plugin_usable,
            halves_of_two_activations_are_stuck,
            widths_report_the_declared_precision,
            f64_carries_same_audio,
            overflowing_log_fails_the_oracle,
            the_last_handle_dropped_off_the_main_thread_closes_on_the_main_thread,
            process_does_not_allocate);
    };
    (@each $fmt:ty, $gaps:expr, [$($only:ident),*], $($case:ident),*) => {
        // One allocator per test binary, for `process_does_not_allocate`.
        #[global_allocator]
        static ALLOCATOR: $crate::RtAllocCheck = $crate::RtAllocCheck;

        $( #[test] fn $case() { $crate::run::<$fmt>(stringify!($case), $crate::$case::<$fmt>) } )*
        $( #[test] fn $only() { $crate::run::<$fmt>(stringify!($only), $crate::$only::<$fmt>) } )*

        #[test]
        fn the_gaps_are_the_declared_ones() {
            use $crate::Format as _;
            let cases = [$(stringify!($case),)* $(stringify!($only)),*];
            assert_eq!(<$fmt>::GAPS.len(), $gaps, "the number of declared gaps");
            for (name, gap) in <$fmt>::GAPS {
                assert!(cases.contains(name), "gap `{name}` ({}) names no case", gap.why);
            }
        }
    };
}
