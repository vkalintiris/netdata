// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads only the wanted part of a JSON answer: the API says much more than some tools pass on, and a tree of all of it
//! costs more than writing the answer did.

use std::fmt;

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

/// The members that are kept, and what of each. In a list, this holds for each of its items.
#[derive(Clone, Copy)]
pub(super) enum Keep {
    All,
    Members(&'static [(&'static str, Keep)]),
}

impl Keep {
    /// The object that `text` is. What is left out is only checked.
    pub(super) fn object(self, text: &[u8]) -> serde_json::Result<Map<String, Value>> {
        let mut reader = serde_json::Deserializer::from_slice(text);
        let value = self.deserialize(&mut reader)?;
        reader.end()?;
        match value {
            Value::Object(object) => Ok(object),
            _ => Err(serde::de::Error::custom("not an object")),
        }
    }
}

impl<'de> DeserializeSeed<'de> for Keep {
    type Value = Value;

    fn deserialize<D: serde::Deserializer<'de>>(self, from: D) -> Result<Value, D::Error> {
        match self {
            Self::All => serde::Deserialize::deserialize(from),
            Self::Members(_) => from.deserialize_any(self),
        }
    }
}

impl<'de> Visitor<'de> for Keep {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut kept = Map::new();
        while let Some(name) = map.next_key::<String>()? {
            let keep = match self {
                Self::All => Some(Self::All),
                Self::Members(members) => members.iter().find(|m| m.0 == name).map(|m| m.1),
            };
            match keep {
                Some(keep) => {
                    kept.insert(name, map.next_value_seed(keep)?);
                }
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Value::Object(kept))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(self)? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    // what is no object and no list has no members to leave out
    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the whole answer with the other members taken out of it.
    #[test]
    fn the_rest_is_left_out_and_the_order_stays() {
        const KEEP: Keep = Keep::Members(&[
            (
                "nodes",
                Keep::Members(&[("name", Keep::All), ("id", Keep::All)]),
            ),
            ("info", Keep::All),
        ]);
        let text = br#"{"api":2,"nodes":[{"id":1.5,"agents":[{"name":"x"}],"name":"a\n"},7,null],"info":{"z":1,"a":[true,-1]},"t":{}}"#;
        let kept = KEEP
            .object(text)
            .map(|object| Value::Object(object).to_string());
        assert_eq!(
            kept.ok().as_deref(),
            Some(r#"{"nodes":[{"id":1.5,"name":"a\n"},7,null],"info":{"z":1,"a":[true,-1]}}"#)
        );
        assert!(KEEP.object(br#"{"api":2"#).is_err());
        assert!(KEEP.object(br#"{"api":2} x"#).is_err());
        assert!(KEEP.object(b"[]").is_err());
    }
}
