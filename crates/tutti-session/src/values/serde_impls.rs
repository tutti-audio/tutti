//! A number or a text in a format for people, and an enum in a binary one, which cannot tell the
//! two apart when it reads.

use std::fmt;

use serde::de::{Error as _, Visitor};
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::SavedValue;

/// Negative infinity, which JSON has no number for.
const SILENCE: &str = "-inf";
const INVALID: &str = "a saved number is neither NaN nor positive infinity";

fn is_valid(number: f64) -> bool {
    number < f64::INFINITY
}

#[derive(Serialize, Deserialize)]
#[serde(rename = "SavedValue")]
enum Binary {
    Number(f64),
    Step(String),
}

impl Serialize for SavedValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if matches!(self, Self::Number(number) if !is_valid(*number)) {
            return Err(S::Error::custom(INVALID));
        }
        if !serializer.is_human_readable() {
            let binary = match self {
                Self::Number(number) => Binary::Number(*number),
                Self::Step(name) => Binary::Step(name.clone()),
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
            deserializer.deserialize_any(TextVisitor)?
        } else {
            match Binary::deserialize(deserializer)? {
                Binary::Number(number) => Self::Number(number),
                Binary::Step(name) => Self::Step(name),
            }
        };
        match value {
            Self::Number(number) if !is_valid(number) => Err(D::Error::custom(INVALID)),
            value => Ok(value),
        }
    }
}

struct TextVisitor;

impl Visitor<'_> for TextVisitor {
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

    fn visit_str<E>(self, text: &str) -> Result<SavedValue, E> {
        Ok(match text {
            SILENCE => SavedValue::Number(f64::NEG_INFINITY),
            name => SavedValue::Step(name.to_owned()),
        })
    }
}
