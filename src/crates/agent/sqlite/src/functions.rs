// SPDX-License-Identifier: GPL-3.0-or-later
//! The SQL functions that the writing connection of the metadata database has.

use crate::column::value_int64;
use rusqlite::{Connection, functions::FunctionFlags, types::ValueRef};
use std::{
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// `uuid_parse()` of libuuid: only the 36 character form.
pub(crate) fn parse_uuid(text: &[u8]) -> Option<Uuid> {
    // a C string ends at the first NUL
    let text = text.split(|&byte| byte == 0).next()?;
    if text.len() != 36 {
        return None;
    }
    Uuid::try_parse_ascii(text).ok()
}

pub(crate) fn now_usec() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_micros()).unwrap_or(i64::MAX)
}

/// Registers `u2h(text)`, `now_usec(x)` and `uuid_random()`.
pub(crate) fn register(db: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8;
    db.create_scalar_function(
        "u2h",
        1,
        flags | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let uuid = match ctx.get_raw(0) {
                ValueRef::Text(text) | ValueRef::Blob(text) => parse_uuid(text),
                _ => None,
            };
            Ok(uuid.map(|uuid| uuid.as_bytes().to_vec()))
        },
    )?;
    db.create_scalar_function("now_usec", 1, flags, |ctx| {
        // a nonzero argument makes consecutive calls of one statement give different times
        if value_int64(ctx.get_raw(0)) as i32 != 0 {
            thread::sleep(Duration::from_nanos(1));
        }
        Ok(now_usec())
    })?;
    db.create_scalar_function("uuid_random", 0, flags, |_| {
        Ok(Uuid::new_v4().as_bytes().to_vec())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuids_as_libuuid_reads_them() {
        let text = b"0a1b2c3d-1111-2222-3333-444455556666";
        assert!(parse_uuid(text).is_some());
        assert!(parse_uuid(&text.to_ascii_uppercase()).is_some());
        assert!(parse_uuid(b"0a1b2c3d-1111-2222-3333-444455556666\0junk").is_some());
        assert_eq!(parse_uuid(b"0a1b2c3d111122223333444455556666"), None);
        assert_eq!(parse_uuid(b"{0a1b2c3d-1111-2222-3333-444455556666}"), None);
        assert_eq!(parse_uuid(b"0a1b2c3d-1111-2222-3333-44445555666g"), None);
    }

    #[test]
    fn registered() {
        let db = Connection::open_in_memory().unwrap();
        register(&db).unwrap();
        let (blob, null, random, earlier, later): (Vec<u8>, Option<Vec<u8>>, Vec<u8>, i64, i64) = db
            .query_row(
                "SELECT u2h('0a1b2c3d-1111-2222-3333-444455556666'), u2h('x'), uuid_random(), now_usec(1), now_usec(1)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .unwrap();
        assert_eq!(blob[..4], [0x0a, 0x1b, 0x2c, 0x3d]);
        assert_eq!(null, None);
        assert_eq!(random.len(), 16);
        assert!(earlier > 1_700_000_000_000_000 && later >= earlier);
    }
}
