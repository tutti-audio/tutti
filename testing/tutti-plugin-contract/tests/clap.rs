//! The contract against CLAP.

tutti_plugin_contract::contract!(
    tutti_plugin_contract::Clap,
    gaps = 1,
    hostings = [InProcess, OutOfProcess]
);

/// The case only CLAP has (the flag it states is CLAP's), outside the `contract!`
/// list that runs every case on every format; it is never a gap.
#[test]
fn a_requires_process_write_is_stated_pending_until_a_block() {
    use tutti_plugin_contract::{
        Clap, Format, a_requires_process_write_is_stated_pending_until_a_block as case, run,
    };
    const NAME: &str = "a_requires_process_write_is_stated_pending_until_a_block";
    assert!(
        Clap::GAPS.iter().all(|(name, _)| *name != NAME),
        "never a gap"
    );
    run::<Clap>(NAME, case::<Clap>);
}
