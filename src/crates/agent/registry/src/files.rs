// SPDX-License-Identifier: GPL-3.0-or-later
//! `registry.db` and `registry-log.db`.
//!
//! Both are lines of tab separated fields, numbers in fixed width hexadecimal. The database holds every
//! machine (`M`, then its `V` URLs), every person (`P`, then its `U` URLs) and one line of totals (`T`).
//! The log holds the accesses (`A`) and deletions (`D`) since the database was written.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nd_text::uuid::{self, Uuid};

use crate::Config;
use crate::store::{Change, Limits, LogEntry, Seen, Store, clean};

/// The data with the files that keep it.
pub(crate) struct Db {
    pub(crate) store: Store,
    pub(crate) limits: Limits,
    db_file: PathBuf,
    log_file: PathBuf,
    save_every: u64,
    /// `None` when the log cannot be written: then changes are not counted, so nothing asks for a save.
    log: Option<File>,
    /// A write failed: the log may end in part of a line.
    log_torn: bool,
    log_entries: u64,
    failures: u32,
    failed_at: i64,
}

impl Db {
    /// `registry_load()`.
    pub fn open(config: &Config) -> Self {
        for file in [&config.db_file, &config.log_file] {
            let Some(dir) = file.parent() else { continue };
            let mut builder = fs::DirBuilder::new();
            if let Err(e) = builder.recursive(true).mode(0o770).create(dir) {
                tracing::error!("REGISTRY: cannot create directory '{}': {e}", dir.display());
            }
        }

        let mut db = Self {
            store: Store::default(),
            limits: Limits {
                url: config.max_url_length,
                name: config.max_name_length,
            },
            db_file: config.db_file.clone(),
            log_file: config.log_file.clone(),
            save_every: config.save_every_entries,
            log: None,
            log_torn: false,
            log_entries: 0,
            failures: 0,
            failed_at: 0,
        };
        db.open_log();
        db.load();
        db.replay();
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        db.save_if_due(now.map_or(0, |d| d.as_secs() as i64));
        db
    }

    fn open_log(&mut self) {
        let options = &mut OpenOptions::new();
        let opened = open_regular(&self.log_file, options.read(true).append(true).create(true))
            .and_then(|mut file| {
                end_last_line(&mut file)?;
                Ok(file)
            });
        self.log = opened
            .inspect_err(|e| {
                tracing::error!(
                    "Cannot open registry log file '{}': {e}. Registry data will be lost in case of netdata or server crash.",
                    self.log_file.display()
                )
            })
            .ok();
    }

    /// Appends a change to the log, and rewrites the database when the log has grown enough.
    pub fn record(&mut self, entry: &LogEntry, now: i64) {
        let Some(log) = self.log.as_mut() else {
            return;
        };
        // tried again before every entry until it works, as the disk may still be full
        let ended = if self.log_torn {
            end_last_line(log)
        } else {
            Ok(())
        };
        // one write, so that a crash cannot leave another line in the middle of this one
        let written = ended.and_then(|()| log.write_all(log_line(entry).as_bytes()));
        self.log_torn = written.is_err();
        if let Err(e) = written {
            tracing::error!(
                "Registry: failed to save log: {e}. Registry data may be lost in case of abnormal restart."
            );
        }
        // counted even when it failed, so that the database gets saved
        self.log_entries += 1;
        self.save_if_due(now);
    }

    fn save_if_due(&mut self, now: i64) {
        if self.log_entries <= self.save_every {
            return;
        }
        // after a failure wait 1 minute, doubling up to 1 hour
        if self.failures > 0 {
            let wait = 60_i64.saturating_mul(1 << self.failures.min(7).saturating_sub(1));
            if now.saturating_sub(self.failed_at) < wait.min(3600) {
                return;
            }
        }
        match self.save() {
            Ok(()) => self.failures = 0,
            Err(e) => {
                tracing::error!(
                    "REGISTRY: cannot save registry db '{}': {e}",
                    self.db_file.display()
                );
                self.failures = self.failures.saturating_add(1);
                self.failed_at = now;
            }
        }
    }

