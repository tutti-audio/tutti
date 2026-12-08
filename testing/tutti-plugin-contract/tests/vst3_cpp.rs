//! The contract against VST3 (C++ plugin).

tutti_plugin_contract::contract!(
    tutti_plugin_contract::Vst3Cpp,
    gaps = 0,
    hostings = [InProcess, OutOfProcess],
    only = [an_output_flag_is_never_trusted_over_the_buffer]
);
