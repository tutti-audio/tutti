//! A node's published values: the cells a session writes at `update()` and the
//! node reads once per block through a [`Reader`](tutti_rt::Reader).

use std::any::{Any, TypeId};
use std::sync::Arc;

use tutti_rt::Publisher;

/// Which published value of a node a cell is, and the type it holds: the
/// vocabulary a session addresses a node's values by. A kind is an
/// uninhabited type declared next to its value (`enum Window {}`), so a kind
/// has one value type and a node cannot declare another for it.
pub trait PublishedKind: 'static {
    /// The value the key's target reads and writes.
    type Value: Clone + PartialEq + Send + Sync + 'static;
}

/// That the node `Self` publishes a value of the kind `K`, whose value is
/// `K::Value`. What a typed key's method for that kind needs, and what a node
/// writes beside its [`NodeParts::published`](crate::NodeParts::published) call.
///
/// A session addresses the kinds it knows. A node that publishes a kind the
/// session does not know has nothing that can address its value, and the
/// session leaves it out.
pub trait HasPublished<K: PublishedKind> {}

/// A cell the control side reads and replaces one published value through.
/// Control thread only: the session calls it under its value lock.
///
/// Whose collector adopts the cell is the node's to say where it declares the
/// entry: `NodeParts::published` for a cell the node owns (the session
/// adopts it with the node), `NodeParts::published_shared` for one another
/// owner holds and adopts.
pub trait Published: Send + Sync + 'static {
    /// The value in force.
    type Value: Clone + PartialEq + Send + Sync + 'static;

    /// The value now.
    fn current(&self) -> Self::Value;

    /// Publishes `value`; an equal one may change nothing.
    fn replace(&self, value: &Self::Value);
}

/// A published `T`: the value in force is read and replaced as the `T` itself.
impl<T: Clone + PartialEq + Send + Sync + 'static> Published for Publisher<T> {
    type Value = T;

    fn current(&self) -> T {
        (*Self::current(self)).clone()
    }

    fn replace(&self, value: &T) {
        if *Self::current(self) != *value {
            self.publish(value.clone());
        }
    }
}

/// One published cell of a node as `NodeParts` carries it: its kind and the
/// cell, an `Arc<dyn Published<Value = K::Value>>` behind `Any`.
pub struct ErasedPublished {
    kind: TypeId,
    kind_name: &'static str,
    cell: Arc<dyn Any + Send + Sync>,
}

impl ErasedPublished {
    pub(crate) fn new<K: PublishedKind>(cell: Arc<dyn Published<Value = K::Value>>) -> Self {
        Self {
            kind: TypeId::of::<K>(),
            kind_name: std::any::type_name::<K>(),
            cell: Arc::new(cell),
        }
    }

    /// The name of the kind's type.
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        self.kind_name
    }

    /// The cell, when it is of the kind `K`: its value is `K::Value` by the
    /// one way an entry is made.
    #[must_use]
    pub fn cell<K: PublishedKind>(&self) -> Option<Arc<dyn Published<Value = K::Value>>> {
        if self.kind != TypeId::of::<K>() {
            return None;
        }
        self.cell
            .downcast_ref::<Arc<dyn Published<Value = K::Value>>>()
            .cloned()
    }
}

impl std::fmt::Debug for ErasedPublished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErasedPublished")
            .field("kind", &self.kind_name)
            .finish_non_exhaustive()
    }
}
