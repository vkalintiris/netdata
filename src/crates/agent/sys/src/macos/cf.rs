// SPDX-License-Identifier: GPL-3.0-or-later
//! Values of Core Foundation as plain ones of Rust. IOKit answers with its objects; they are copied here and released, and
//! what does not have the expected type is left out, so nobody else has to check or to release anything.

use std::collections::BTreeMap;

use objc2_core_foundation::{CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFString, CFType};

/// The most lists and tables inside one another. The registry has a handful.
const DEPTH_MAX: usize = 32;

/// A value of a property.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Boolean(bool),
    /// See [`Value::unsigned`] for what has no sign.
    Integer(i64),
    Real(f64),
    Text(String),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Table(Table),
}

impl Value {
    /// `None` for a type that is none of these, such as a date.
    pub(super) fn of(object: &CFType) -> Option<Self> {
        Self::at_depth(object, 0)
    }

    fn at_depth(object: &CFType, depth: usize) -> Option<Self> {
        if depth > DEPTH_MAX {
            return None;
        }
        if let Some(text) = object.downcast_ref::<CFString>() {
            return Some(Self::Text(text.to_string()));
        }
        if let Some(number) = object.downcast_ref::<CFNumber>() {
            return if number.is_float_type() {
                number.as_f64().map(Self::Real)
            } else {
                number.as_i64().map(Self::Integer)
            };
        }
        if let Some(boolean) = object.downcast_ref::<CFBoolean>() {
            return Some(Self::Boolean(boolean.as_bool()));
        }
        if let Some(data) = object.downcast_ref::<CFData>() {
            return Some(Self::Bytes(data.to_vec()));
        }
        if let Some(list) = object.downcast_ref::<CFArray>() {
            // SAFETY: what a property list has in it are objects, whose type is checked when they are used
            let list = unsafe { list.cast_unchecked::<CFType>() };
            let values = list.iter().filter_map(|v| Self::at_depth(&v, depth + 1));
            return Some(Self::List(values.collect()));
        }
        let table = object.downcast_ref::<CFDictionary>()?;
        Table::at_depth(table, depth + 1).map(Self::Table)
    }

    pub fn boolean(&self) -> Option<bool> {
        match self {
            Self::Boolean(value) => Some(*value),
            _ => None,
        }
    }

    pub fn integer(&self) -> Option<i64> {
        match self {
            Self::Integer(value) => Some(*value),
            _ => None,
        }
    }

    /// A number that has no sign in the kernel, such as a counter of bytes: Core Foundation shows a large one as negative.
    pub fn unsigned(&self) -> Option<u64> {
        self.integer().map(i64::cast_unsigned)
    }

    /// Any number.
    pub fn real(&self) -> Option<f64> {
        match self {
            Self::Real(value) => Some(*value),
            Self::Integer(value) => Some(*value as f64),
            _ => None,
        }
    }

    /// A text, also one that the boot loader has as bytes with a zero at the end.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            Self::Bytes(value) => std::str::from_utf8(value.split(|byte| *byte == 0).next()?).ok(),
            _ => None,
        }
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(value) => Some(value),
            _ => None,
        }
    }

    /// Empty for what is no list.
    pub fn list(&self) -> &[Value] {
        match self {
            Self::List(values) => values,
            _ => &[],
        }
    }

    pub fn table(&self) -> Option<&Table> {
        match self {
            Self::Table(table) => Some(table),
            _ => None,
        }
    }
}

/// Values with names. The methods with the name of a type give nothing when the value is missing or has another type.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table(BTreeMap<String, Value>);

impl Table {
    pub(super) fn of(table: &CFDictionary) -> Option<Self> {
        Self::at_depth(table, 0)
    }

    fn at_depth(table: &CFDictionary, depth: usize) -> Option<Self> {
        if depth > DEPTH_MAX {
            return None;
        }
        // SAFETY: as for a list
        let table = unsafe { table.cast_unchecked::<CFType, CFType>() };
        let (names, values) = table.to_vecs();
        let entries = names.iter().zip(&values).filter_map(|(name, value)| {
            let name = name.downcast_ref::<CFString>()?.to_string();
            Some((name, Value::at_depth(value, depth)?))
        });
        Some(Self(entries.collect()))
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }

    pub fn boolean(&self, name: &str) -> Option<bool> {
        self.get(name)?.boolean()
    }

    pub fn integer(&self, name: &str) -> Option<i64> {
        self.get(name)?.integer()
    }

    /// See [`Value::unsigned`].
    pub fn unsigned(&self, name: &str) -> Option<u64> {
        self.get(name)?.unsigned()
    }

    pub fn real(&self, name: &str) -> Option<f64> {
        self.get(name)?.real()
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        self.get(name)?.text()
    }

    pub fn bytes(&self, name: &str) -> Option<&[u8]> {
        self.get(name)?.bytes()
    }

    pub fn list(&self, name: &str) -> &[Value] {
        self.get(name).map_or(&[], Value::list)
    }

    pub fn table(&self, name: &str) -> Option<&Table> {
        self.get(name)?.table()
    }
}

impl FromIterator<(String, Value)> for Table {
    /// For the tests of collectors, which have no such device.
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(entries: I) -> Self {
        Self(entries.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use objc2_core_foundation::CFRetained;

    use super::*;

    #[test]
    fn objects_become_values() {
        let text = CFString::from_str("Grüße");
        let large = CFNumber::new_i64(-1);
        let real = CFNumber::new_f64(0.5);
        let bytes = CFData::from_bytes(b"Mac14,2\0\0");
        let list = CFArray::<CFType>::from_objects(&[&*text, &*large]);
        let inner = CFDictionary::<CFString, CFType>::from_slices(&[&*text], &[&*real]);
        let keys = ["text", "large", "real", "bytes", "yes", "list", "inner"];
        let keys = keys.map(CFString::from_str);
        let keys: Vec<&CFString> = keys
            .iter()
            .map(|key: &CFRetained<CFString>| &**key)
            .collect();
        let values: [&CFType; 7] = [
            &text,
            &large,
            &real,
            &bytes,
            CFBoolean::new(true),
            list.as_opaque(),
            inner.as_opaque(),
        ];
        let table = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
        let table = Table::of(table.as_opaque()).unwrap();

        assert_eq!(table.text("text"), Some("Grüße"));
        assert_eq!(table.integer("large"), Some(-1));
        assert_eq!(table.unsigned("large"), Some(u64::MAX));
        assert_eq!(table.real("real"), Some(0.5));
        assert_eq!(table.text("bytes"), Some("Mac14,2"));
        assert_eq!(table.bytes("bytes"), Some(&b"Mac14,2\0\0"[..]));
        assert_eq!(table.boolean("yes"), Some(true));
        assert_eq!(table.list("list")[1], Value::Integer(-1));
        assert_eq!(table.table("inner").unwrap().real("Grüße"), Some(0.5));
        // another type, or none
        assert_eq!(table.integer("text"), None);
        assert_eq!(table.text("none"), None);
        assert!(table.list("text").is_empty());
        assert_eq!(table.iter().count(), 7);
    }
}
