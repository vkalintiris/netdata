// SPDX-License-Identifier: GPL-3.0-or-later

//! Moves the configuration and the state out of a static installation. It copies them, so that the way back stays open,
//! and in two steps, so that the earlier Agent stops only for the second: see [`super::ahead`].

use super::ahead::{Ahead, Known};
use super::before::{Before, State};
use super::copy::{How, READ, Size, copy, give, measure};
use super::dir::{Dir, Kind, printable};
use super::{IDENTITY, STATE, STATIC};
use crate::commands::Failure;
use crate::files::{Places, room};
use crate::launcher::Account;
use crate::orphans::runs_as;
use crate::say;
use crate::service_lock::signal;
use crate::state::{open_trusted, refuse_own_group};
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

    fn measure(&self, from: &Dir, known: &Known) -> Result<Size> {
        measure(from, &self.from(), &|name| self.is_wanted(name), known).map_err(Failure::failed)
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
                    let old = format!("{}/{}", self.to, text(&name));
                    let new = rename_aside(&to, &name).map_err(|e| cannot_rename(&old, &e))?;
                    told(old, &new);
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
            return Err(is_occupied(self.to));
        }
        let new = rename_aside(&parent, &name).map_err(|e| cannot_rename(self.to, &e))?;
        told(self.to.to_owned(), &new);
        Ok(())
    }

    /// Copies what can be copied while the Agent runs.
    fn copy_ahead(&self, ahead: &mut Ahead, known: &mut Known) -> Result<()> {
        // It is small, and names of the user are mixed there with those of the package.
        if self.is_configuration() {
            return Ok(());
        }
        let Some(from) = self.source()? else {
            return Ok(());
        };
        let size = self.measure(&from, known)?;
        let to = self.destination()?;
        let what = (&*self.from(), &(|name: &CStr| self.is_wanted(name)) as _);
        copy(&from, &to, what, size.bytes, known, How::Ahead(ahead))
            .map_err(|e| self.has_failed(&to, e))?;
        // Otherwise the disk would do this when no Agent runs.
        to.sync()
            .map_err(|e| Failure::failed(format!("{}: {e}", self.to)))
    }

    fn copy(&self, account: &Account, known: &mut Known) -> Result<()> {
        let Some(from) = self.source()? else {
            return Ok(());
        };
        let error = |e: io::Error| Failure::failed(format!("{}: {e}", self.to));
        let size = self.measure(&from, known)?;
        let to = self.destination()?;
        let path = self.from();
        let how = match self.is_configuration() {
            true => How::Settings {
                is_trusted: is_trusted(&from, &path),
            },
            false => How::Completely,
        };
        let what = (&*path, &(|name: &CStr| self.is_wanted(name)) as _);
        let skipped =
            copy(&from, &to, what, size.bytes, known, how).map_err(|e| self.has_failed(&to, e))?;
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
        Ok(())
    }

    /// Otherwise a disk that is full stays full.
    fn has_failed(&self, to: &Dir, error: super::copy::Error) -> Failure {
        if !self.is_configuration() {
            let _ = to.clear();
        }
        Failure::failed(error)
    }
}

/// Whether only root can have put anything into the open directory.
fn is_trusted(directory: &Dir, path: &Path) -> bool {
    let id = |file: &fs::File| file.metadata().map(|meta| (meta.dev(), meta.ino())).ok();
    let real = fs::canonicalize(path).map_err(|e| e.to_string());
    let trusted = real.and_then(|real| open_trusted(&real));
    trusted.is_ok_and(|trusted| id(&trusted).is_some() && id(&trusted) == id(&directory.0))
}

/// What the copy would refuse, when the earlier Agent has stopped already.
pub fn check(account: &Account) -> Result<()> {
    for tree in &TREES {
        for path in [tree.from(), tree.to.into()] {
            let real = fs::canonicalize(&path).unwrap_or(path);
            // Whatever else is wrong with it, others say.
            if let Some(Ok(above)) = real.parent().map(fs::File::open) {
                refuse_own_group(&above, account)
                    .map_err(|e| Failure::refused(format!("{}: {e}", real.display())))?;
            }
        }
        let from = tree.from();
        let Some(directory) = tree.source()? else {
            continue;
        };
        if tree.is_configuration() && !is_trusted(&directory, &from) {
            for name in READ {
                check_names(&directory, name, &from.join(text(name)), true)?;
            }
        } else if tree.to == STATE
            && let Some(Kind::Directory) =
                directory.entry(c"registry").ok().flatten().map(|e| e.kind)
            && let Ok(registry) = directory.sub(c"registry")
        {
            let path = from.join(IDENTITY);
            let name = path.file_name().expect("it has a name");
            let name = crate::state::c_string(name).map_err(Failure::failed)?;
            check_names(&registry, &name, &path, false)?;
        }
    }
    Ok(())
}

