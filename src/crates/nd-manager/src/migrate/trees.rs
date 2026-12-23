// SPDX-License-Identifier: GPL-3.0-or-later

//! Moves the configuration and the state out of a static installation. It copies them, so that the way back stays open.

use super::before::{Before, State};
use super::copy::{Size, copy, give, measure};
use super::dir::{Dir, Kind, printable};
use super::{IDENTITY, STATE, STATIC};
use crate::commands::Failure;
use crate::files::{Places, room};
use crate::launcher::Account;
use crate::say;
use crate::service_lock::signal;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Failure>;

struct Tree {
    to: &'static str,
    /// Of a directory for the Agent, as in tmpfiles.conf. None for the configuration, which keeps its own.
    mode: Option<u32>,
}

const TREES: [Tree; 4] = [
    Tree {
        to: super::CONFIG,
        mode: None,
    },
    Tree {
        to: STATE,
        mode: Some(0o770),
    },
    Tree {
        to: "/var/cache/netdata",
        mode: Some(0o755),
    },
    Tree {
        to: "/var/log/netdata",
        mode: Some(0o755),
    },
];

/// The package has these itself, or no release needs them.
const NOT_OF_THE_USER: [&CStr; 4] = [c".environment", c".install-type", c"edit-config", c"orig"];
/// The program of the Agent. What users start is a script.
const PROGRAM: &str = "bin/srv/netdata";
/// Nobody else writes much to these disks, but some.
const MARGIN: u64 = 32 << 20;

impl Tree {
    fn from(&self) -> PathBuf {
        Path::new(STATIC).join(self.to.trim_start_matches('/'))
    }

    fn is_configuration(&self) -> bool {
        self.mode.is_none()
    }

    fn is_wanted(&self, name: &CStr) -> bool {
        !(self.is_configuration() && NOT_OF_THE_USER.contains(&name))
    }

    /// None if there is nothing to copy: it is missing, or an administrator made both the same.
    fn source(&self) -> Result<Option<Dir>> {
        let from = self.from();
        if let Err(e) = from.symlink_metadata()
            && e.kind() == ErrorKind::NotFound
        {
            return Ok(None);
        }
        let dir = Dir::open(&from).map_err(Failure::failed)?;
        let id = |meta: fs::Metadata| (meta.dev(), meta.ino());
        let there = fs::metadata(self.to).ok().map(id);
        let here = dir.0.metadata().map_err(Failure::failed).map(id)?;
        if there == Some(here) {
            return Ok(None);
        }
        let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let (from, to) = (real(&from), real(Path::new(self.to)));
        if from.starts_with(&to) || to.starts_with(&from) {
            return Err(Failure::refused(format!(
                "cannot copy {} to {}, because one is in the other: move one of them",
                from.display(),
                to.display()
            )));
        }
        Ok(Some(dir))
    }

    fn measure(&self, from: &Dir) -> Result<Size> {
        measure(from, &self.from(), &|name| self.is_wanted(name)).map_err(Failure::failed)
    }

    fn destination(&self) -> Result<Dir> {
        let path = Path::new(self.to);
        if let Err(e) = path.symlink_metadata()
            && e.kind() == ErrorKind::NotFound
        {
            let (parent, name) = Dir::parent(path).map_err(Failure::failed)?;
            let made = parent.make_dir(&name);
            made.map_err(|e| Failure::failed(format!("{}: {e}", self.to)))?;
        }
        Dir::open(path).map_err(Failure::failed)
    }

