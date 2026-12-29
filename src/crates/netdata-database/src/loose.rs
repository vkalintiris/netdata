// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads a column as the Agent always did. SQLite keeps in any column what it was given, and the files have what each older version
//! of the Agent gave it. The functions of `rusqlite` end a whole answer at the first value of another type.
use rusqlite::{Row, types::ValueRef};

/// NULL is 0, and a fraction is cut. `None` for a text.
pub(crate) fn number(row: &Row<'_>, column: usize) -> Option<i64> {
    match row.get_ref_unwrap(column) {
        ValueRef::Null => Some(0),
        ValueRef::Integer(number) => Some(number),
        ValueRef::Real(real) => Some(real as i64),
        ValueRef::Text(_) | ValueRef::Blob(_) => None,
    }
}

/// `None` if there is something else. What is not UTF-8 is replaced, so this is only for texts that came from Rust.
pub(crate) fn text(row: &Row<'_>, column: usize) -> Option<String> {
    match row.get_ref_unwrap(column) {
        ValueRef::Text(text) => Some(String::from_utf8_lossy(text).into_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    #[test]
    fn a_value_of_another_type_ends_nothing() {
        let connection = Connection::open_in_memory().unwrap();
        let read = |sql: &str| {
            let read = |row: &rusqlite::Row<'_>| Ok((super::number(row, 0), super::text(row, 0)));
            connection.query_row(sql, [], read).unwrap()
        };
        assert_eq!(read("SELECT 7"), (Some(7), None));
        assert_eq!(read("SELECT -7.9"), (Some(-7), None));
        assert_eq!(read("SELECT 1e300"), (Some(i64::MAX), None));
        assert_eq!(read("SELECT NULL"), (Some(0), None));
        assert_eq!(read("SELECT '7'"), (None, Some("7".into())));
        assert_eq!(read("SELECT ''"), (None, Some(String::new())));
        assert_eq!(read("SELECT x'37'"), (None, None));
        let broken = (None, Some("a\u{fffd}\0b".into()));
        assert_eq!(read("SELECT CAST(x'61ff0062' AS TEXT)"), broken);
    }
}
