// SPDX-License-Identifier: GPL-3.0-or-later
//! For the tests that run in the Agent: any row, and what a disk can do.
use super::{Meta, NAME, RECOVER, of_agent};
use crate::turns::Turns;
use rusqlite::{Connection, OpenFlags, ToSql, backup::Backup, params_from_iter};
use std::{
    env,
    error::Error,
    fs,
    io::{Seek, SeekFrom, Write},
    path::Path,
    process,
    sync::{Arc, Mutex, PoisonError},
};

/// Gets the text of a statement.
pub type Hook = Arc<dyn Fn(&str) + Send + Sync>;

static HOOK: Mutex<Option<Hook>> = Mutex::new(None);

/// Has this called with each statement, on its thread, before it runs. `None` ends that. It MUST NOT write.
pub fn before_each(hook: Option<Hook>) {
    *HOOK.lock().unwrap_or_else(PoisonError::into_inner) = hook;
}

pub(crate) fn runs(sql: &str) {
    let hook = HOOK.lock().unwrap_or_else(PoisonError::into_inner).clone();
    hook.inspect(|hook| hook(sql));
}

/// Whether the change works.
pub fn change(sql: &'static str, values: &[&dyn ToSql]) -> bool {
    let change = || of_agent()?.write(|work| work.run(sql, params_from_iter(values)));
    change().is_ok()
}

/// The numbers of all rows, 0 where there is none.
pub fn numbers<const N: usize>(sql: &'static str, values: &[&dyn ToSql]) -> Vec<[i64; N]> {
    let mut rows = Vec::new();
    let mut read = || {
        of_agent()?.read(|work| {
            work.each(sql, params_from_iter(values), |row| {
                rows.push(std::array::from_fn(|column| {
                    crate::loose::integer(row, column)
                }));
                true
            })
        })
    };
    read().expect("a test can read the database");
    rows
}

/// The bytes of the first column.
pub fn bytes(sql: &'static str) -> Vec<Vec<u8>> {
    let mut rows = Vec::new();
    let mut read = || {
        of_agent()?.read(|work| {
            work.each(sql, [], |row| {
                rows.push(crate::loose::bytes(row, 0).unwrap_or_default().to_vec());
                true
            })
        })
    };
    read().expect("a test can read the database");
    rows
}

/// Runs these statements on the connection that writes, or in a file. What a `PRAGMA` sets there stays, and also a transaction can.
pub fn run(file: Option<&Path>, statements: &str) -> Result<(), String> {
    let run = || -> Result<(), Box<dyn Error>> {
        if let Some(file) = file {
            let file = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            return Ok(file.execute_batch(statements)?);
        }
        let meta = of_agent().map_err(|_| "it is not open")?;
        let done = meta
            .database
            .write(|writer| Ok(writer.connection().execute_batch(statements)));
        Ok(done.map_err(|_| "it is closed")??)
    };
    run().map_err(|error| error.to_string())
}

/// Copies what is committed to this file.
pub fn save(to: &Path) -> Result<(), Box<dyn Error>> {
    copy(&another()?, &mut Connection::open(to)?)
}

/// Fills the one in memory from such a file.
pub fn load(from: &Path) -> Result<(), Box<dyn Error>> {
    let mut bytes = fs::read(from)?;
    let header = bytes.get_mut(..100).ok_or("it is empty")?;
    // it says that it has a WAL, which nothing in memory can have
    header[18..20].fill(1);
    // The number of its changes. If it were the one that an open connection knows, that one would go on with its old pages.
    header[24..28].copy_from_slice(&(u32::MAX / 2).to_be_bytes());
    let loaded = from.with_extension("loaded");
    fs::write(&loaded, bytes)?;
    copy(&Connection::open(loaded)?, &mut another()?)
}

/// Whether the start of an Agent repairs a file with a mark, without the loss of a row. An SQLite of the system cannot.
pub fn is_repaired() -> Result<bool, Box<dyn Error>> {
    if cfg!(not(feature = "recover")) {
        return Ok(true);
    }
    let directory = env::temp_dir().join(format!("netdata-repair-{}", process::id()));
    fs::create_dir(&directory)?;
    let is_repaired = is_repaired_in(&directory);
    fs::remove_dir_all(&directory)?;
    is_repaired
}

fn is_repaired_in(directory: &Path) -> Result<bool, Box<dyn Error>> {
    let path = directory.join(NAME);
    let open = || {
        let turns = Box::leak(Box::<Turns>::default());
        Meta::open(Some(directory), turns).map_err(|trouble| trouble.to_string())
    };
    let is_whole = || -> rusqlite::Result<bool> {
        let file = Connection::open(&path)?;
        file.query_row("PRAGMA integrity_check", [], |row| {
            Ok(row.get::<_, String>(0)? == "ok")
        })
    };

    drop(open()?);
    let file = Connection::open(&path)?;
    file.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000)
         INSERT INTO alert_hash (hash_id, alarm) SELECT CAST(i AS BLOB), 'alert ' || i FROM n",
    )?;
    let (page, size): (u32, u32) = file.query_row(
        "SELECT rootpage, (SELECT page_size FROM pragma_page_size)
         FROM sqlite_schema WHERE type = 'index' AND tbl_name = 'alert_hash' LIMIT 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    file.close().map_err(|(_, error)| error)?;
    let mut file = fs::OpenOptions::new().write(true).open(&path)?;
    file.seek(SeekFrom::Start(u64::from(page - 1) * u64::from(size)))?;
    file.write_all(&[0xff; 100])?;
    drop(file);
    let was_whole = is_whole()?;

    fs::write(directory.join(RECOVER), "")?;
    drop(open()?);
    let rows: i64 = Connection::open(&path)?.query_row(
        "SELECT count(*) FROM alert_hash WHERE alarm = 'alert ' || CAST(hash_id AS TEXT)",
        [],
        |row| row.get(0),
    )?;
    Ok(!was_whole && is_whole()? && rows == 1000 && !directory.join(RECOVER).exists())
}

fn another() -> Result<Connection, Box<dyn Error>> {
    let meta = of_agent().map_err(|_| format!("{NAME} is not open"))?;
    Ok(Connection::open(meta.file().path())?)
}

fn copy(from: &Connection, to: &mut Connection) -> Result<(), Box<dyn Error>> {
    match Backup::new(from, to)?.step(-1)? {
        rusqlite::backup::StepResult::Done => Ok(()),
        other => Err(format!("{other:?}").into()),
    }
}
