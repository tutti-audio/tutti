//! The control-side adoption of a published cell.

use arc_lend::{Collector, Publisher};

/// Something that holds published cells and hands each to a [`Collector`].
///
/// The one-sentence boundary: a holder of published cells names them to its
/// owner's collector. [`Publisher`] is the first implementor; a node's controls
/// (a handle over one or more cells) implement it by adopting each, and a
/// type-erased holder (a node's parts, a stream) is a `dyn Adopt`. **Control
/// thread only**, like `publish`: never call it from the audio thread.
///
/// A cell has one adopter at most, so a holder is adopted where its owner first
/// takes it (a node entering the graph, a cell the owner makes). Adopting a cell
/// the same collector already holds changes nothing (a node re-added over a
/// stream's cells adopts them again); a cell another collector adopted panics
/// with the cell named, on the control side: two owners would keep the cell,
/// and the values its readers last held, alive for good.
///
/// ```
/// use tutti_rt::{Adopt, Collector, Publisher};
///
/// let mut collector = Collector::new();
/// let cell = Publisher::new(1_u32);
/// cell.adopt(&mut collector);
/// cell.publish(2);
/// assert!(collector.tick().is_empty(), "no reader holds the first value");
/// ```
pub trait Adopt {
    /// Adopts every cell this holds into `collector`.
    ///
    /// # Panics
    ///
    /// If a cell is already adopted by another collector.
    fn adopt(&self, collector: &mut Collector);
}

impl<T: Send + Sync + 'static> Adopt for Publisher<T> {
    fn adopt(&self, collector: &mut Collector) {
        // `add` refuses a cell this collector holds already: adopted before.
        if !collector.add(self) {
            return;
        }
        assert!(
            collector.adopt(self),
            "a published cell is adopted by one collector: this `Publisher<{}>` already has an adopter",
            std::any::type_name::<T>()
        );
    }
}
