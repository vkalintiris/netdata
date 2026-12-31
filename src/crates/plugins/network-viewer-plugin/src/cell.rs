// SPDX-License-Identifier: GPL-3.0-or-later
//! The values of tables and topologies, and how they are read from a row.

use std::borrow::Cow;

use serde::{Serialize, Serializer};

use crate::cgroup::{Placement, PlacementField};

/// One value of a table.
pub enum Cell<'a> {
    None,
    Number(u64),
    Decimal(f64),
    Text(Cow<'a, str>),
}

impl<'a> Cell<'a> {
    /// Nothing for the empty text.
    pub fn text(text: impl Into<Cow<'a, str>>) -> Self {
        let text = text.into();
        match text.is_empty() {
            true => Self::None,
            false => Self::Text(text),
        }
    }
    pub fn index(index: usize) -> Self {
        Self::Number(index as u64)
    }
    pub fn number(number: Option<impl Into<u64>>) -> Self {
        number.map_or(Self::None, |number| Self::Number(number.into()))
    }
    /// As milliseconds.
    pub fn microseconds(value: u32) -> Self {
        Self::Decimal(f64::from(value) / 1000.0)
    }
}

impl Serialize for Cell<'_> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::None => to.serialize_none(),
            Self::Number(number) => to.serialize_u64(*number),
            Self::Decimal(number) => to.serialize_f64(*number),
            Self::Text(text) => to.serialize_str(text),
        }
    }
}

/// How a column gets its value from a row.
pub enum Get<R> {
    Value(fn(&R) -> Cell<'_>),
    /// A field of where the process of the row runs, if it has one.
    Placement(fn(&R) -> Option<&Placement>, &'static PlacementField),
}

impl<R> Get<R> {
    pub fn of<'r>(&self, row: &'r R) -> Cell<'r> {
        match self {
            Self::Value(get) => get(row),
            Self::Placement(placement, field) => {
                placement(row).map_or(Cell::None, |placement| Cell::text((field.get)(placement)))
            }
        }
    }
}
