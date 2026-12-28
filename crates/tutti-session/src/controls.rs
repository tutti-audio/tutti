//! The controls of the nodes, and the handles to them that an app keeps.

use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::{Arc, Weak};

use tutti_param::{Controls, NamedParam};
use tutti_rt_lock::Mutex;

use crate::key::NodeId;

/// A handle to the controls of the node at a [`Key`](crate::Key): its parameters, to read and to
/// set, and what it reports.
///
/// An app can keep it, for example in a knob. It follows the key: when a patch builds the node
/// again, or puts one back that an earlier patch left out, [`now`](Self::now) returns the controls
/// of the new node. While there is no node, it returns those of the last one, and setting them does
/// nothing.
///
/// It does not keep the session alive.
///
/// # Examples
///
/// ```
/// use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
/// use tutti_session::{Key, Session, Speakers, node, wire};
/// use tutti_units::{Amplitude, Hz};
///
/// const TONE: Key<OscillatorControls> = Key::new(1);
///
/// fn song(wave: OscillatorWave) -> impl tutti_session::IntoPatch<u32> {
///     let tone = node(TONE, wave, |wave| {
///         Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.1).unwrap())
///     });
///     (tone, wire(TONE, Speakers))
/// }
///
/// # let (session, _offline) = Session::builder().offline()?;
/// session.patch(song(OscillatorWave::Sine))?;
/// let tone = session.controls(TONE)?;
///
/// session.patch(song(OscillatorWave::Saw))?;
/// tone.now().frequency.store(Hz::new(220.0));
/// assert_eq!(session.controls(TONE)?.now().frequency.load(), Hz::new(220.0));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct NodeControls<C>(Arc<ControlsCell<C>>);

impl<C> NodeControls<C> {
    /// Returns the controls of the node that runs now.
    ///
    /// Use them at once, and call this again the next time. They, and a
    /// [`Param`](tutti_param::Param) that is cloned out of them, belong to this node, and do
    /// nothing once a patch replaces it. If another thread makes such a patch at the same moment,
    /// the new node can miss a value.
    #[must_use]
    pub fn now(&self) -> CurrentControls<'_, C> {
        CurrentControls {
            controls: Arc::clone(&self.0.0.lock()),
            borrowed: PhantomData,
        }
    }
}

impl<C> Clone for NodeControls<C> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<C: fmt::Debug> fmt::Debug for NodeControls<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NodeControls").field(&*self.now()).finish()
    }
}

/// The controls of the node that runs now, from [`NodeControls::now`]. It is used like a reference.
#[derive(Debug)]
pub struct CurrentControls<'a, C> {
    controls: Arc<C>,
    /// It could do without, but then an app could keep it by mistake.
    borrowed: PhantomData<&'a NodeControls<C>>,
}

impl<C> Deref for CurrentControls<'_, C> {
    type Target = C;

    fn deref(&self) -> &C {
        &self.controls
    }
}

/// The controls of a node, of any type, with their parameters.
#[derive(Clone)]
pub(crate) struct AnyControls {
    value: AnyArc,
    named_params: fn(&(dyn Any + Send + Sync)) -> Vec<NamedParam>,
}

impl AnyControls {
    pub(crate) fn new<C: Controls + Any + Send + Sync>(controls: C) -> Self {
        Self {
            value: Arc::new(controls),
            named_params: |value| {
                let controls = value.downcast_ref::<C>();
                controls.expect("the type they were made with").params()
            },
        }
    }

    /// Wraps controls that have no parameters, such as those of a lower crate that does not list
    /// any.
    pub(crate) fn without_params<C: Any + Send + Sync>(controls: C) -> Self {
        Self {
            value: Arc::new(controls),
            named_params: |_| Vec::new(),
        }
    }

    pub(crate) fn value(&self) -> &(dyn Any + Send + Sync) {
        &*self.value
    }

    pub(crate) fn named_params(&self) -> Vec<NamedParam> {
        (self.named_params)(self.value())
    }
}

/// Where the handles with one key find the controls.
struct ControlsCell<C>(Mutex<Arc<C>>);

type AnyArc = Arc<dyn Any + Send + Sync>;

/// A [`ControlsCell`] for controls of any type.
trait AnyControlsCell: Any + Send + Sync {
    /// Puts in `controls`, which have the type of the cell, and returns the old ones.
    fn replace(&self, controls: AnyArc) -> AnyArc;
}

impl<C: Any + Send + Sync> AnyControlsCell for ControlsCell<C> {
    fn replace(&self, controls: AnyArc) -> AnyArc {
        let controls = controls.downcast().expect("controls of the same type");
        let old_controls: Arc<C> = std::mem::replace(&mut *self.0.lock(), controls);
        old_controls
    }
}

/// The controls of each node of the last patch.
pub(crate) struct ControlsMap<Id> {
    current_controls: BTreeMap<Id, AnyControls>,
    /// The cell of each key that the app has a handle for.
    cells: BTreeMap<(Id, TypeId), Weak<dyn AnyControlsCell>>,
}

impl<Id> ControlsMap<Id> {
    pub(crate) const fn new() -> Self {
        Self {
            current_controls: BTreeMap::new(),
            cells: BTreeMap::new(),
        }
    }
}

impl<Id: NodeId> ControlsMap<Id> {
    pub(crate) const fn current_controls(&self) -> &BTreeMap<Id, AnyControls> {
        &self.current_controls
    }

    pub(crate) fn find_controls<C: Any + Send + Sync>(
        &mut self,
        id: &Id,
    ) -> Option<NodeControls<C>> {
        let controls = Arc::clone(&self.current_controls.get(id)?.value);
        let controls = controls.downcast().ok()?;
        let key = (id.clone(), TypeId::of::<C>());
        let cell: Option<AnyArc> = self
            .cells
            .get(&key)
            .and_then(Weak::upgrade)
            .map(|cell| cell as _);
        let cell = cell.map(|cell| cell.downcast().expect("a cell of the same type"));
        Some(NodeControls(cell.unwrap_or_else(|| {
            let cell = Arc::new(ControlsCell(Mutex::new(controls)));
            let weak: Weak<ControlsCell<C>> = Arc::downgrade(&cell);
            self.cells.insert(key, weak);
            cell
        })))
    }

    /// Takes out the controls of the nodes `removed`, and puts in `added`, which the handles with
    /// their keys return from now on.
    ///
    /// Returns what the caller has to drop when nothing is locked, because it can run code of the
    /// app.
    #[must_use]
    pub(crate) fn replace<'a>(
        &mut self,
        removed: impl Iterator<Item = &'a Id>,
        added: Vec<(Id, AnyControls)>,
    ) -> Vec<AnyArc> {
        let mut to_drop: Vec<AnyArc> = Vec::new();
        for id in removed {
            // The caller has the node, and with it the same controls.
            self.current_controls.remove(id);
        }
        for (id, controls) in added {
            let key = (id.clone(), controls.value().type_id());
            if let Some(cell) = self.cells.get(&key).and_then(Weak::upgrade) {
                to_drop.push(cell.replace(Arc::clone(&controls.value)));
                // The app can have dropped its last handle by now.
                to_drop.push(cell);
            }
            self.current_controls.insert(id, controls);
        }
        self.cells.retain(|_, cell| cell.strong_count() > 0);
        to_drop
    }
}