    /// Something was here before, perhaps from packages that were removed long ago. It is not mixed with the state of
    /// another Agent, and nobody but the administrator can say whether it is of use.
    fn set_aside(&self, from: &Dir) -> Result<()> {
        let error = |e: io::Error| Failure::failed(format!("{}: {e}", self.to));
        let to = self.destination()?;
        let told = |old: String, new: &CStr| {
            say!(
                "Renamed {old} to '{}', to make room for that of the static installation",
                text(new)
            );
        };
        if self.is_configuration() {
            for name in from.names().map_err(error)? {
                if self.is_wanted(&name) && has_files(&to, &name).map_err(error)? {
                    let new = rename_aside(&to, &name).map_err(error)?;
                    told(format!("{}/{}", self.to, text(&name)), &new);
                }
            }
            return Ok(());
        }
        let mut has_any = false;
        for name in to.names().map_err(error)? {
            has_any |= has_files(&to, &name).map_err(error)?;
        }
        if !has_any {
            return Ok(());
        }
        let (parent, name) = Dir::parent(Path::new(self.to)).map_err(Failure::failed)?;
        let entry = parent.entry(&name).map_err(error)?;
        if entry.is_none_or(|entry| entry.kind != Kind::Directory) {
            return Err(self.is_occupied());
        }
        match rename_aside(&parent, &name) {
            Ok(new) => told(self.to.to_owned(), &new),
            // Something is mounted there.
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) => return Err(self.is_occupied()),
            Err(e) => return Err(error(e)),
        }
        Ok(())
    }

    fn is_occupied(&self) -> Failure {
        Failure::refused(format!(
            "{} has files of another installation, and cannot be renamed: move them away, then run 'nd-manager migrate'",
            self.to
        ))
    }

    /// Returns whether there was anything to copy.
    fn copy(&self, account: &Account) -> Result<bool> {
        let Some(from) = self.source()? else {
            return Ok(false);
        };
        let error = |e: io::Error| Failure::failed(format!("{}: {e}", self.to));
        let size = self.measure(&from)?;
        let to = self.destination()?;
        let path = self.from();
        let copied = copy(&from, &to, &path, &|name| self.is_wanted(name), size.bytes);
        let skipped = copied.map_err(|e| {
            // Otherwise a disk that is full stays full.
            if !self.is_configuration() {
                let _ = to.clear();
            }
            Failure::failed(e)
        })?;
        if self.is_configuration() {
            for path in &skipped {
                say!("Did not copy {}: it is not a file", super::dir::shown(path));
            }
        }
        match self.mode {
            Some(mode) => give(&to, account.uid, account.gid, mode),
            None => {
                let meta = from.0.metadata().map_err(error)?;
                give(&to, meta.uid(), meta.gid(), meta.mode() & 0o777)
            }
        }
        .map_err(error)?;
        to.sync().map_err(error)?;
        say!("Copied {} to {}", path.display(), self.to);
        Ok(true)
    }
}

fn text(name: &CStr) -> String {
    printable(name.to_bytes())
}

