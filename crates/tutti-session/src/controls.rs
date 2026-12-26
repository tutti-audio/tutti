//! The controls of the nodes, and the handles to them that an app keeps.

use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tutti_param::{Controls, NamedParam};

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
pub struct NodeControls<C>(Arc<Slot<C>>);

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
            controls: Arc::clone(&self.0.lock()),
            handle: PhantomData,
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
    handle: PhantomData<&'a NodeControls<C>>,
}

impl<C> Deref for CurrentControls<'_, C> {
    type Target = C;

    fn deref(&self) -> &C {
        &self.controls
    }
}

/// Controls of any type.
pub(crate) trait AnyControls: Any + Send + Sync {
    fn list(&self) -> Vec<NamedParam>;
}

impl<C: Controls + Any + Send + Sync> AnyControls for C {
    fn list(&self) -> Vec<NamedParam> {
        self.params()
    }
}

/// Where the handles with one key find the controls.
struct Slot<C>(Mutex<Arc<C>>);

impl<C> Slot<C> {
    fn lock(&self) -> MutexGuard<'_, Arc<C>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

type Shared = Arc<dyn Any + Send + Sync>;

/// A [`Slot`] for controls of any type.
trait AnySlot: Any + Send + Sync {
    /// Puts in `controls`, which have the type of the slot, and returns the old ones.
    fn replace(&self, controls: Shared) -> Shared;
}

impl<C: Any + Send + Sync> AnySlot for Slot<C> {
    fn replace(&self, controls: Shared) -> Shared {
        let controls = controls.downcast().expect("controls of the same type");
        let old: Arc<C> = std::mem::replace(&mut *self.lock(), controls);
        old
    }
}

/// The controls of each node of the last patch.
pub(crate) struct ControlsMap<Id> {
    current: BTreeMap<Id, Arc<dyn AnyControls>>,
    /// The slot of each key that the app has a handle for.
    slots: BTreeMap<(Id, TypeId), Weak<dyn AnySlot>>,
}

impl<Id> ControlsMap<Id> {
    pub(crate) const fn new() -> Self {
        Self {
            current: BTreeMap::new(),
            slots: BTreeMap::new(),
        }
    }
}

impl<Id: NodeId> ControlsMap<Id> {
    pub(crate) const fn current(&self) -> &BTreeMap<Id, Arc<dyn AnyControls>> {
        &self.current
    }

    pub(crate) fn handle<C: Any + Send + Sync>(&mut self, id: &Id) -> Option<NodeControls<C>> {
        let controls: Shared = Arc::clone(self.current.get(id)?) as _;
        let controls = controls.downcast().ok()?;
        let key = (id.clone(), TypeId::of::<C>());
        let slot: Option<Shared> = self
            .slots
            .get(&key)
            .and_then(Weak::upgrade)
            .map(|slot| slot as _);
        let slot = slot.map(|slot| slot.downcast().expect("a slot of the same type"));
        Some(NodeControls(slot.unwrap_or_else(|| {
            let slot = Arc::new(Slot(Mutex::new(controls)));
            let weak: Weak<Slot<C>> = Arc::downgrade(&slot);
            self.slots.insert(key, weak);
            slot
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
        added: Vec<(Id, Arc<dyn AnyControls>)>,
    ) -> Vec<Shared> {
        let mut old: Vec<Shared> = Vec::new();
        for id in removed {
            // The caller has the node, and with it the same controls.
            self.current.remove(id);
        }
        for (id, controls) in added {
            let key = (id.clone(), (*controls).type_id());
            if let Some(slot) = self.slots.get(&key).and_then(Weak::upgrade) {
                old.push(slot.replace(Arc::clone(&controls) as _));
                // The app can have dropped its last handle by now.
                old.push(slot);
            }
            self.current.insert(id, controls);
        }
        self.slots.retain(|_, slot| slot.strong_count() > 0);
        old
    }
}
