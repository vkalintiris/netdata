// SPDX-License-Identifier: GPL-3.0-or-later
//! Tables as topologies have them: by column, and each column in the shortest of its forms.
//!
//! A [`Column`] says what a column is and how a row fills it, so that the description and the values cannot disagree.

use std::{borrow::Cow, collections::HashMap};

use serde::{Serialize, Serializer, ser::SerializeMap};

use crate::{
    cell::{Cell, Get},
    cgroup::{Placement, PlacementField},
};

/// What is done with a column when actors or links are put together.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Merge {
    Sum,
    Max,
    /// All different values.
    Set,
}

#[derive(Serialize)]
pub struct Column<R> {
    id: &'static str,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    nullable: bool,
    role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    aggregation: Option<Merge>,
    #[serde(skip)]
    get: Get<R>,
}

impl<R> Column<R> {
    pub fn new(
        id: &'static str,
        kind: &'static str,
        role: &'static str,
        get: fn(&R) -> Cell<'_>,
    ) -> Self {
        Self {
            id,
            kind,
            nullable: false,
            role,
            aggregation: None,
            get: Get::Value(get),
        }
    }
    /// About where the process runs.
    pub fn placed(field: &'static PlacementField, get: fn(&R) -> Option<&Placement>) -> Self {
        Self {
            id: field.id,
            kind: "string",
            nullable: true,
            role: "attribute",
            aggregation: Some(Merge::Set),
            get: Get::Placement(get, field),
        }
    }
    pub fn id(&self) -> &'static str {
        self.id
    }
    pub fn role(self, role: &'static str) -> Self {
        Self { role, ..self }
    }
    pub fn nullable(self) -> Self {
        Self {
            nullable: true,
            ..self
        }
    }
    pub fn merge(self, how: Merge) -> Self {
        Self {
            aggregation: Some(how),
            ..self
        }
    }
}

/// Rows with their columns.
pub struct Table<'a, R> {
    pub columns: Vec<Column<R>>,
    pub rows: &'a [R],
}

impl<R> Serialize for Table<'_, R> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let mut map = to.serialize_map(Some(3))?;
        map.serialize_entry("rows", &self.rows.len())?;
        map.serialize_entry("columns", &self.columns)?;
        map.serialize_entry("values", &AllValues(self))?;
        map.end()
    }
}

struct AllValues<'a, R>(&'a Table<'a, R>);

impl<R> Serialize for AllValues<'_, R> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let Table { columns, rows } = self.0;
        to.collect_seq(columns.iter().map(|column| Values { column, rows }))
    }
}

struct Values<'a, R> {
    column: &'a Column<R>,
    rows: &'a [R],
}

impl<R> Serialize for Values<'_, R> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let cells = || self.rows.iter().map(|row| self.column.get.of(row));
        let mut map = to.serialize_map(None)?;
        match self.dictionary() {
            // one value for all
            Some(Dictionary { values, .. }) if values.len() == 1 => {
                map.serialize_entry("codec", "const")?;
                map.serialize_entry("value", &values.first())?;
            }
            Some(Dictionary { values, indexes }) => {
                map.serialize_entry("codec", "dict")?;
                map.serialize_entry("values", &values)?;
                map.serialize_entry("indexes", &indexes)?;
            }
            None => {
                map.serialize_entry("codec", "values")?;
                map.serialize_entry("values", &Each(cells))?;
            }
        }
        map.end()
    }
}

/// The different texts of a column, and which of them each row has.
struct Dictionary<'a> {
    values: Vec<Option<Cow<'a, str>>>,
    indexes: Vec<usize>,
}

impl<R> Values<'_, R> {
    /// None when all texts one after the other are shorter.
    fn dictionary(&self) -> Option<Dictionary<'_>> {
        if !matches!(self.column.kind, "string" | "ip") {
            return None;
        }
        let mut known: HashMap<Option<Cow<'_, str>>, usize> = HashMap::new();
        let mut values = Vec::new();
        let mut indexes = Vec::with_capacity(self.rows.len());
        let (mut plain, mut short) = (0, 0);
        for row in self.rows {
            let text = match self.column.get.of(row) {
                Cell::Text(text) => Some(text),
                Cell::None | Cell::Number(_) | Cell::Decimal(_) => None,
            };
            // with quotes and a comma; escapes do not matter for the choice
            let size = text.as_ref().map_or(5, |text| text.len() + 3);
            plain += size;
            let index = *known.entry(text).or_insert_with_key(|text| {
                values.push(text.clone());
                short += size;
                values.len() - 1
            });
            short += index.checked_ilog10().unwrap_or(0) as usize + 2;
            indexes.push(index);
        }
        let has_one = values.len() == 1 && values.first().is_some_and(Option::is_some);
        (has_one || (values.len() > 1 && short + r#","indexes":[]"#.len() < plain))
            .then_some(Dictionary { values, indexes })
    }
}

/// A list that is made while it is written.
struct Each<F>(F);

impl<I: Iterator<Item: Serialize>, F: Fn() -> I> Serialize for Each<F> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_seq((self.0)())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn values(rows: &[&'static str]) -> Value {
        let column = Column::new("name", "string", "attribute", |row: &&'static str| {
            Cell::text(*row)
        });
        let table = Table {
            columns: vec![column.nullable()],
            rows,
        };
        let mut table = serde_json::to_value(table).unwrap();
        assert_eq!(table["rows"], rows.len());
        table["values"][0].take()
    }

    #[test]
    fn a_column_takes_its_shortest_form() {
        assert_eq!(values(&[]), json!({"codec": "values", "values": []}));
        let mixed = json!({"codec": "values", "values": ["a", null, "b"]});
        assert_eq!(values(&["a", "", "b"]), mixed);
        let same = json!({"codec": "const", "value": "a"});
        assert_eq!(values(&["a", "a"]), same);
        let empty = json!({"codec": "values", "values": [null, null]});
        assert_eq!(values(&["", ""]), empty);
        let long = "0123456789012345678901234567890";
        assert_eq!(
            values(&[long, "", long, long]),
            json!({"codec": "dict", "values": [long, null], "indexes": [0, 1, 0, 0]})
        );
    }

    #[test]
    fn a_column_describes_itself() {
        let column = Column::new("rtt", "float", "metric", |row: &u32| {
            Cell::microseconds(*row)
        });
        let table = Table {
            columns: vec![column.merge(Merge::Max)],
            rows: &[1500, 0],
        };
        let expected = json!({
            "rows": 2,
            "columns": [{"id": "rtt", "type": "float", "role": "metric", "aggregation": "max"}],
            "values": [{"codec": "values", "values": [1.5, 0.0]}],
        });
        assert_eq!(serde_json::to_value(table).unwrap(), expected);
    }
}
