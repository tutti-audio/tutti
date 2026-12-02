//! The contract against CLAP.

tutti_plugin_contract::contract!(
    tutti_plugin_contract::Clap,
    gaps = 1,
    hostings = [InProcess, OutOfProcess],
    only = [a_requires_process_write_is_stated_pending_until_a_block]
);
