// SPDX-License-Identifier: GPL-3.0-or-later
//! The columnar tables of `netdata.topology.v1`: one definition gives the schema of a column and its values.

use serde_json::{Map, Value, json};

use crate::{Stop, Stopped};

pub(super) struct Column<R> {
    id: &'static str,
    kind: &'static str,
    role: Option<&'static str>,
    nullable: bool,
    aggregation: Option<&'static str>,
    value: fn(&R) -> Value,
}

impl<R> Column<R> {
    fn new(
        id: &'static str,
        kind: &'static str,
        role: Option<&'static str>,
        value: fn(&R) -> Value,
    ) -> Self {
        Self {
            id,
            kind,
            role,
            nullable: false,
            aggregation: None,
            value,
        }
    }
    /// It points at a row of another table.
    pub fn reference(id: &'static str, kind: &'static str, value: fn(&R) -> Value) -> Self {
        Self::new(id, kind, Some("reference"), value)
    }
    pub fn key(id: &'static str, value: fn(&R) -> Value) -> Self {
        Self::new(id, "string", Some("group_key"), value)
    }
    pub fn text(id: &'static str, value: fn(&R) -> Value) -> Self {
        Self::new(id, "string", Some("attribute"), value).nullable()
    }
    pub fn identity(id: &'static str, value: fn(&R) -> Value) -> Self {
        Self::new(id, "string", Some("merge_identity"), value).nullable()
    }
    pub fn timestamp(id: &'static str, value: fn(&R) -> Value) -> Self {
        Self::new(id, "timestamp", Some("timestamp"), value).nullable()
    }
    pub fn metric(
        id: &'static str,
        kind: &'static str,
        aggregation: &'static str,
        value: fn(&R) -> Value,
    ) -> Self {
        let mut column = Self::new(id, kind, Some("metric"), value);
        column.aggregation = Some(aggregation);
        column
    }
    pub fn plain(
        id: &'static str,
        kind: &'static str,
        role: Option<&'static str>,
        value: fn(&R) -> Value,
    ) -> Self {
        Self::new(id, kind, role, value)
    }
    pub fn nullable(mut self) -> Self {
        self.nullable = true;
        self
    }

    fn definition(&self) -> Value {
        let mut all = Map::new();
        all.insert("id".into(), self.id.into());
        all.insert("type".into(), self.kind.into());
        if self.nullable {
            all.insert("nullable".into(), true.into());
        }
        if let Some(role) = self.role {
            all.insert("role".into(), role.into());
        }
        if let Some(aggregation) = self.aggregation {
            all.insert("aggregation".into(), aggregation.into());
        }
        all.into()
    }
}

pub(super) fn definitions<R>(columns: &[Column<R>]) -> Vec<Value> {
    columns.iter().map(Column::definition).collect()
}

pub(super) fn table<R>(
    columns: &[Column<R>],
    rows: &[R],
    stop: Stop<'_>,
) -> Result<Value, Stopped> {
    let mut values = Vec::with_capacity(columns.len());
    for column in columns {
        if stop() {
            return Err(Stopped);
        }
        let of_column: Vec<Value> = rows.iter().map(column.value).collect();
        values.push(json!({ "codec": "values", "values": of_column }));
    }
    Ok(json!({ "rows": rows.len(), "columns": definitions(columns), "values": values }))
}

/// Null for an empty text.
pub(super) fn text(value: &str) -> Value {
    if value.is_empty() {
        Value::Null
    } else {
        value.into()
    }
}

/// Microseconds since the epoch as RFC 3339; null for zero.
pub(super) fn time(microseconds: u64) -> Value {
    if microseconds == 0 {
        Value::Null
    } else {
        nd_text::datetime::rfc3339(microseconds, 2, true).into()
    }
}
