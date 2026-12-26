//! All values are a list, because an id is often no text, and a map in JSON has only text for keys.
//! A single value is a number or a text in a format for people, and an enum in a binary one, which
//! cannot tell the two apart when it reads.

use std::fmt;

use serde::de::{Error as _, MapAccess, Visitor};
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{NodeValues, SavedValue, Values};

/// Negative infinity, which JSON has no number for.
const SILENCE: &str = "-inf";
const INVALID_NUMBER: &str = "a saved number is neither NaN nor positive infinity";

fn is_valid_number(number: f64) -> bool {
    number < f64::INFINITY
}

#[derive(Serialize)]
struct Entry<'a, Id> {
    node: &'a Id,
    values: &'a NodeValues,
}

impl<Id: Serialize> Serialize for Values<Id> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let entries = self.iter().map(|(node, values)| Entry { node, values });
        serializer.collect_seq(entries)
    }
}

#[derive(Deserialize)]
#[serde(rename = "Entry")]
struct OwnedEntry<Id> {
    node: Id,
    values: NodeValues,
}

impl<'de, Id: Deserialize<'de> + Ord> Deserialize<'de> for Values<Id> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let entries = Vec::<OwnedEntry<Id>>::deserialize(deserializer)?.into_iter();
        Ok(entries.map(|entry| (entry.node, entry.values)).collect())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename = "SavedValue")]
enum BinaryValue {
    Number(f64),
    Step(String),
}

impl Serialize for SavedValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if matches!(self, Self::Number(number) if !is_valid_number(*number)) {
            return Err(S::Error::custom(INVALID_NUMBER));
        }
        if !serializer.is_human_readable() {
            let binary = match self {
                Self::Number(number) => BinaryValue::Number(*number),
                Self::Step(name) => BinaryValue::Step(name.clone()),
            };
            return binary.serialize(serializer);
        }
        match self {
            Self::Number(f64::NEG_INFINITY) => serializer.serialize_str(SILENCE),
            Self::Number(number) => serializer.serialize_f64(*number),
            Self::Step(name) => serializer.serialize_str(name),
        }
    }
}

impl<'de> Deserialize<'de> for SavedValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = if deserializer.is_human_readable() {
            deserializer.deserialize_any(SavedValueVisitor)?
        } else {
            match BinaryValue::deserialize(deserializer)? {
                BinaryValue::Number(number) => Self::Number(number),
                BinaryValue::Step(name) => Self::Step(name),
            }
        };
        match value {
            Self::Number(number) if !is_valid_number(number) => {
                Err(D::Error::custom(INVALID_NUMBER))
            }
            value => Ok(value),
        }
    }
}

struct SavedValueVisitor;

impl<'de> Visitor<'de> for SavedValueVisitor {
    type Value = SavedValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a number or the name of a step")
    }

    fn visit_f64<E>(self, number: f64) -> Result<SavedValue, E> {
        Ok(SavedValue::Number(number))
    }

    fn visit_i64<E>(self, number: i64) -> Result<SavedValue, E> {
        Ok(SavedValue::Number(number as f64))
    }

    fn visit_u64<E>(self, number: u64) -> Result<SavedValue, E> {
        Ok(SavedValue::Number(number as f64))
    }

    /// A binary format looks like one for people inside of `#[serde(flatten)]` and of an enum with
    /// a tag, so the enum of a binary value ends up here. And with its feature
    /// `arbitrary_precision`, `serde_json` gives a number as a map with its text.
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<SavedValue, A::Error> {
        match map.next_key::<String>()?.as_deref() {
            Some("Number") => map.next_value().map(SavedValue::Number),
            Some("Step") => map.next_value().map(SavedValue::Step),
            Some("$serde_json::private::Number") => {
                let number = map.next_value::<String>()?.parse();
                number.map(SavedValue::Number).map_err(A::Error::custom)
            }
            _ => Err(A::Error::custom("a map is not a saved value")),
        }
    }

    fn visit_str<E>(self, text: &str) -> Result<SavedValue, E> {
        Ok(match text {
            SILENCE => SavedValue::Number(f64::NEG_INFINITY),
            name => SavedValue::Step(name.to_owned()),
        })
    }
}
