//! The control-side upkeep a holder of published cells does on its owner's tick.

/// What a holder of published cells does on its owner's control-thread tick
/// beyond what the owner's [`Collector`](crate::Collector) frees: its cells are
/// adopted ([`Adopt`](crate::Adopt)), and this is the rest of its upkeep (a
/// pool sends the voices a full ring held back, collects what the audio thread
/// retired). **Control thread only**, like `publish`: never call it from the
/// audio thread. With nothing to do it returns at once, so a tick can call it
/// every time. A holder whose upkeep is only freeing what a publish retired has
/// no impl.
pub trait Reclaim {
    /// Does the upkeep.
    fn reclaim(&self);
}
