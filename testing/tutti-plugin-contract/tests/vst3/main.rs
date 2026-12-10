//! The contract against VST3 (Rust plugin), and what VST3 alone asks of a
//! host, against both VST3 plugins (`spec`).

mod spec;

tutti_plugin_contract::contract!(
    tutti_plugin_contract::Vst3,
    gaps = 2,
    hostings = [InProcess, OutOfProcess],
    only = [
        an_output_flag_is_never_trusted_over_the_buffer,
        the_notes_of_other_groups_are_refused_inputs
    ]
);
