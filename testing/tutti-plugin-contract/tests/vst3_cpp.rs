//! The contract against VST3 (C++ plugin).

tutti_plugin_contract::contract!(
    tutti_plugin_contract::Vst3Cpp,
    gaps = 2,
    hostings = [InProcess, OutOfProcess],
    only = [
        an_output_flag_is_never_trusted_over_the_buffer,
        the_notes_of_other_groups_are_refused_inputs
    ]
);