/// A file of root with several names can be one from somewhere else, which the Agent must not get.
fn check_names(directory: &Dir, name: &CStr, path: &Path, may_be_public: bool) -> Result<()> {
    if !matches!(directory.entry(name), Ok(Some(entry)) if entry.kind == Kind::File) {
        return Ok(());
    }
    let Ok(meta) = directory.read(name).and_then(|file| file.metadata()) else {
        return Ok(());
    };
    let is_public = may_be_public && meta.mode() & 0o004 != 0;
    if meta.uid() != 0 || meta.nlink() == 1 || is_public {
        return Ok(());
    }
    let path = path.display();
    Err(Failure::refused(format!(
        "nothing was stopped, because '{path}' belongs to root and has more than one name, so it may be a file from somewhere else. If it is right, put a copy in its place: cp -p '{path}' '{path}.new' && mv '{path}.new' '{path}'"
    )))
}

/// The directories of the new installation that an administrator has put into the static one.
pub fn still_there() -> Vec<&'static str> {
    let Ok(root) = fs::canonicalize(STATIC) else {
        return Vec::new();
    };
    let is_there = |path: &&str| fs::canonicalize(path).is_ok_and(|real| real.starts_with(&root));
    TREES.iter().map(|tree| tree.to).filter(is_there).collect()
}

fn is_occupied(path: &str) -> Failure {
    Failure::refused(format!(
        "{path} has files of another installation, and cannot be renamed: move them away, then run 'nd-manager migrate'"
    ))
}

