//! The contract against CLAP.

tutti_plugin_contract::contract!(
    tutti_plugin_contract::Clap,
    gaps = 3,
    hostings = [InProcess, OutOfProcess],
    only = [
        an_output_flag_is_never_trusted_over_the_buffer,
        a_requires_process_write_is_stated_pending_until_a_block,
        an_unfed_input_channel_is_flagged_constant_over_silence,
        a_declared_port_pair_shares_one_buffer
    ]
);
