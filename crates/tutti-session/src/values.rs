use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::Ordering;

use tutti_param::{DeclaredUnit, NamedParam};
use tutti_timeline::tutti_units::Db;

#[cfg(feature = "serde")]
mod serde_impls;

/// The values of the parameters of all nodes, to save them and to set them again.
///
/// [`Session::values`](crate::Session::values) reads them. As a part of a patch they are set
/// together with it, to open a project or to undo: a new node has them from its first sound on.
/// A parameter that runs already is set once the patch is accepted and its new graph is sent, so
/// that a refused patch moves nothing, and not if it has been set meanwhile: what the user turns
/// while a patch runs stays. [`Session::patch`](crate::Session::patch) says when they are heard,
/// and the one case in which that does not hold.
///
/// Leave them out of a patch that should not move what the user has set in the meantime. A
/// parameter without a saved value is not changed, and a value without a node or parameter that it
/// fits is skipped and [reported](crate::Patched::skipped). If a patch has several values for a
/// parameter, the last one counts.
///
/// It holds parameters and nothing else. The settings of a node, and data such as a sound or a
/// pattern, are the app's own. How to save a clip is in the docs of [`clip`](crate::clip()) and
/// [`midi_clip`](crate::midi_clip()).
///
/// With the `serde` feature, a file has a list of nodes, each with a map from names to values. Then
/// the ids have to be `Serialize` and `Deserialize`, and have to mean the same in the next version
/// of the app. If a file has a node twice, the last one counts.
///
/// # Examples
///
/// ```
/// use tutti_nodes_oscillator::{Oscillator, OscillatorControls, OscillatorWave};
/// use tutti_session::{IntoPatch, Key, Session, Speakers, Values, node, wire};
/// use tutti_units::{Amplitude, Hz};
///
/// #[derive(Clone)]
/// struct Song {
///     wave: OscillatorWave,
///     values: Values<u32>,
/// }
///
/// const TONE: Key<OscillatorControls, u32> = Key::new(1);
///
/// fn sound(song: &Song) -> impl IntoPatch<u32> {
///     let tone = node(TONE, song.wave, |wave| {
///         Oscillator::new(*wave, Hz::new(440.0), Amplitude::new(0.5).unwrap())
///     });
///     (tone, song.values.clone())
/// }
///
/// let mut song = Song { wave: OscillatorWave::Sine, values: Values::new() };
/// let (session, _offline) = Session::builder().offline()?;
/// session.patch(sound(&song))?;
/// session.controls(TONE)?.now().frequency.store(Hz::new(220.0));
///
/// // Save, and open again.
/// song.values = session.values();
/// let (opened, _offline) = Session::builder().offline()?;
/// let patched = opened.patch(sound(&song))?;
/// for error in patched.skipped {
///     eprintln!("not opened: {error}");
/// }
/// assert_eq!(opened.controls(TONE)?.now().frequency.load(), Hz::new(220.0));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Values<Id = u32>(BTreeMap<Id, NodeValues>);

