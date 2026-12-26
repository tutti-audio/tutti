use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::Ordering;

use tutti_param::{Controls, DeclaredUnit, NamedParam};
use tutti_timeline::tutti_units::Db;

#[cfg(feature = "serde")]
mod serde_impls;

/// The values of a node's parameters by name, to save them and to set them again.
///
/// [`Session::values`](crate::Session::values) reads them, and [`values`](crate::values) sets them
/// with a patch. The names are those of the fields of the node's controls, such as `cutoff` or
/// `bands.0.level`.
///
/// It holds parameters and nothing else. The settings of a node, and data such as a clip or a
/// pattern, are the app's own.
///
/// With the `serde` feature it is a map from names to values. In a text format such as JSON, a value
/// is a number or the name of a step. Silence, negative infinity in decibels, is the text `"-inf"`,
/// because JSON has no such number.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "serde")] {
/// use tutti_session::{SavedValue, SavedValues};
///
/// let json = r#"{"cutoff":300.0,"response":"LowPass"}"#;
/// let values: SavedValues = serde_json::from_str(json).unwrap();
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
pub struct SavedValues(BTreeMap<String, SavedValue>);

/// The value of a parameter in the form it is saved in.
#[derive(Clone, Debug, PartialEq)]
pub enum SavedValue {
    /// The number of a unit, or the index of a step that has no name.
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

impl SavedValues {
    /// Creates an empty map.
    #[must_use]
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// Returns the value of the parameter called `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SavedValue> {
        self.0.get(name)
    }

    /// Sets the value of the parameter called `name`, and returns the old one.
    pub fn insert(&mut self, name: String, value: SavedValue) -> Option<SavedValue> {
        self.0.insert(name, value)
    }

    /// Removes and returns the value of the parameter called `name`.
    ///
    /// With [`insert`](Self::insert), it gives an old file the new name of a parameter.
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

    /// Returns why each value that does not fit `controls` cannot be set, for example after a
    /// parameter was renamed. A patch skips these and sets the others.
    ///
    /// # Examples
    ///
    /// ```
    /// use tutti_param::{Controls, Param};
    /// use tutti_session::{SavedValue, SavedValues};
    /// use tutti_units::Hz;
    ///
    /// #[derive(Controls)]
    /// struct ToneControls {
    ///     frequency: Param<Hz>,
    /// }
    ///
    /// let mut old = SavedValues::new();
    /// old.insert("pitch".to_owned(), SavedValue::Number(440.0));
    ///
    /// let tone = ToneControls { frequency: Param::new(Hz::new(100.0)) };
    /// let errors = old.check(&tone);
    /// assert_eq!(errors[0].to_string(), "no parameter is called `pitch`");
    /// ```
    pub fn check(&self, controls: &impl Controls) -> Vec<SetValueError> {
        let params = controls.params();
        let error = |(name, value): (&str, &SavedValue)| {
            let name = name.to_owned();
            match params.iter().find(|param| param.name() == name) {
                None => Some(SetValueError::UnknownParameter { name }),
                Some(param) if number(param, value).is_none() => {
                    let value = value.clone();
                    Some(SetValueError::InvalidValue { name, value })
                }
                Some(_) => None,
            }
        };
        self.iter().filter_map(error).collect()
    }

    /// Reads the parameters. One without a valid value, such as NaN, is left out.
    pub(crate) fn read(params: &[NamedParam]) -> Self {
        let value = |param: &NamedParam| Some((param.name().to_owned(), saved(param)?));
        Self(params.iter().filter_map(value).collect())
    }

    /// Sets `param` if its value is here and fits.
    pub(crate) fn set(&self, param: &NamedParam) {
        let value = self.get(param.name());
        if let Some(number) = value.and_then(|value| number(param, value)) {
            param.cell().store(number, Ordering::Release);
        }
    }
}

impl FromIterator<(String, SavedValue)> for SavedValues {
    fn from_iter<I: IntoIterator<Item = (String, SavedValue)>>(values: I) -> Self {
        Self(values.into_iter().collect())
    }
}

/// Why a saved value cannot be set, from [`SavedValues::check`].
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum SetValueError {
    /// No parameter has this name.
    #[error("no parameter is called `{name}`")]
    UnknownParameter {
        /// The name of the value.
        name: String,
    },
    /// The parameter cannot have this value: it is out of the range of the unit, or a step that does
    /// not exist.
    #[error("`{name}` cannot be set to {value}")]
    InvalidValue {
        /// The name of the parameter.
        name: String,
        /// The value.
        value: SavedValue,
    },
}

/// Returns the value of `param`, or `None` if it is not a valid one.
fn saved(param: &NamedParam) -> Option<SavedValue> {
    let number = param.cell().load(Ordering::Acquire);
    if !is_valid(param, number) {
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
fn number(param: &NamedParam, value: &SavedValue) -> Option<f64> {
    let names = param.unit().step_names();
    let number = match value {
        SavedValue::Number(number) => names.is_empty().then_some(*number)?,
        SavedValue::Step(step) => names.iter().position(|name| name == step)? as f64,
    };
    is_valid(param, number).then_some(number)
}

/// Returns whether `number` is a valid value of the unit, or silence in decibels.
fn is_valid(param: &NamedParam, number: f64) -> bool {
    let is_silence = number == f64::NEG_INFINITY && param.unit() == DeclaredUnit::new::<Db>();
    is_silence || param.unit().accepts(number)
}