/// Whether there is anything but empty directories.
fn has_files(dir: &Dir, name: &CStr) -> io::Result<bool> {
    match dir.entry(name)? {
        None => Ok(false),
        Some(entry) if entry.kind == Kind::Directory => {
            let below = dir.sub(name)?;
            for name in below.names()? {
                if has_files(&below, &name)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Some(_) => Ok(true),
    }
}

/// Never over something else.
fn rename_aside(dir: &Dir, name: &CStr) -> io::Result<CString> {
    let new = dir.free_name(name, ".before-migration")?;
    dir.rename(name, &new)?;
    Ok(new)
}

/// How much room the copies need, by file system.
pub struct Needs(BTreeMap<u64, (PathBuf, Size)>);

impl Needs {
    pub fn measure() -> Result<Self> {
        let mut needs = BTreeMap::new();
        for tree in &TREES {
            let Some(from) = tree.source()? else {
                continue;
            };
            let size = tree.measure(&from)?;
            let path = existing(Path::new(tree.to));
            let disk = device(&path)?;
            let (_, sum) = needs.entry(disk).or_insert_with(|| (path, Size::default()));
            sum.add(size);
        }
        Ok(Needs(needs))
    }

    /// The bytes that must be left on the disk of the releases.
    pub fn beside(&self, places: &Places) -> Result<u64> {
        let disk = device(&existing(&places.state))?;
        Ok(self.0.get(&disk).map_or(0, |(_, size)| size.bytes + MARGIN))
    }

    pub fn check(&self) -> Result<()> {
        for (path, size) in self.0.values() {
            let room = room(path).map_err(Failure::failed)?;
            let needed = size.bytes + MARGIN;
            if room.bytes < needed {
                let megabytes = |bytes: u64| bytes.div_ceil(1 << 20);
                return Err(Failure::failed(format!(
                    "the state of the static installation needs {} MiB on the disk of {}, and {} MiB are free: make room. Until then the earlier Agent goes on",
                    megabytes(needed),
                    path.display(),
                    megabytes(room.bytes)
                )));
            }
            if room.files.is_some_and(|files| files < size.entries) {
                return Err(Failure::failed(format!(
                    "the state of the static installation has {} files, and the disk of {} has no room for as many: delete some. Until then the earlier Agent goes on",
                    size.entries,
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

/// The directory itself, or the first above it that exists.
fn existing(path: &Path) -> PathBuf {
    let mut path = path;
    while let (false, Some(parent)) = (path.exists(), path.parent()) {
        path = parent;
    }
    path.to_owned()
}

fn device(path: &Path) -> Result<u64> {
    let meta = fs::metadata(path);
    meta.map(|meta| meta.dev())
        .map_err(|e| Failure::failed(format!("{}: {e}", path.display())))
}

/// Its files must not change while they are copied. A service manager has stopped it, if there is one.
pub fn end_agent(patience: Duration) -> Result<()> {
    let Ok(program) = fs::metadata(Path::new(STATIC).join(PROGRAM)) else {
        return Ok(());
    };
    let is_it = |pid: libc::pid_t| {
        let exe = fs::metadata(format!("/proc/{pid}/exe"));
        exe.is_ok_and(|exe| (exe.dev(), exe.ino()) == (program.dev(), program.ino()))
    };
    let give_up_at = Instant::now() + patience;
    let mut asked = Vec::new();
    loop {
        let running: Vec<_> = crate::orphans::all_processes()
            .filter(|pid| is_it(*pid))
            .collect();
        let Some(first) = running.first() else {
            return Ok(());
        };
        if Instant::now() >= give_up_at {
            return Err(Failure::failed(format!(
                "the Agent of the static installation does not stop: end process {first}"
            )));
        }
        for pid in &running {
            if !asked.contains(pid) {
                asked.push(*pid);
                say!("Stopping the Agent of the static installation, process {pid}");
                let _ = signal(*pid, libc::SIGTERM, || Ok(is_it(*pid)));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The static Agent must have ended. `finish` corrects what was copied before anybody can use it.
pub fn move_out(
    before: &mut Before,
    places: &Places,
    account: &Account,
    finish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if before.state == State::ToCopy {
        for tree in &TREES {
            if let Some(from) = tree.source()? {
                tree.set_aside(&from)?;
            }
        }
        // From here on, what is there is a copy.
        before.state = State::Copying;
        before.save(places).map_err(Failure::failed)?;
    }
    for tree in &TREES {
        tree.copy(account)?;
    }
    check_identity()?;
    finish()?;
    before.state = State::Copied;
    before.save(places).map_err(Failure::failed)
}

/// Without it, the system would be a new one for Netdata Cloud and for its parents.
fn check_identity() -> Result<()> {
    let identity = |root: &str| {
        let path = Path::new(root).join(STATE.trim_start_matches('/'));
        let path = path.join(IDENTITY);
        read_identity(&path).map_err(|e| Failure::failed(format!("{}: {e}", path.display())))
    };
    let (old, new) = (identity(STATIC)?, identity("/")?);
    if old.is_some() && old != new {
        return Err(Failure::failed(format!(
            "the identity in {STATE}/{IDENTITY} is not that of {STATIC}: look for a process that changes one of them"
        )));
    }
    Ok(())
}

fn read_identity(path: &Path) -> std::result::Result<Option<Vec<u8>>, String> {
    let directory = path.parent().expect("it is a file in a directory");
    let Some(state) = directory.parent().filter(|state| state.exists()) else {
        return Ok(None);
    };
    let registry = c"registry";
    let state = Dir::open(state)?;
    if state.entry(registry).map_err(|e| e.to_string())?.is_none() {
        return Ok(None);
    }
    let name = crate::state::c_string(path.file_name().expect("it has a name"))?;
    let read = || {
        let registry = state.sub(registry)?;
        if registry.entry(&name)?.is_none() {
            return Ok(None);
        }
        let mut data = Vec::new();
        registry.read(&name)?.take(1024).read_to_end(&mut data)?;
        Ok(Some(data))
    };
    read().map_err(|e: io::Error| e.to_string())
}
