// SPDX-License-Identifier: GPL-3.0-or-later
//! How the file gets ready: a damaged one is repaired or set aside, an older one gets what is new.
use super::{
    DELETE, RECOVER, repair,
    tables::{CLEAN_UP, TABLES, VERSION},
};
use crate::{
    connection::{File, Writer},
    failure::Failure,
    loose, told,
    work::Work,
};
use rusqlite::{Error, ErrorCode, ffi, params};
use std::{
    fmt::{self, Display, Formatter},
    fs,
    sync::Arc,
};

/// That of Netdata 2.0. The steps before it are not here.
const OLDEST: i64 = 18;

/// The last one that can open older files, for the user.
const BRIDGE: &str = "2.13";

/// The version that a step ends with, a table, its new column, and the type of that.
const STEPS: &[(i64, &str, &str, &str)] = &[
    (19, "alert_hash", "time_group_options", "text"),
    (20, "health_log", "kind", "INT"),
    (20, "alert_hash", "kind", "INT"),
];

/// Why the file cannot be used.
#[derive(Debug)]
pub(crate) enum Trouble {
    /// An older version of Netdata has to open it first. The file is as it was.
    TooOld { version: i64 },
    /// SQLite does not do it.
    Failed {
        /// Which part of the work, and which statement of it.
        what: String,
        error: Error,
        /// Of the system, 0 if it has nothing to do with it.
        os_error: i32,
        /// Whether the next start mends the file. `None`: it is not damaged.
        is_marked: Option<bool>,
    },
}

impl Trouble {
    pub(super) fn failure(&self) -> Failure {
        match self {
            Self::TooOld { .. } => Failure::Closed,
            Self::Failed { error, .. } => error.into(),
        }
    }

    fn of(writer: &Writer, what: String, error: Error) -> Self {
        // SQLite has it only after these two; after any other it is that of an earlier one
        let has_one = matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::CannotOpen | ErrorCode::SystemIoFailure)
        );
        let os_error = if has_one { writer.os_error() } else { 0 };
        Self::Failed {
            what,
            error,
            os_error,
            is_marked: None,
        }
    }

    pub(super) fn with_mark(mut self, mark: Option<bool>) -> Self {
        if let Self::Failed { is_marked, .. } = &mut self {
            *is_marked = mark;
        }
        self
    }

    pub(crate) fn is_too_old(&self) -> bool {
        matches!(self, Self::TooOld { .. })
    }

    /// As `errno` has it, 0 if the system has nothing to do with it.
    pub(crate) fn errno(&self) -> i32 {
        match self {
            // on Windows it is no `errno`; the text has it
            Self::Failed { os_error, .. } if !cfg!(windows) => *os_error,
            _ => 0,
        }
    }
}

/// As the reports of failed starts have it. They MUST NOT have a path or a value of the user.
impl Display for Trouble {
    fn fmt(&self, to: &mut Formatter<'_>) -> fmt::Result {
        let (what, error, os_error, is_marked) = match self {
            Self::TooOld { version } => {
                return write!(
                    to,
                    "netdata-meta.db is from a Netdata older than 2.0 (its version is {version}, the oldest that this one can use is \
                     {OLDEST}). Install Netdata {BRIDGE}, start it once, and then update to this version. Nothing was changed"
                );
            }
            Self::Failed {
                what,
                error,
                os_error,
                is_marked,
            } => (what, error, os_error, is_marked),
        };
        let extended = error.sqlite_extended_error_code();
        let extended = extended.unwrap_or(ffi::SQLITE_ERROR);
        let (code, meaning) = (extended & 0xff, ffi::code_to_str(extended));
        // SQLite uses Win32 there
        let system = if cfg!(windows) {
            "Windows error"
        } else {
            "OS errno"
        };
        write!(
            to,
            "{what} failed: SQLite rc {code}, extended {extended} ({meaning}), {system} {os_error}"
        )?;
        let mended = match code {
            ffi::SQLITE_NOTADB => "reset",
            _ => "recovery",
        };
        match is_marked {
            None => Ok(()),
            Some(true) => write!(to, "; {mended} requested for the next start"),
            Some(false) => write!(to, "; {mended} could not be requested"),
        }
    }
}

/// Does what the marks of the last run say, before the file is used. One that is too old stays as it is, with its marks.
pub(super) fn mend(file: &Arc<File>) {
    let path = file.path();
    let is_marked = [RECOVER, DELETE].map(|name| path.with_file_name(name).exists());
    if !is_marked.contains(&true) || matches!(look(file), Err(Trouble::TooOld { .. })) {
        return;
    }
    if fs::remove_file(path.with_file_name(RECOVER)).is_ok() {
        repair::repair(file);
    }
    if fs::remove_file(path.with_file_name(DELETE)).is_ok() {
        let to = path.with_file_name("netdata-meta.bad");
        let (path, to) = (path.display(), to.display());
        match fs::rename(file.path(), file.path().with_file_name("netdata-meta.bad")) {
            Ok(()) => told::warning(&format!("SQL: {path} was damaged and is {to} now.")),
            Err(error) => told::error(&format!(
                "SQL: {path} is damaged and cannot become {to}: {error}"
            )),
        }
    }
}

