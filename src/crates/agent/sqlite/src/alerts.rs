// SPDX-License-Identifier: GPL-3.0-or-later
//! Opens `alerts.db`, the database of the alerts of `alerts.d`. C has no such file; what is in it belongs to the crate of
//! those alerts.
//!
//! It waits a second for another program, stores for good (`synchronous=FULL`), and counts its statements with the
//! others. Damage leaves a marker, and the next open sets the file aside.

use crate::{
    conn::Conn,
    database::Database,
    failure::codes,
    marker::{self, Marker},
    open::Config,
    system,
};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// The version in `PRAGMA user_version`.
pub(crate) const ALERTS_VERSION: u32 = 1;

const FILE: &str = "alerts.db";
const BUSY_TIMEOUT: Duration = Duration::from_secs(1);

fn dir(config: &Config) -> Option<&Path> {
    config.location.dir()
}

fn marker(config: &Config) -> Arc<Marker> {
    Arc::new(Marker::alerts(dir(config).map(Path::to_path_buf)))
}

/// Opens it to write, and makes it when it is not there. `tables`: statements that create what it lacks.
///
/// A marker that an earlier damage left behind is acted on first, see [`set_alerts_aside`].
pub fn open_alerts(config: &Config, tables: &[&str]) -> rusqlite::Result<Database> {
    if let Some(dir) = dir(config)
        && marker::consume(&dir.join(marker::ALERTS_DELETE))
    {
        for (from, error) in set_alerts_aside(dir) {
            tracing::error!("Failed to set {} aside: {error}", from.display());
        }
    }
    let path = config.path(FILE);
    let file = path.clone().unwrap_or_else(|| PathBuf::from(":memory:"));
    let marker = marker(config);
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        // Database::cache_stat() reads the handle while another thread uses it
        | OpenFlags::SQLITE_OPEN_FULL_MUTEX;
    let db = Connection::open_with_flags(&file, flags)?;
    let conn = Conn::new(db, Arc::clone(&config.counters), Some(Arc::clone(&marker)))?;
    conn.raw().pragma_update(None, "foreign_keys", false)?;
    // SQLite waits for these: a failed pragma is not stepped again
    conn.raw().busy_timeout(BUSY_TIMEOUT)?;
    let pragmas = config.pragmas(ALERTS_VERSION, "FULL");
    let pragmas = pragmas.iter().map(|pragma| format!("PRAGMA {pragma}"));
    for statement in pragmas.chain(tables.iter().map(|&table| table.into())) {
        conn.exec(&statement)
            .inspect_err(|error| marker.step_failed(codes(error).0))?;
    }
    // from here on a statement that finds it busy is retried, for the same time
    conn.raw().busy_timeout(Duration::ZERO)?;
    Ok(Database::new(
        "alerts",
        path,
        conn,
        Arc::clone(&config.counters),
        Some(marker),
    ))
}

/// A connection of its own that only reads. It also reads a file that nothing can be written beside, for example on a
/// file system that is mounted read-only.
pub fn open_alerts_reader(config: &Config) -> rusqlite::Result<Conn> {
    let path = config
        .path(FILE)
        .unwrap_or_else(|| PathBuf::from(":memory:"));
    let open = |file: &Path, more: OpenFlags| {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | more;
        let db = Connection::open_with_flags(file, flags)?;
        let conn = Conn::new(db, Arc::clone(&config.counters), Some(marker(config)))?;
        conn.raw().busy_timeout(BUSY_TIMEOUT)?;
        // the file is first looked at here
        conn.raw()
            .query_row("PRAGMA schema_version", [], |_| Ok(()))?;
        conn.raw().busy_timeout(Duration::ZERO)?;
        Ok::<_, rusqlite::Error>(conn)
    };
    open(&path, OpenFlags::empty()).or_else(|error| {
        let code = error.sqlite_error_code();
        let is_closed_to_us = matches!(
            code,
            Some(ErrorCode::CannotOpen | ErrorCode::ReadOnly | ErrorCode::PermissionDenied)
        );
        // Only the file alone is then complete: a WAL can have newer content.
        let has_wal = fs::metadata(named(&path, "-wal")).is_ok_and(|wal| wal.len() > 0);
        if !is_closed_to_us || has_wal {
            return Err(error);
        }
        match immutable(&path) {
            Some(uri) => open(&uri, OpenFlags::SQLITE_OPEN_URI),
            None => Err(error),
        }
    })
}

/// Gives the file and its companions other names, ending in `.bad`, so that the next open makes a new one. Returns what
/// could not be renamed.
pub fn set_alerts_aside(dir: &Path) -> Vec<(PathBuf, io::Error)> {
    // a marker is of the file that goes now, and MUST NOT take the new one
    marker::consume(&dir.join(marker::ALERTS_DELETE));
    let path = dir.join(FILE);
    let mut failed = Vec::new();
    for end in ["", "-wal", "-shm"] {
        let (from, to) = (named(&path, end), named(&path, &format!(".bad{end}")));
        let _ = fs::remove_file(&to);
        if let Err(error) = fs::rename(&from, &to)
            && error.kind() != ErrorKind::NotFound
        {
            failed.push((from, error));
        }
    }
    failed
}

fn named(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    name.into()
}

/// The URI that reads the file as one that nothing changes.
fn immutable(path: &Path) -> Option<PathBuf> {
    let mut uri = b"file:".to_vec();
    for byte in system::uri_name(path)? {
        match byte {
            b'%' | b'?' | b'#' => uri.extend(format!("%{byte:02X}").bytes()),
            byte => uri.push(byte),
        }
    }
    uri.extend(b"?immutable=1");
    system::from_uri(uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uri_names_the_file_whatever_is_in_the_name() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let dir = dir.path().join("a #%20 dir");
        fs::create_dir(&dir)?;
        let path = dir.join(FILE);
        Connection::open(&path)?.execute_batch("CREATE TABLE t(a)")?;
        let uri = immutable(&path).ok_or("no URI")?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
        let tables: i64 = Connection::open_with_flags(uri, flags)?.query_row(
            "SELECT count(*) FROM sqlite_schema",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(tables, 1);
        Ok(())
    }
}
