// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads columns as the C daemon does.
//!
//! SQLite keeps in any column whatever it was given, and the files hold what every older version gave them. The typed
//! getters of `rusqlite` fail on a value of another type, where C converts it, so readers of existing tables use
//! these. Adapted from `netdata-database` (`loose.rs`).
//!
//! All of them panic when the column does not exist in the row, which is a bug in the statement.

use rusqlite::{
    Connection, Row,
    types::{FromSql, ValueRef},
};
use uuid::Uuid;

/// A UUID, only from a blob of 16 bytes (`sqlite3_column_uuid_copy()`): C skips the row otherwise.
pub fn uuid(row: &Row<'_>, column: usize) -> Option<Uuid> {
    match row.get_ref_unwrap(column) {
        ValueRef::Blob(blob) => Uuid::from_slice(blob).ok(),
        _ => None,
    }
}

/// `sqlite3_column_int64()`: NULL is 0, a fraction is cut, of a text the integer it starts with.
pub fn int64(row: &Row<'_>, column: usize) -> i64 {
    value_int64(row.get_ref_unwrap(column))
}

/// `sqlite3_column_int()`: the low 32 bits of [`int64`].
pub fn int(row: &Row<'_>, column: usize) -> i32 {
    int64(row, column) as i32
}

/// `sqlite3_column_double()`.
pub fn double(row: &Row<'_>, column: usize) -> f64 {
    match row.get_ref_unwrap(column) {
        ValueRef::Null => 0.0,
        ValueRef::Integer(number) => number as f64,
        ValueRef::Real(real) => real,
        value @ (ValueRef::Text(_) | ValueRef::Blob(_)) => cast(value, "SELECT CAST(?1 AS REAL)"),
    }
}

/// The bytes of a text or blob. `None` for NULL, and for numbers, which these columns never hold.
pub fn bytes<'a>(row: &'a Row<'_>, column: usize) -> Option<&'a [u8]> {
    match row.get_ref_unwrap(column) {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Some(bytes),
        _ => None,
    }
}

/// [`bytes`] as a string; what is not UTF-8 is replaced.
pub fn text(row: &Row<'_>, column: usize) -> Option<String> {
    bytes(row, column).map(|bytes| String::from_utf8_lossy(bytes).into_owned())
}

pub(crate) fn value_int64(value: ValueRef<'_>) -> i64 {
    match value {
        ValueRef::Null => 0,
        ValueRef::Integer(number) => number,
        ValueRef::Real(real) => real as i64,
        ValueRef::Text(_) | ValueRef::Blob(_) => cast(value, "SELECT CAST(?1 AS INTEGER)"),
    }
}

/// Has SQLite read a text or blob as a number. What it skips and how it rounds is its own, and changes between
/// versions, so it is not repeated here. Such values are rare: the columns are numbers in healthy files.
fn cast<T: FromSql + Default>(value: ValueRef<'_>, sql: &str) -> T {
    thread_local! {
        static CASTER: Option<Connection> = Connection::open_in_memory().ok();
    }
    CASTER.with(|db| {
        let read = |db: &Connection| db.prepare_cached(sql)?.query_row([value], |row| row.get(0));
        // fails only without memory, where C gets 0 as well
        db.as_ref().and_then(|db| read(db).ok()).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use rusqlite::{Connection, Row};

    /// `CAST` reads a value as `sqlite3_column_int64` and `sqlite3_column_double` do, but for NULL.
    /// The vertical tab and the long decimal are where a reader of our own went wrong.
    #[test]
    fn a_text_is_the_number_that_it_starts_with() {
        let db = Connection::open_in_memory().unwrap();
        let texts = [
            "",
            "7",
            "-7",
            "+7",
            "- 7",
            " \t\n7",
            "\x0b7",
            "\x0c\r-7.5",
            "1.00000000000000011102230246251565404236316680908203125000001",
            "12abc",
            "abc",
            "1.5",
            "-1.5e2x",
            ".5",
            "5.",
            ".",
            "-",
            "1e",
            "1e+",
            "1e2",
            "e2",
            "1e999",
            "-0",
            "0x10",
            "9223372036854775807",
            "9223372036854775808",
            "-9223372036854775808",
            "-9223372036854775809",
            "99999999999999999999999",
            "0.1",
            "123456789.123456789",
            "\u{a0}7",
            "7\u{e9}",
        ];
        for text in texts {
            for value in ["CAST(?1 AS TEXT)", "CAST(?1 AS BLOB)"] {
                let sql =
                    format!("SELECT {value}, CAST({value} AS INTEGER), CAST({value} AS REAL)");
                let read = |row: &Row<'_>| {
                    assert_eq!(super::int64(row, 0), row.get::<_, i64>(1)?, "{text:?}");
                    let real: f64 = row.get(2)?;
                    assert_eq!(super::double(row, 0).to_bits(), real.to_bits(), "{text:?}");
                    Ok(())
                };
                db.query_row(&sql, [text], read).unwrap();
            }
        }
    }

    #[test]
    fn values_of_other_types_are_converted_as_sqlite_does() {
        let db = Connection::open_in_memory().unwrap();
        for (value, int64, int, double) in [
            ("NULL", 0, 0, 0.0),
            ("3", 3, 3, 3.0),
            ("-3.9", -3, -3, -3.9),
            ("1e300", i64::MAX, -1, 1e300),
            ("4294967297", 4_294_967_297, 1, 4_294_967_297.0),
        ] {
            db.query_row(&format!("SELECT {value}"), [], |row| {
                let read = (
                    super::int64(row, 0),
                    super::int(row, 0),
                    super::double(row, 0),
                );
                assert_eq!(read, (int64, int, double), "{value}");
                Ok(())
            })
            .unwrap();
        }
    }

    #[test]
    fn only_16_bytes_are_a_uuid_and_only_a_text_is_a_text() {
        let db = Connection::open_in_memory().unwrap();
        db.query_row(
            "SELECT x'000102030405060708090a0b0c0d0e0f', x'00', '0001020304050607', CAST(x'61ff' AS TEXT), 7, NULL",
            [],
            |row| {
                assert!(super::uuid(row, 0).is_some());
                for column in [1, 2, 4, 5] {
                    assert_eq!(super::uuid(row, column), None);
                }
                assert_eq!(super::text(row, 3).as_deref(), Some("a\u{fffd}"));
                assert_eq!(super::bytes(row, 3), Some(&[0x61, 0xff][..]));
                assert_eq!(super::text(row, 4), None);
                assert_eq!(super::text(row, 5), None);
                Ok(())
            },
        )
        .unwrap();
    }
}