/// Opens it with all of its tables, and makes it when there is none.
pub(super) fn open(file: &Arc<File>) -> Result<Writer, Trouble> {
    let (mut writer, version) = look(file)?;
    let version = version.map_or(VERSION.into(), |version| upgrade(&mut writer, version));
    all(&writer, "meta_config", &Writer::settings(version, None))?;
    all(&writer, "meta_init", TABLES)?;
    all(&writer, "meta_cleanup", CLEAN_UP)?;
    if writer.write(drop_old_alert_tables).is_err() {
        told::error("Failed to drop unused ACLK tables");
    }
    Ok(writer)
}

/// Old Agents had tables for each node, with what Cloud was to get of its alerts. Without them the file is as good, so a failure is
/// none of the opening.
fn drop_old_alert_tables(work: &Work<'_>) -> Result<(), Failure> {
    let mut drops = Vec::new();
    // %w: as a name in double quotes
    work.each(
        "SELECT printf('DROP %s IF EXISTS \"%w\"', type, name) FROM sqlite_schema \
         WHERE name LIKE 'aclk_alert_%' AND type IN ('table', 'trigger', 'index')",
        [],
        |row| {
            drops.extend(loose::text(row, 0));
            true
        },
    )?;
    drops.iter().try_for_each(|sql| work.run_once(sql))
}

/// Opens it, and says of which version it is: `None` if there is nothing in it. Nothing in it changes, unless it is one that this
/// Agent can use.
pub(super) fn look(file: &Arc<File>) -> Result<(Writer, Option<i64>), Trouble> {
    let opened = file.try_write();
    let writer = opened.map_err(|error| Trouble::Failed {
        what: "meta_open".into(),
        os_error: file.os_error_of_opening(&error),
        is_marked: None,
        error,
    })?;
    let failed = |what: &str, error| Trouble::of(&writer, what.into(), error);

    // Closing a file with a log changes both, and a file that is too old stays as it is.
    let kept = writer.keep_log_at_end(true);
    kept.map_err(|error| failed("meta_open", error))?;
    let version = version(&writer.work()).map_err(|error| failed("meta_version", error))?;
    if let Some(version) = version
        && version < OLDEST
    {
        return Err(Trouble::TooOld { version });
    }
    let kept = writer.keep_log_at_end(false);
    kept.map_err(|error| failed("meta_open", error))?;
    Ok((writer, version))
}

/// `None`: there is nothing in the file.
fn version(work: &Work<'_>) -> Result<Option<i64>, Error> {
    let number = |sql| {
        let mut number = 0;
        work.try_each(sql, [], |row| {
            number = loose::integer(row, 0);
            true
        })?;
        Ok::<_, Error>(number)
    };
    let version = number("PRAGMA user_version")?;
    if version == 0 && number("SELECT count(*) FROM sqlite_schema WHERE type = 'table'")? == 0 {
        return Ok(None);
    }
    // The number is lost when a user makes the file again from its `.dump`, and in a repair without the first page. These columns came
    // with 18.
    let columns = "SELECT count(*) FROM pragma_table_info('alert_hash') WHERE name IN ('time_group_condition', 'dims_group', 'data_source')";
    if version == 0 && number(columns)? == 3 {
        return Ok(Some(OLDEST));
    }
    Ok(Some(version))
}

/// Returns which version it has then. When a step fails, the Agent works with the file as it is, and the next start tries again.
fn upgrade(writer: &mut Writer, version: i64) -> i64 {
    let mut version = version;
    while version < VERSION.into() {
        let next = version + 1;
        let step = writer.write(|work| {
            for &(_, table, column, kind) in STEPS.iter().filter(|step| step.0 == next) {
                if lacks(work, table, column)? {
                    work.run_once(&format!("ALTER TABLE {table} ADD {column} {kind}"))?;
                }
            }
            work.run_once(&format!("PRAGMA user_version={next}"))
        });
        if step.is_err() {
            told::error(&format!(
                "SQL: netdata-meta.db stays at version {version}: the step to version {next} failed"
            ));
            return version;
        }
        told::info(&format!("SQL: netdata-meta.db has version {next} now"));
        version = next;
    }
    VERSION.into()
}

/// Whether the table is there without this column.
fn lacks(work: &Work<'_>, table: &str, column: &str) -> Result<bool, Failure> {
    let (mut columns, mut has_it) = (0, false);
    work.each(
        "SELECT name = ? FROM pragma_table_info(?)",
        params![column, table],
        |row| {
            columns += 1;
            has_it |= loose::integer(row, 0) != 0;
            true
        },
    )?;
    Ok(columns > 0 && !has_it)
}

/// Runs them one by one, each in a transaction of its own.
fn all(writer: &Writer, what: &str, statements: &[impl AsRef<str>]) -> Result<(), Trouble> {
    let work = writer.work();
    for (number, sql) in statements.iter().map(AsRef::as_ref).enumerate() {
        work.try_once(sql).map_err(|error| {
            // the name of a setting, but not its value, which is of the user
            let name = sql.starts_with("PRAGMA").then(|| sql.split('=').next());
            let name = name
                .flatten()
                .map_or_else(|| format!("#{number}"), Into::into);
            Trouble::of(writer, format!("{what} {name}"), error)
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