    /// `registry_db_save()`: the new database replaces the old one in one rename, and the old one stays as
    /// `.old`. The log is emptied only when the new database is on disk.
    fn save(&mut self) -> io::Result<()> {
        let beside = |suffix: &str| {
            let mut name = self.db_file.clone().into_os_string();
            name.push(suffix);
            PathBuf::from(name)
        };
        let (tmp, old, old_tmp) = (beside(".tmp"), beside(".old"), beside(".old.tmp"));

        self.write_db(&tmp).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        remove_if_there(&old_tmp)?;
        match fs::hard_link(&self.db_file, &old_tmp) {
            Ok(()) => {
                fs::rename(&old_tmp, &old)?;
                // renaming onto another link of the same file leaves both names
                remove_if_there(&old_tmp)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        fs::rename(&tmp, &self.db_file)?;
        let dir = self.db_file.parent().filter(|d| !d.as_os_str().is_empty());
        File::open(dir.unwrap_or(Path::new(".")))?.sync_all()?;

        if self.log.take().is_some() {
            let options = &mut OpenOptions::new();
            if let Err(e) = open_regular(&self.log_file, options.write(true).create(true))
                .and_then(|f| f.set_len(0))
            {
                tracing::error!(
                    "Cannot truncate registry log '{}': {e}",
                    self.log_file.display()
                );
            }
            self.open_log();
        }
        self.log_entries = 0;
        Ok(())
    }

    fn write_db(&self, tmp: &Path) -> io::Result<()> {
        // a leftover of an earlier attempt is reused, anything but a plain file is refused
        let file = match fs::symlink_metadata(tmp) {
            Ok(m) if !m.is_file() => return Err(not_regular()),
            Ok(_) => {
                let file = OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(tmp)?;
                if !file.metadata()?.is_file() {
                    return Err(not_regular());
                }
                file.set_len(0)?;
                file
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                OpenOptions::new().write(true).create_new(true).open(tmp)?
            }
            Err(e) => return Err(e),
        };
        let mut out = BufWriter::new(file);
        write_store(&self.store, &mut out)?;
        out.into_inner()?.sync_all()
    }

    /// `registry_db_load()`.
    fn load(&mut self) {
        let file = match open_regular(&self.db_file, OpenOptions::new().read(true)) {
            Ok(file) => file,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    tracing::error!(
                        "REGISTRY: cannot open registry file '{}': {e}",
                        self.db_file.display()
                    );
                }
                return;
            }
        };
        let mut loader = Loader {
            store: &mut self.store,
            name_limit: self.limits.name,
            person: None,
            machine: None,
        };
        for_each_line(
            file,
            &self.db_file,
            longest_line(self.limits),
            |number, line| {
                if loader.line(line).is_none() {
                    tracing::error!(
                        "REGISTRY: ignoring line {number} of '{}': it is wrong (len = {}).",
                        self.db_file.display(),
                        line.len()
                    );
                }
            },
        );
        self.store.loaded();
    }

    /// `registry_log_load()`: applies the changes made since the database was written.
    fn replay(&mut self) {
        let file = match open_regular(&self.log_file, OpenOptions::new().read(true)) {
            Ok(file) => file,
            Err(e) => {
                tracing::error!(
                    "Registry: cannot open registry file '{}': {e}",
                    self.log_file.display()
                );
                return;
            }
        };
        let limit = longest_line(self.limits);
        for_each_line(file, &self.log_file, limit, |number, line| {
            if replay_line(&mut self.store, self.limits, line).is_none() {
                tracing::error!(
                    "Registry: log line {number} is wrong (len = {}).",
                    line.len()
                );
                return;
            }
            self.log_entries += 1;
        });
    }
}

fn log_line(e: &LogEntry) -> String {
    let (action, name) = match &e.change {
        Change::Access { name } => ('A', name),
        Change::Delete { url } => ('D', url),
    };
    format!(
        "{action}\t{:08x}\t{}\t{}\t{name}\t{}\n",
        e.time,
        uuid::unparse_lower(&e.person),
        uuid::unparse_lower(&e.machine),
        e.url
    )
}

/// `None` when the line is not an entry of the log.
fn replay_line(store: &mut Store, limits: Limits, line: &str) -> Option<()> {
    let mut fields = line.splitn(6, '\t');
    let action = fields.next()?;
    let when = hex(fields.next()?)?;
    let person = uuid::parse(fields.next()?)?;
    let machine = uuid::parse(fields.next()?);
    let name = fields.next()?;
    let url = fields.next()?;
    if !matches!(action, "A" | "D") {
        return None;
    }

    // the log names the person the change was made for, known to the database or not
    store.person(person, Seen::new(when));
    // an entry that no longer applies is not a wrong line
    if let Some(machine) = machine {
        if action == "A" {
            store.access(Some(person), machine, url, name, when, limits);
        } else {
            let _ = store.delete(person, machine, url, name, limits);
        }
    }
    Some(())
}

/// The state of reading a database: `U` lines belong to the last person, `V` lines to the last machine.
struct Loader<'a> {
    store: &'a mut Store,
    name_limit: usize,
    person: Option<Uuid>,
    machine: Option<Uuid>,
}

