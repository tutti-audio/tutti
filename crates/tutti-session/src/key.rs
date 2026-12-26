use std::any::{Any, TypeId, type_name};
use std::fmt;
use std::marker::PhantomData;

use tutti_param::{Controls, Param, ParamValue};

use crate::patch::{ParamOf, Source, Target};

/// What an app can use as its own id of a node: a number, a `uuid`, an enum.
///
/// Every type with these traits has it.
pub trait NodeId: Clone + Ord + fmt::Debug + Send + Sync + 'static {}

impl<Id: Clone + Ord + fmt::Debug + Send + Sync + 'static> NodeId for Id {}

/// The key of a node: the app's own id, with the type `C` of the node's controls.
///
/// Because the key knows what it names, the compiler refuses a parameter that the node does not
/// have, and a value of the wrong unit.
///
/// Two keys with the same id and different controls name two nodes. So all nodes of a track can use
/// the id of the track.
///
/// # Examples
///
/// ```
/// use tutti_nodes_filter::SvfControls;
/// use tutti_nodes_oscillator::OscillatorControls;
/// use tutti_session::{Key, wire};
///
/// const TONE: Key<OscillatorControls, u32> = Key::new(1);
/// const FILTER: Key<SvfControls, u32> = Key::new(1);
///
/// let through = wire(TONE, FILTER);
/// let modulated = wire(TONE, FILTER.param(|filter| &filter.cutoff));
/// ```
///
/// An oscillator has no cutoff:
///
/// ```compile_fail,E0609
/// use tutti_nodes_oscillator::OscillatorControls;
/// use tutti_session::Key;
///
/// const TONE: Key<OscillatorControls, u32> = Key::new(1);
/// let cutoff = TONE.param(|tone| &tone.cutoff);
/// ```
///
/// A cutoff is not in decibels:
///
/// ```compile_fail,E0308
/// # let (session, _offline) = tutti_session::Session::builder().offline::<u32>().unwrap();
/// use tutti_nodes_filter::SvfControls;
/// use tutti_session::Key;
/// use tutti_units::Db;
///
/// const FILTER: Key<SvfControls, u32> = Key::new(1);
/// session.controls(FILTER).unwrap().cutoff.store(Db::new(3.0));
/// ```
pub struct Key<C, Id> {
    id: Id,
    controls: PhantomData<fn() -> C>,
}

impl<C, Id> Key<C, Id> {
    /// Creates the key of the node with the app's id `id` and controls of the type `C`.
    pub const fn new(id: Id) -> Self {
        Self {
            id,
            controls: PhantomData,
        }
    }

    /// Returns the app's id.
    pub const fn id(&self) -> &Id {
        &self.id
    }
}

impl<C: Any, Id: NodeId> Key<C, Id> {
    /// Returns the key without the type of the controls, for code that works with any node.
    pub fn any(&self) -> AnyKey<Id> {
        AnyKey {
            controls: TypeId::of::<C>(),
            name: type_name::<C>(),
            id: self.id.clone(),
        }
    }

    /// Returns the audio input at `index`, to wire something to it.
    ///
    /// The key itself stands for input 0. Ports that change the sound in place, and so are an input
    /// and an output, come first, then the other inputs in the order that the node documents. The
    /// inputs that move a parameter are not counted: see [`param`](Self::param).
    pub fn input(&self, index: usize) -> Target<Id> {
        Target::input(self.any(), index)
    }

    /// Returns the audio output at `index`, to wire it to something.
    ///
    /// The key itself stands for output 0. Ports that change the sound in place come first, as for
    /// [`input`](Self::input).
    pub fn output(&self, index: usize) -> Source<Id> {
        Source::new(self.any(), index)
    }

    /// Returns the input that moves a parameter, to wire something to it.
    ///
    /// The sound on the wire is added to the parameter's value, in the way that the node documents.
    pub fn param<V: ParamValue>(
        &self,
        param: impl Fn(&C) -> &Param<V> + Send + 'static,
    ) -> Target<Id>
    where
        C: Controls,
    {
        Target::param(self.any(), ParamOf::new(param))
    }
}

impl<C: Any, Id: NodeId> From<Key<C, Id>> for AnyKey<Id> {
    fn from(key: Key<C, Id>) -> Self {
        key.any()
    }
}

impl<C, Id: Clone> Clone for Key<C, Id> {
    fn clone(&self) -> Self {
        Self::new(self.id.clone())
    }
}

impl<C, Id: Copy> Copy for Key<C, Id> {}

impl<C: Any, Id: NodeId> fmt::Debug for Key<C, Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.any().fmt(f)
    }
}

/// The key of a node of any kind, made by [`Key::any`].
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AnyKey<Id> {
    controls: TypeId,
    /// The name of the type, for messages.
    name: &'static str,
    id: Id,
}

impl<Id> AnyKey<Id> {
    /// Returns the app's id.
    pub const fn id(&self) -> &Id {
        &self.id
    }
}

/// Prints the type of the controls and the id, such as `SvfControls 7`.
impl<Id: fmt::Debug> fmt::Debug for AnyKey<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.name.split('<').next().unwrap_or(self.name);
        let name = path.rsplit("::").next().unwrap_or(path);
        write!(f, "{name} {:?}", self.id)
    }
}
