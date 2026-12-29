// SPDX-License-Identifier: GPL-3.0-or-later
//! Values for the metadata database, and rows from it. Texts are bytes, as in the alert files.

use std::ops::ControlFlow;

use nd_sqlite::column;
use nd_sqlite::rusqlite::types::{Assign, ToSql, ValueRef};
use nd_sqlite::rusqlite::{self, params_from_iter};

use crate::busy::{Access, Db};

pub(crate) type Id = [u8; 16];

/// For who only has to know whether it worked: the failure is in the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refused;

impl From<rusqlite::Error> for Refused {
    fn from(error: rusqlite::Error) -> Self {
        tracing::error!("HEALTH: the metadata database refused a statement: {error}");
        Self
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Value<'a> {
    Null,
    Number(i64),
    Real(f64),
    Text(&'a [u8]),
    Id(&'a Id),
}

impl<'a> Value<'a> {
    pub(crate) fn number(number: impl Into<i64>) -> Self {
        Self::Number(number.into())
    }

    /// An empty text is NULL in these tables.
    pub(crate) fn text(text: &'a [u8]) -> Self {
        if text.is_empty() {
            Self::Null
        } else {
            Self::Text(text)
        }
    }
}

impl ToSql for Value<'_> {
    fn to_sql(&self, to: Assign<'_>) -> rusqlite::Result<()> {
        let value = match self {
            Self::Null => ValueRef::Null,
            Self::Number(number) => ValueRef::Integer(*number),
            Self::Real(number) => ValueRef::Real(*number),
            Self::Text(text) => ValueRef::Text(text),
            Self::Id(id) => ValueRef::Blob(&id[..]),
        };
        value.to_sql(to)
    }
}

/// As SQLite converts the values for C: what is missing is 0 or empty.
#[derive(Clone, Copy)]
pub(crate) struct Row<'a>(&'a rusqlite::Row<'a>);

impl<'a> Row<'a> {
    pub(crate) fn is_null(self, column: usize) -> bool {
        matches!(self.0.get_ref(column), Ok(ValueRef::Null) | Err(_))
    }

    pub(crate) fn number(self, column: usize) -> i64 {
        column::int64(self.0, column)
    }

    pub(crate) fn real(self, column: usize) -> f64 {
        column::double(self.0, column)
    }

    pub(crate) fn text(self, column: usize) -> &'a [u8] {
        column::bytes(self.0, column).unwrap_or_default()
    }

    pub(crate) fn known_text(self, column: usize) -> Option<&'a [u8]> {
        (!self.is_null(column)).then(|| self.text(column))
    }

    pub(crate) fn id(self, column: usize) -> Option<Id> {
        column::uuid(self.0, column).map(uuid::Uuid::into_bytes)
    }
}

pub(crate) fn run(conn: Db<'_>, sql: &str, values: &[Value<'_>]) -> Result<usize, Refused> {
    conn.with(Access::of(sql), |conn| {
        conn.execute(sql, params_from_iter(values))
    })
}

/// Gives each row to `visit`.
pub(crate) fn each(
    conn: Db<'_>,
    sql: &str,
    values: &[Value<'_>],
    mut visit: impl FnMut(Row<'_>),
) -> Result<(), Refused> {
    each_while(conn, sql, values, |row| {
        visit(row);
        true
    })
}

/// Until `visit` says `false`.
pub(crate) fn each_while(
    conn: Db<'_>,
    sql: &str,
    values: &[Value<'_>],
    mut visit: impl FnMut(Row<'_>) -> bool,
) -> Result<(), Refused> {
    conn.with(Access::of(sql), |conn| {
        conn.query(sql, params_from_iter(values), |row| {
            if visit(Row(row)) {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        })
    })
}

/// The number in the first column of the first row. `None` for no row and for NULL.
pub(crate) fn number(
    conn: Db<'_>,
    sql: &str,
    values: &[Value<'_>],
) -> Result<Option<i64>, Refused> {
    let mut found = None;
    each(conn, sql, values, |row| {
        if found.is_none() && !row.is_null(0) {
            found = Some(row.number(0));
        }
    })?;
    Ok(found)
}
