use std::any::{Any, TypeId};
use std::fmt;
use std::hash::Hash;
use std::marker::PhantomData;

use tutti_param::{Controls, Param, ParamValue};

use crate::patch::{ParamFinder, PortChoice, Source, Target};

/// What an app can use as its own id of a node: an enum, a number, a `uuid`.
///
/// Every type with these traits has it.
///
/// The session numbers each node from the [`Hash`] of its id, and the graph adds up the wires into
/// one input in the order of those numbers. So a patch sounds the same in every session of a
/// program, whatever was patched before. Equal ids have to hash the same; a running node keeps the
/// number it was added under. Two ids that get one number are refused, with
/// [`PatchError::SameNodeKey`](crate::PatchError::SameNodeKey).
pub trait NodeId: Clone + Ord + Hash + fmt::Debug + Send + Sync + 'static {}

impl<Id: Clone + Ord + Hash + fmt::Debug + Send + Sync + 'static> NodeId for Id {}

/// The key of a node: the app's own id, a `u32` unless it says otherwise, with the type `C` of the
/// node's controls.
///
/// Because the key knows what it names, the compiler refuses a parameter that the node does not
/// have, and a value of the wrong unit.
///
/// # Examples
///
/// An id names one node. An app with several kinds of nodes can use an enum:
///
/// ```
/// use tutti_nodes_filter::{Response, Svf, SvfControls};
/// use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
/// use tutti_session::tutti_graph::ChannelMap;
/// use tutti_session::{Key, Session, Speakers, node, wire};
/// use tutti_units::{Amplitude, Hz, Q};
///
/// #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
/// enum Part {
///     Tone(u32),
///     Filter(u32),
/// }
///
/// fn tone(track: u32) -> Key<OscillatorControls, Part> {
///     Key::new(Part::Tone(track))
/// }
///
/// fn filter(track: u32) -> Key<SvfControls, Part> {
///     Key::new(Part::Filter(track))
/// }
///
/// let (session, _offline) = Session::builder().offline()?;
/// session.patch((
///     node(tone(1), OscillatorWave::Sine, |wave| {
///         Oscillator::new(*wave, Hz::new(220.0), Amplitude::new(0.1).unwrap())
///     }),
///     node(tone(2), OscillatorWave::Sine, |wave| {
///         Oscillator::new(*wave, Hz::new(2.0), Amplitude::new(0.1).unwrap())
///     }),
///     node(filter(1), ChannelMap::MONO, |channels| {
///         Svf::new(*channels, Response::LowPass, Hz::new(1_000.0), Q::BUTTERWORTH)
///     }),
///     wire(tone(1), filter(1)),
///     wire(filter(1), Speakers),
///     // The slow tone moves the filter's cutoff.
///     wire(tone(2), filter(1).param(|filter| &filter.cutoff)),
/// ))?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// An oscillator has no cutoff:
///
/// ```compile_fail,E0609
/// use tutti_nodes_oscillator::OscillatorControls;
/// use tutti_session::Key;
///
/// const TONE: Key<OscillatorControls> = Key::new(1);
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
/// const FILTER: Key<SvfControls> = Key::new(1);
/// session.controls(FILTER).unwrap().now().cutoff.store(Db::new(3.0));
/// ```
pub struct Key<C, Id = u32> {
    id: Id,
    controls: PhantomData<fn() -> C>,
}

impl<C, Id> Key<C, Id> {
    /// Creates the key of the node with the app's id `id` and controls of the type `C`.
    ///
    /// See the [type's examples](Self#examples).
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
    /// Returns the audio input at `index`, to wire something to it.
    ///
    /// The key itself stands for input 0, if sound is wired to it. Ports that change the sound in
    /// place, and so are an input and an output, come first, then the other inputs in the order
    /// that the node documents. The inputs that move a parameter are not counted: see
    /// [`param`](Self::param).
    ///
    /// # Examples
    ///
    /// The second input of a compressor, which listens to another sound:
    ///
    /// ```
    /// use tutti_session::{Key, NoControls, wire};
    ///
    /// const DRUMS: Key<NoControls> = Key::new(1);
    /// // Here it is one without knobs. Otherwise the type of its controls comes first.
    /// const COMPRESSOR: Key<NoControls> = Key::new(2);
    ///
    /// let ducked = wire(DRUMS, COMPRESSOR.input(1));
    /// # let _: tutti_session::Patch = ducked;
    /// ```
    pub fn input(&self, index: usize) -> Target<Id> {
        let port = PortChoice::Audio(index);
        Target::input(self.id.clone(), port, TypeId::of::<C>())
    }