impl Loader<'_> {
    /// `None` when the line is wrong: it is skipped, and so are the URLs of a wrong `M` or `P`.
    fn line(&mut self, line: &str) -> Option<()> {
        let mut fields = line.split('\t');
        match fields.next()? {
            "M" => {
                (self.person, self.machine) = (None, None);
                let seen = seen(&mut fields)?;
                let guid = uuid::parse(fields.next()?)?;
                self.store.machine(guid, seen);
                self.machine = Some(guid);
            }
            "P" => {
                (self.person, self.machine) = (None, None);
                let seen = seen(&mut fields)?;
                let guid = uuid::parse(fields.next()?)?;
                self.store.person(guid, seen);
                self.person = Some(guid);
            }
            "V" => {
                let seen = seen(&mut fields)?;
                let _flags = fields.next()?;
                let url = fields.next().filter(|u| valid_url(u))?;
                self.store.add_machine_url(self.machine?, url, seen);
            }
            "U" => {
                let seen = seen(&mut fields)?;
                let _flags = fields.next()?;
                let machine = uuid::parse(fields.next()?)?;
                let name = clean(fields.next()?, self.name_limit);
                let url = fields.next().filter(|u| valid_url(u))?;
                let person = self.person?;
                // a database that lost the machine's own lines gets them back
                self.store.add_machine_url(machine, url, seen);
                self.store.add_person_url(person, url, &name, machine, seen);
            }
            // the other totals are what the lines above add up to
            "T" => self.store.usages = u64::from_str_radix(fields.nth(2)?, 16).ok()?,
            _ => return None,
        }
        Some(())
    }
}

/// The three numbers that follow the type of a line.
fn seen<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Option<Seen> {
    Some(Seen {
        first: hex(fields.next()?)?,
        last: hex(fields.next()?)?,
        usages: hex(fields.next()?)?,
    })
}

fn hex(field: &str) -> Option<u32> {
    u32::from_str_radix(field, 16).ok()
}

/// `registry_is_valid_url()`.
pub(crate) fn valid_url(url: &str) -> bool {
    url.starts_with(['h', '*'])
}

fn write_store(store: &Store, out: &mut impl Write) -> io::Result<()> {
    let head = |s: &Seen| format!("{:08x}\t{:08x}\t{:08x}", s.first, s.last, s.usages);
    let (mut persons_urls, mut machines_urls) = (0, 0);

    for (guid, machine) in &store.machines {
        let guid = uuid::unparse_lower(guid);
        writeln!(out, "M\t{}\t{guid}", head(&machine.seen))?;
        for (url, seen) in machine.urls.iter().rev() {
            machines_urls += 1;
            writeln!(out, "V\t{}\t00\t{url}", head(seen))?;
        }
    }
    for (guid, person) in &store.persons {
        let guid = uuid::unparse_lower(guid);
        writeln!(out, "P\t{}\t{guid}", head(&person.seen))?;
        for (url, u) in person.urls.iter().rev() {
            persons_urls += 1;
            let machine = uuid::unparse_lower(&u.machine);
            writeln!(
                out,
                "U\t{}\t00\t{machine}\t{}\t{url}",
                head(&u.seen),
                u.name
            )?;
        }
    }
    writeln!(
        out,
        "T\t{:016x}\t{:016x}\t{:016x}\t{:016x}\t{persons_urls:016x}\t{machines_urls:016x}",
        store.persons.len(),
        store.machines.len(),
        store.usages,
        0
    )
}

/// The longest line of names and URLs of these limits. C reads pieces of 4095 bytes.
fn longest_line(limits: Limits) -> u64 {
    let longest = limits.url.saturating_add(limits.name) as u64;
    longest.saturating_add(256).max(4095)
}

/// Calls `f` with each line without its newline. One longer than `limit` comes in pieces, which bounds
/// what a damaged file can make the reader allocate.
fn for_each_line(file: File, path: &Path, limit: u64, mut f: impl FnMut(usize, &str)) {
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    for number in 1.. {
        buf.clear();
        match (&mut reader).take(limit).read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                tracing::error!("REGISTRY: cannot read '{}': {e}", path.display());
                break;
            }
        }
        // C cuts names at a number of bytes, which can split a character
        let line = String::from_utf8_lossy(&buf);
        f(number, line.trim_end_matches('\n'));
    }
}

/// Opens only plain files: a FIFO or a device in the place of a registry file would block or never end
/// (`registry_fopen_regular()`).
fn open_regular(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    match fs::metadata(path) {
        Ok(m) if !m.is_file() => return Err(not_regular()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let file = options.custom_flags(libc::O_NONBLOCK).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

/// A crash or a full disk can leave half a line: the next entry must not continue it.
fn end_last_line(file: &mut File) -> io::Result<()> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    if last != *b"\n" {
        file.write_all(b"\n")?;
    }
    Ok(())
}

fn not_regular() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a regular file")
}

fn remove_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_does_not_continue_a_failed_write() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = Db::open(&Config::new(dir.path()));
        let log = dir.path().join("registry-log.db");
        let entry = LogEntry {
            change: Change::Access { name: "n".into() },
            time: 1,
            person: [1; 16],
            machine: [2; 16],
            url: "http://x".into(),
        };

        // a write that fails after a part of the line is on disk
        fs::write(&log, "A\t0000")?;
        db.log = Some(File::open(&log)?);
        db.record(&entry, 0);
        db.log = Some(OpenOptions::new().read(true).append(true).open(&log)?);
        db.record(&entry, 0);
        db.record(&entry, 0);

        let line = log_line(&entry);
        assert_eq!(fs::read_to_string(&log)?, format!("A\t0000\n{line}{line}"));
        Ok(())
    }
}