impl<Id> Values<Id> {
    /// Creates an empty map.
    #[must_use]
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// Returns the ids and values of the nodes, sorted by id.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&Id, &NodeValues)> {
        self.0.iter()
    }

    /// Returns the number of nodes with values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns whether there are no values.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<Id: Ord> Values<Id> {
    /// Returns the values of the node `id`.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::{NodeValues, SavedValue, Values};
    ///
    /// let mut tone = NodeValues::new();
    /// tone.insert("frequency", SavedValue::Number(440.0));
    /// let mut values = Values::new();
    /// values.insert(1, tone.clone());
    ///
    /// assert_eq!(values.get(&1), Some(&tone));
    /// assert_eq!(values.get(&2), None);
    /// ```
    #[must_use]
    pub fn get(&self, id: &Id) -> Option<&NodeValues> {
        self.0.get(id)
    }

    /// Returns the values of the node `id`, to change them.
    ///
    /// # Examples
    ///
    /// A parameter called `pitch` in an old file is called `frequency` now:
    ///
    /// ```
    /// use tutti_session::{NodeValues, SavedValue, Values};
    ///
    /// # let mut old = NodeValues::new();
    /// # old.insert("pitch", SavedValue::Number(440.0));
    /// # let mut values = Values::from_iter([(1, old)]);
    /// if let Some(tone) = values.get_mut(&1)
    ///     && let Some(pitch) = tone.remove("pitch")
    /// {
    ///     tone.insert("frequency", pitch);
    /// }
    /// # let number = SavedValue::Number(440.0);
    /// assert_eq!(values.get(&1).unwrap().get("frequency"), Some(&number));
    /// ```
    pub fn get_mut(&mut self, id: &Id) -> Option<&mut NodeValues> {
        self.0.get_mut(id)
    }

    /// Sets the values of the node `id`, and returns the old ones.
    ///
    /// Use it to set the knobs of one node to a preset, or of a copy to those of the original.
    ///
    /// # Examples
    ///
    /// A copy of a node starts with the values of the original:
    ///
    /// ```
    /// use tutti_session::{NodeValues, SavedValue, Values};
    ///
    /// # let mut tone = NodeValues::new();
    /// # tone.insert("frequency", SavedValue::Number(440.0));
    /// # let mut values = Values::from_iter([(1, tone)]);
    /// let original = values.get(&1).unwrap().clone();
    /// values.insert(2, original);
    /// assert_eq!(values.get(&2), values.get(&1));
    /// ```
    pub fn insert(&mut self, id: Id, values: NodeValues) -> Option<NodeValues> {
        self.0.insert(id, values)
    }

    /// Removes and returns the values of the node `id`.
    ///
    /// # Examples
    ///
    /// Without its values, a node in the patch keeps what the user has set:
    ///
    /// ```
    /// use tutti_session::{NodeValues, Values};
    ///
    /// let mut values = Values::from_iter([(1, NodeValues::new())]);
    /// assert!(values.remove(&1).is_some());
    /// assert!(values.remove(&1).is_none());
    /// ```
    pub fn remove(&mut self, id: &Id) -> Option<NodeValues> {
        self.0.remove(id)
    }
}

impl<Id> Default for Values<Id> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Id: Ord> FromIterator<(Id, NodeValues)> for Values<Id> {
    fn from_iter<I: IntoIterator<Item = (Id, NodeValues)>>(values: I) -> Self {
        Self(values.into_iter().collect())
    }
}

/// The values of one node's parameters by name.
///
/// The names are those of the fields of the node's controls, such as `cutoff` or `bands.0.level`.
///
/// With the `serde` feature it is a map from names to values. In a text format such as JSON, a
/// value is a number or the name of a step. Silence, negative infinity in decibels, is the text
/// `"-inf"`, because JSON has no such number.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "serde")] {
/// use tutti_session::{NodeValues, SavedValue};
///
/// let json = r#"{"cutoff":300.0,"response":"LowPass"}"#;
/// let values: NodeValues = serde_json::from_str(json).unwrap();
/// assert_eq!(values.get("cutoff"), Some(&SavedValue::Number(300.0)));
/// assert_eq!(serde_json::to_string(&values).unwrap(), json);
/// # }
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct NodeValues(BTreeMap<String, SavedValue>);

/// The value of a parameter in the form it is saved in.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum SavedValue {
    /// The number of a unit, or the index of a step that has no name. A `bool` is
    /// saved as 0 or 1.
    Number(f64),
    /// The name of a step, such as `LowPass`. So a file keeps its meaning if the steps of an enum
    /// change their order.
    Step(String),
}

impl fmt::Display for SavedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(number) => write!(f, "{number}"),
            Self::Step(name) => write!(f, "\"{name}\""),
        }
    }
}

impl NodeValues {
    /// Creates an empty map.
    #[must_use]
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// Returns the value of the parameter called `name`.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::{NodeValues, SavedValue};
    ///
    /// let mut filter = NodeValues::new();
    /// filter.insert("cutoff", SavedValue::Number(300.0));
    /// assert_eq!(filter.get("cutoff"), Some(&SavedValue::Number(300.0)));
    /// assert_eq!(filter.get("frequency"), None);
    /// ```
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SavedValue> {
        self.0.get(name)
    }

    /// Sets the value of the parameter called `name`, and returns the old one.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_session::{NodeValues, SavedValue};
    ///
    /// let mut filter = NodeValues::new();
    /// assert_eq!(filter.insert("cutoff", SavedValue::Number(300.0)), None);
    ///
    /// let old = filter.insert("cutoff", SavedValue::Number(500.0));
    /// assert_eq!(old, Some(SavedValue::Number(300.0)));
    /// ```
    pub fn insert(&mut self, name: impl Into<String>, value: SavedValue) -> Option<SavedValue> {
        self.0.insert(name.into(), value)
    }

