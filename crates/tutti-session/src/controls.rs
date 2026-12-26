//! The controls of the nodes, and the handles to them that an app keeps.

use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, OnceLock, Weak};

use tutti_param::{Controls, NamedParam};

use crate::key::NodeId;

/// The controls of the node at a [`Key`](crate::Key): its parameters, to read and to set, and what it
/// reports.
///
/// It is used like a reference to the controls. An app can keep it, for example in a knob: when a patch
/// builds the node again, or puts one back that an earlier patch left out, it has the controls of the
/// new node. While there is no node, it has those of the last one, and setting them does nothing.
///
/// A [`Param`](tutti_param::Param) that is cloned out of it belongs to the node that runs then. So keep
/// this, and not the parameter. It does not keep the session alive.
///
/// If another thread sets a parameter at the moment that a patch replaces the node, the new node can
/// miss the value.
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
/// tone.frequency.store(Hz::new(220.0));
/// assert_eq!(session.controls(TONE)?.frequency.load(), Hz::new(220.0));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct NodeControls<C>(Arc<Link<C>>);

impl<C> Deref for NodeControls<C> {
    type Target = C;

    fn deref(&self) -> &C {
        &Link::last(&self.0).controls
    }
}

impl<C> Clone for NodeControls<C> {
    fn clone(&self) -> Self {
        Self(Arc::clone(Link::last(&self.0)))
    }
}

impl<C: fmt::Debug> fmt::Debug for NodeControls<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NodeControls").field(&**self).finish()
    }
}

/// The controls of one node, and those of the node that took its place, if there is one.
pub(crate) struct Link<C> {
    controls: C,
    next: OnceLock<Arc<Self>>,
}

impl<C> Link<C> {
    pub(crate) const fn new(controls: C) -> Self {
        Self {
            controls,
            next: OnceLock::new(),
        }
    }

    fn last(mut link: &Arc<Self>) -> &Arc<Self> {
        while let Some(next) = link.next.get() {
            link = next;
        }
        link
    }
}

impl<C> Drop for Link<C> {
    /// Drops the links one after another. Each dropping the next could overflow the stack.
    fn drop(&mut self) {
        let mut next = self.next.take();
        while let Some(link) = next {
            next = Arc::into_inner(link).and_then(|mut link| link.next.take());
        }
    }
}

/// A [`Link`] with controls of any type.
pub(crate) trait AnyControls: Any + Send + Sync {
    fn list(&self) -> Vec<NamedParam>;

    fn get(&self) -> &dyn Any;

    /// Makes the handles to these controls go on to `next`, which has the same type.
    fn set_next(&self, next: Arc<dyn AnyControls>);
}

impl<C: Controls + Any + Send + Sync> AnyControls for Link<C> {
    fn list(&self) -> Vec<NamedParam> {
        self.controls.params()
    }

    fn get(&self) -> &dyn Any {
        &self.controls
    }

    fn set_next(&self, next: Arc<dyn AnyControls>) {
        let next: Arc<dyn Any + Send + Sync> = next;
        let next = next.downcast().expect("controls of the same type");
        let set = self.next.set(next);
        assert!(set.is_ok(), "only the last link gets a next one");
    }
}

/// The controls of each node of the last patch.
pub(crate) struct ControlsMap<Id> {
    current: BTreeMap<Id, Arc<dyn AnyControls>>,
    /// The last controls of each type that an id had, as long as the app keeps a handle to them.
    last: BTreeMap<(Id, TypeId), Weak<dyn AnyControls>>,
}

impl<Id> ControlsMap<Id> {
    pub(crate) const fn new() -> Self {
        Self {
            current: BTreeMap::new(),
            last: BTreeMap::new(),
        }
    }
}

impl<Id: NodeId> ControlsMap<Id> {
    pub(crate) fn current(&self) -> &BTreeMap<Id, Arc<dyn AnyControls>> {
        &self.current
    }

    pub(crate) fn get<C: Any + Send + Sync>(&self, id: &Id) -> Option<NodeControls<C>> {
        let link: Arc<dyn Any + Send + Sync> = Arc::clone(self.current.get(id)?) as _;
        link.downcast().ok().map(NodeControls)
    }

    /// Takes out the controls of the nodes `removed`, and puts in `added`. The handles to the last ones
    /// with the same key go on to them.
    ///
    /// Returns what the caller has to drop when nothing is locked, because it can run code of the app.
    #[must_use]
    pub(crate) fn replace<'a>(
        &mut self,
        removed: impl Iterator<Item = &'a Id>,
        added: Vec<(Id, Arc<dyn AnyControls>)>,
    ) -> Vec<Arc<dyn AnyControls>> {
        let mut old: Vec<_> = removed.filter_map(|id| self.current.remove(id)).collect();
        for (id, controls) in added {
            let key = (id.clone(), controls.get().type_id());
            let last = self.last.insert(key, Arc::downgrade(&controls));
            if let Some(last) = last.and_then(|last| last.upgrade()) {
                last.set_next(Arc::clone(&controls));
                old.push(last);
            }
            self.current.insert(id, controls);
        }
        self.last.retain(|_, last| last.strong_count() > 0);
        old
    }
}