    /// Returns the event input at `index`, to wire the event output of another node to it.
    ///
    /// Events are MIDI messages, such as the start of a note. The key itself stands for input 0 of
    /// a wire that comes from a node without sound, such as [`notes`](crate::notes()). Ports that
    /// change events in place, and so are an input and an output, come first.
    ///
    /// # Examples
    ///
    /// Two synthesizers play the same notes, which one hands on to the other:
    ///
    /// ```
    /// use tutti_session::{Key, NoControls, wire};
    ///
    /// const ARPEGGIO: Key<NoControls> = Key::new(1);
    /// const BASS: Key<NoControls> = Key::new(2);
    ///
    /// let same_notes = wire(ARPEGGIO, BASS.event_input(0));
    /// # let _: tutti_session::Patch = same_notes;
    /// ```
    pub fn event_input(&self, index: usize) -> Target<Id> {
        let port = PortChoice::Event(index);
        Target::input(self.id.clone(), port, TypeId::of::<C>())
    }

    /// Returns the audio output at `index`, to wire it to something.
    ///
    /// The key itself stands for output 0, if it is wired to an input for sound. Ports that change
    /// the sound in place come first, as for [`input`](Self::input).
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::{Key, NoControls, Speakers, wire};
    ///
    /// const SPLIT: Key<NoControls> = Key::new(1);
    ///
    /// let second = wire(SPLIT.output(1), Speakers);
    /// # let _: tutti_session::Patch = second;
    /// ```
    pub fn output(&self, index: usize) -> Source<Id> {
        let port = PortChoice::Audio(index);
        Source::new(self.id.clone(), port, TypeId::of::<C>())
    }

    /// Returns the event output at `index`, to wire it to the event input of another node.
    ///
    /// The key itself stands for output 0, unless the node has an output for sound.
    /// Ports that change events in place come first, as for [`event_input`](Self::event_input).
    pub fn event_output(&self, index: usize) -> Source<Id> {
        let port = PortChoice::Event(index);
        Source::new(self.id.clone(), port, TypeId::of::<C>())
    }

    /// Returns the input that moves a parameter, to wire something to it.
    ///
    /// The sound on the wire is added to the parameter's value, in the way that the node documents.
    /// A patch with a parameter that has no input is refused, with
    /// [`PatchError::NotModulated`](crate::PatchError::NotModulated).
    ///
    /// # Examples
    ///
    /// A slow wave that moves the pitch of a tone:
    ///
    /// ```
    /// use tutti_nodes_oscillator::OscillatorControls;
    /// use tutti_session::{Key, wire};
    ///
    /// const VIBRATO: Key<OscillatorControls> = Key::new(1);
    /// const TONE: Key<OscillatorControls> = Key::new(2);
    ///
    /// let vibrato = wire(VIBRATO, TONE.param(|tone| &tone.frequency));
    /// # let _: tutti_session::Patch = vibrato;
    /// ```
    pub fn param<V: ParamValue>(
        &self,
        param: impl Fn(&C) -> &Param<V> + Send + 'static,
    ) -> Target<Id>
    where
        C: Controls,
    {
        Target::param(self.id.clone(), ParamFinder::new(param))
    }
}

impl<C, Id: Clone> Clone for Key<C, Id> {
    fn clone(&self) -> Self {
        Self::new(self.id.clone())
    }
}

impl<C, Id: Copy> Copy for Key<C, Id> {}

impl<C, Id: fmt::Debug> fmt::Debug for Key<C, Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Key").field(&self.id).finish()
    }
}
