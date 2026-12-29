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

/// For a column of the type TEXT, into which SQLite stores no numbers. `None` for NULL.
pub(crate) fn bytes<'a>(row: &'a Row<'_>, column: usize) -> Option<&'a [u8]> {
    match row.get_ref_unwrap(column) {
        ValueRef::Text(text) | ValueRef::Blob(text) => Some(text),
        _ => None,
    }
}

/// As C reads any column as a text, which ends at the first zero. `None` for NULL. Numbers are no texts here.
pub(crate) fn text_of_c<'a>(row: &'a Row<'_>, column: usize) -> Option<&'a [u8]> {
    match row.get_ref_unwrap(column) {
        ValueRef::Null => None,
        ValueRef::Text(text) | ValueRef::Blob(text) => text.split(|byte| *byte == 0).next(),
        ValueRef::Integer(_) | ValueRef::Real(_) => Some(b""),
    }
}

/// `None` if it is not 16 bytes.
pub(crate) fn uuid(row: &Row<'_>, column: usize) -> Option<[u8; 16]> {
    match row.get_ref_unwrap(column) {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.try_into().ok(),
        _ => None,
    }
}

/// As C reads any column as a whole number: 0 for NULL, a fraction is cut, and of a text the number that it starts with.
pub(crate) fn integer(row: &Row<'_>, column: usize) -> i64 {
    match row.get_ref_unwrap(column) {
        ValueRef::Null => 0,
        ValueRef::Integer(number) => number,
        ValueRef::Real(real) => real as i64,
        ValueRef::Text(text) | ValueRef::Blob(text) => {
            let (is_negative, digits) = signed(text.trim_ascii_start());
            let digits = &digits[..digits_of(digits)];
            digits.iter().fold(0_i64, |number, digit| {
                let digit = i64::from(digit - b'0');
                let number = number.saturating_mul(10);
                if is_negative {
                    number.saturating_sub(digit)
                } else {
                    number.saturating_add(digit)
                }
            })
        }
    }
}

/// As C reads any column as a real number.
pub(crate) fn real(row: &Row<'_>, column: usize) -> f64 {
    match row.get_ref_unwrap(column) {
        ValueRef::Null => 0.0,
        ValueRef::Integer(number) => number as f64,
        ValueRef::Real(real) => real,
        ValueRef::Text(text) | ValueRef::Blob(text) => real_at_start(text.trim_ascii_start()),
    }
}

fn real_at_start(text: &[u8]) -> f64 {
    let (_, unsigned) = signed(text);
    let mut rest = &unsigned[digits_of(unsigned)..];
    if let Some(fraction) = rest.strip_prefix(b".") {
        rest = &fraction[digits_of(fraction)..];
    }
    if let Some(exponent) = rest.strip_prefix(b"e").or(rest.strip_prefix(b"E")) {
        let (_, exponent) = signed(exponent);
        let digits = digits_of(exponent);
        if digits > 0 {
            rest = &exponent[digits..];
        }
    }
    let number = &text[..text.len() - rest.len()];
    let number = str::from_utf8(number).ok();
    number.and_then(|text| text.parse().ok()).unwrap_or(0.0)
}

/// Whether it starts with a minus, and what comes after the sign.
fn signed(text: &[u8]) -> (bool, &[u8]) {
    match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, text),
    }
}

fn digits_of(text: &[u8]) -> usize {
    text.iter().take_while(|byte| byte.is_ascii_digit()).count()
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    /// `CAST` reads a value as `sqlite3_column_int64` and `sqlite3_column_double` do, but for NULL.
    #[test]
    fn a_text_is_the_number_that_it_starts_with() {
        let connection = Connection::open_in_memory().unwrap();
        let texts = [
            "",
            "7",
            "-7",
            "+7",
            "- 7",
            " \t\n7",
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
                let read = |row: &rusqlite::Row<'_>| {
                    assert_eq!(super::integer(row, 0), row.get(1)?, "{text:?}");
                    let real: f64 = row.get(2)?;
                    assert_eq!(super::real(row, 0).to_bits(), real.to_bits(), "{text:?}");
                    Ok(())
                };
                connection.query_row(&sql, [text], read).unwrap();
            }
        }
        for (value, integer, real) in [
            ("NULL", 0, 0.0),
            ("3", 3, 3.0),
            ("-3.9", -3, -3.9),
            ("1e300", i64::MAX, 1e300),
        ] {
            let read = |row: &rusqlite::Row<'_>| Ok((super::integer(row, 0), super::real(row, 0)));
            let read = connection
                .query_row(&format!("SELECT {value}"), [], read)
                .unwrap();
            assert_eq!(read, (integer, real));
        }
    }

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
