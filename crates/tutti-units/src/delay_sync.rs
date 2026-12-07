//! [`DelaySync`]: where a running delay's times come from.

/// Where a running delay's times come from.
///
/// A stepped param ([`UnitParam::Sync`](crate::UnitParam::Sync)): its step is the variant's
/// position in declaration order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum DelaySync {
    /// Seconds: channel 0's time is the delay's own time control, and the channels past the
    /// first follow it or hold times of their own.
    #[default]
    Free,
    /// Notes: each channel is delayed by its note at the tempo.
    Synced,
}