fn cannot_rename(path: &str, error: &io::Error) -> Failure {
    match error.raw_os_error() {
        // Something is mounted there. Or it is from a lower layer of an overlay, which refuses this for directories.
        Some(libc::EBUSY | libc::EXDEV) => is_occupied(path),
        _ => Failure::failed(format!("{path}: {error}")),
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
    /// Without what is known.
    pub fn measure(known: &Known) -> Result<Self> {
        let mut needs = BTreeMap::new();
        for tree in &TREES {
            let Some(from) = tree.source()? else {
                continue;
            };
            let size = tree.measure(&from, known)?;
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

/// The processes of the static Agent. Not those in containers, which have a program of their own.
pub fn static_agents() -> Vec<libc::pid_t> {
    let Ok(program) = fs::metadata(Path::new(STATIC).join(PROGRAM)) else {
        return Vec::new();
    };
    let is_it = |pid: &libc::pid_t| is_program(*pid, &program);
    crate::orphans::all_processes().filter(is_it).collect()
}

/// If its first thread has ended, only the others can tell. They can still write to a disk.
fn is_program(pid: libc::pid_t, program: &fs::Metadata) -> bool {
    let runs_it = |thread: &Path| match fs::metadata(thread.join("exe")) {
        Ok(exe) => Some((exe.dev(), exe.ino()) == (program.dev(), program.ino())),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            Some(has_its_name(thread) && has_its_user(pid))
        }
        Err(_) => None,
    };
    let process = PathBuf::from(format!("/proc/{pid}"));
    runs_it(&process).unwrap_or_else(|| {
        let threads = fs::read_dir(process.join("task")).into_iter().flatten();
        threads
            .flatten()
            .any(|thread| runs_it(&thread.path()) == Some(true))
    })
}

/// In a container without CAP_SYS_PTRACE, root cannot see what other users run. The script of the static installation starts
/// the program by this name.
fn has_its_name(process: &Path) -> bool {
    let line = fs::read(process.join("cmdline")).unwrap_or_default();
    let program = Path::new(STATIC).join(PROGRAM);
    line.split(|byte| *byte == 0).next() == Some(program.as_os_str().as_encoded_bytes())
}

/// Anybody can give a process that name, and would then keep the migration from its end. If the directory of the state does
/// not tell the user, the name is enough: two Agents would be worse.
fn has_its_user(pid: libc::pid_t) -> bool {
    match fs::metadata(Path::new(STATIC).join("var/lib/netdata")) {
        Ok(state) if state.uid() != 0 => runs_as(pid, state.uid()) || runs_as(pid, 0),
        _ => true,
    }
}

/// Its files must not change while they are copied. A service manager has stopped it, if there is one.
pub fn end_agent(patience: Duration) -> Result<()> {
    let Ok(program) = fs::metadata(Path::new(STATIC).join(PROGRAM)) else {
        return Ok(());
    };
    let give_up_at = Instant::now() + patience;
    let mut asked = Vec::new();
    loop {
        let running = static_agents();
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
                let is_same = || Ok(is_program(*pid, &program));
                let _ = signal(*pid, libc::SIGTERM, is_same);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Makes room in the places of the new installation. The earlier Agent does not use them.
pub fn make_room(before: &mut Before, places: &Places) -> Result<()> {
    if before.state == State::ToCopy {
        for tree in &TREES {
            if let Some(from) = tree.source()? {
                tree.set_aside(&from)?;
            }
        }
        // From here on, what is there is a copy.
        before.state = State::Copying;
        return before.save(places).map_err(Failure::failed);
    }
    // An earlier attempt left a part. The room that it takes would count as missing.
    for tree in TREES.iter().filter(|tree| !tree.is_configuration()) {
        if tree.source()?.is_some() {
            let cleared = tree.destination()?.clear();
            cleared.map_err(|e| Failure::failed(format!("{}: {e}", tree.to)))?;
        }
    }
    Ok(())
}

/// While the static Agent runs.
pub fn copy_ahead(known: &mut Known, rest: Duration) -> Result<()> {
    let mut ahead = Ahead::new(rest);
    for tree in &TREES {
        tree.copy_ahead(&mut ahead, known)?;
    }
    say!(
        "Copied {} MiB of the state while the earlier Agent runs",
        known.bytes() >> 20
    );
    Ok(())
}

/// The static Agent must have ended.
pub fn copy_rest(account: &Account, known: &mut Known) -> Result<()> {
    for tree in &TREES {
        tree.copy(account, known)?;
    }
    check_identity()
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

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn wait_for_a_signal(_: *mut libc::c_void) -> *mut libc::c_void {
        loop {
            // SAFETY: it has no memory effects.
            unsafe { libc::pause() };
        }
    }

    /// A process whose first thread has ended, as if a slow disk held the other one back after a signal.
    fn without_its_first_thread() -> libc::pid_t {
        // SAFETY: the child only calls the C library, and does not return.
        unsafe {
            let pid = libc::fork();
            assert!(pid >= 0);
            if pid == 0 {
                let mut thread = std::mem::zeroed();
                let (attributes, argument) = (std::ptr::null(), std::ptr::null_mut());
                if libc::pthread_create(&mut thread, attributes, wait_for_a_signal, argument) != 0 {
                    libc::_exit(1);
                }
                libc::syscall(libc::SYS_exit, 0);
            }
            pid
        }
    }

    #[test]
    fn it_runs_until_its_last_thread_ends() {
        let pid = without_its_first_thread();
        let give_up_at = Instant::now() + Duration::from_secs(20);
        let status = || fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        while !status().contains("State:\tZ") {
            assert!(Instant::now() < give_up_at, "{}", status());
            std::thread::sleep(Duration::from_millis(5));
        }
        let program = fs::metadata("/proc/self/exe").unwrap();
        assert!(is_program(pid, &program), "{}", status());
        assert!(!is_program(pid, &fs::metadata("/").unwrap()));
        // SAFETY: neither has memory effects, and the process is a child that nobody has collected.
        unsafe {
            assert_eq!(libc::kill(pid, libc::SIGKILL), 0);
            while is_program(pid, &program) {
                assert!(Instant::now() < give_up_at);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(status().contains("State:\tZ"));
            assert_eq!(libc::waitpid(pid, std::ptr::null_mut(), 0), pid);
        }
    }
}