    /// Removes and returns the value of the parameter called `name`.
    ///
    /// With [`insert`](Self::insert), it gives an old file the new name of a parameter:
    /// [`Values::get_mut`] has an example.
    pub fn remove(&mut self, name: &str) -> Option<SavedValue> {
        self.0.remove(name)
    }

    /// Returns the names and values, sorted by name.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &SavedValue)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }

    /// Returns the number of values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns whether there are no values.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds to `errors` why each value that does not fit the parameters of the node `id` cannot be
    /// set.
    pub(crate) fn check_values<Id: Clone + fmt::Debug>(
        &self,
        id: &Id,
        params: &[(NamedParam, f64)],
        errors: &mut Vec<SetValueError<Id>>,
    ) {
        for (name, value) in self.iter() {
            let has_name = |(param, _): &&(NamedParam, f64)| param.name() == name;
            match params.iter().find(has_name) {
                Some((param, _)) if to_number(param, value).is_some() => {}
                Some(_) => errors.push(SetValueError::InvalidValue {
                    id: id.clone(),
                    name: name.to_owned(),
                    value: value.clone(),
                }),
                None => errors.push(SetValueError::UnknownParameter {
                    id: id.clone(),
                    name: name.to_owned(),
                }),
            }
        }
    }

    /// Reads the parameters. One without a valid value, such as NaN, is left out.
    pub(crate) fn from_params(params: &[NamedParam]) -> Self {
        let to_saved =
            |param: &NamedParam| Some((param.name().to_owned(), read_saved_value(param)?));
        Self(params.iter().filter_map(to_saved).collect())
    }

    /// Returns the number to store in `param`, if its value is here and fits.
    pub(crate) fn find_number(&self, param: &NamedParam) -> Option<f64> {
        let value = self.get(param.name())?;
        to_number(param, value)
    }

    /// Sets `param` if its value is here and fits.
    pub(crate) fn apply_to(&self, param: &NamedParam) {
        if let Some(number) = self.find_number(param) {
            param.cell().store(number, Ordering::Release);
        }
    }
}

impl FromIterator<(String, SavedValue)> for NodeValues {
    fn from_iter<I: IntoIterator<Item = (String, SavedValue)>>(values: I) -> Self {
        Self(values.into_iter().collect())
    }
}

/// Why a saved value cannot be set, from [`Patched::skipped`](crate::Patched::skipped).
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum SetValueError<Id: fmt::Debug> {
    /// The patch has no such node.
    #[error("the patch has no node {0:?}")]
    UnknownNode(Id),
    /// The node has no parameter with this name.
    #[error("{id:?} has no parameter called `{name}`")]
    UnknownParameter {
        /// The node.
        id: Id,
        /// The name of the value.
        name: String,
    },
    /// The parameter cannot have this value: it is out of the range of the unit, or a step that
    /// does not exist.
    #[error("`{name}` of {id:?} cannot be set to {value}")]
    InvalidValue {
        /// The node.
        id: Id,
        /// The name of the parameter.
        name: String,
        /// The value.
        value: SavedValue,
    },
}

/// Returns the value of `param`, or `None` if it is not a valid one.
fn read_saved_value(param: &NamedParam) -> Option<SavedValue> {
    let number = param.cell().load(Ordering::Acquire);
    if !is_accepted(param, number) {
        return None;
    }
    // A step is a whole number below the number of names.
    let step = param.unit().step_names().get(number as usize);
    Some(match step {
        Some(name) => SavedValue::Step((*name).to_owned()),
        None => SavedValue::Number(number),
    })
}

/// Returns the number that `value` is for `param`, or `None` if it does not fit. A step that has a
/// name is only known by it, since its index can change between versions.
fn to_number(param: &NamedParam, value: &SavedValue) -> Option<f64> {
    let names = param.unit().step_names();
    let number = match value {
        SavedValue::Number(number) => names.is_empty().then_some(*number)?,
        SavedValue::Step(step) => names.iter().position(|name| name == step)? as f64,
    };
    is_accepted(param, number).then_some(number)
}

/// Returns whether `number` is a valid value of the unit, or silence in decibels.
fn is_accepted(param: &NamedParam, number: f64) -> bool {
    let is_silence = number == f64::NEG_INFINITY && param.unit() == DeclaredUnit::new::<Db>();
    is_silence || param.unit().accepts(number)
}
