// SPDX-License-Identifier: GPL-3.0-or-later
//! The parts of [`nd_files`](crate) that Unix has: the walk to a path, and what root gives away to the user.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::ffi::{CStr, OsStr, OsString};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read as _};
use std::os::fd::{AsFd, AsRawFd as _, OwnedFd};
use std::os::unix::fs::{DirBuilderExt as _, FileTypeExt as _, OpenOptionsExt as _, fchown};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use nd_sys::unix::Pinned;
use nix::NixPath;
use nix::dir::{Dir, Type};
use nix::errno::Errno;
use nix::fcntl::{AT_FDCWD, AtFlags, OFlag, openat};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{UnixAddr, bind};
use nix::sys::stat::{FileStat, Mode, fstat, fstatat, stat};
use nix::unistd::{UnlinkatFlags, geteuid, unlinkat};

use crate::{Links, Owner, check_size, not_regular, read, refused};

/// Names are stored as they are.
pub fn name_on_disk(name: &str) -> Cow<'_, str> {
    Cow::Borrowed(name)
}

pub fn name_of_disk(name: &str) -> Cow<'_, str> {
    Cow::Borrowed(name)
}

/// As many as the kernel follows.
const MOST_LINKS: usize = 40;
/// Openings of an entry that changes meanwhile.
const TRIES: usize = 5;
/// The caches of the daemon have three levels. Each one takes two descriptors.
const MOST_LEVELS: usize = 64;
const MOST_PROBLEMS: usize = 20;

/// An output that the process was started with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stream {
    Output,
    Error,
}

/// What a well-known name in `/dev` means, whoever made a link to it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Known {
    Stream(Stream),
    Null,
}

const NULL: &str = "/dev/null";

const KNOWN: [(&str, Known); 7] = [
    ("/dev/stdout", Known::Stream(Stream::Output)),
    ("/dev/stderr", Known::Stream(Stream::Error)),
    ("/dev/fd/1", Known::Stream(Stream::Output)),
    ("/dev/fd/2", Known::Stream(Stream::Error)),
    ("/proc/self/fd/1", Known::Stream(Stream::Output)),
    ("/proc/self/fd/2", Known::Stream(Stream::Error)),
    (NULL, Known::Null),
];

/// What a path of a log leads to.
#[derive(Debug)]
pub enum Log {
    /// It is open already. Its file may be one that only root can open.
    Stream(Stream),
    File(File),
}

impl Owner {
    fn has(self, stat: &FileStat) -> bool {
        (stat.st_uid, stat.st_gid) == (self.uid, self.gid)
    }
}

/// The number of a device as the standard library has it. Its type differs between systems.
#[allow(clippy::unnecessary_cast)]
fn number(device: libc::dev_t) -> u64 {
    device as u64
}

fn is(stat: &FileStat, kind: libc::mode_t) -> bool {
    stat.st_mode & libc::S_IFMT == kind
}

fn known(path: &Path) -> Option<Known> {
    let found = KNOWN.iter().find(|(name, _)| Path::new(name) == path);
    found.map(|(_, known)| *known)
}

/// The last entry of a path, in its open directory.
struct Entry {
    dir: OwnedFd,
    name: OsString,
    /// For messages.
    path: PathBuf,
    /// `None` when there is no such entry.
    stat: Option<FileStat>,
    /// Nobody but root can replace anything on the way.
    root_alone: bool,
    /// The path itself is a link.
    linked: bool,
    /// Somebody else than root could have made a link that led here, and the directory is not of the user.
    astray: bool,
}

/// What is done when the last entry of a path is a link.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LastLink {
    Refuse,
    /// The owner of the link says nothing: earlier runs gave it away with the rest of a directory.
    Follow,
    /// It is one of others unless it belongs to root: the directory can have been the user's before it was root's.
    JudgeByOwner,
    /// As before, and every link on the way that root made is one of root, in whatever directory it is.
    RootMade,
}

enum Found {
    Known(Known),
    Entry(Box<Entry>),
}

/// Who decides what is in the directories of a path.
#[derive(Clone, Copy)]
struct Hands {
    /// Nobody but root can replace anything.
    root_alone: bool,
    /// They belong to root, and at most a group can write there besides.
    of_root: bool,
}

impl Hands {
    /// By the mode, and by what the mode does not show.
    fn on(dir: &Pinned, stat: &FileStat) -> Self {
        let hidden = dir.has_hidden_rights();
        let hands = Self::of(stat);
        Self {
            root_alone: hands.root_alone && !hidden,
            of_root: hands.of_root && !hidden,
        }
    }

    fn of(dir: &FileStat) -> Self {
        let root = dir.st_uid == 0;
        Self {
            root_alone: root && dir.st_mode & 0o022 == 0,
            of_root: root && dir.st_mode & 0o002 == 0,
        }
    }

    fn and(self, more: Self) -> Self {
        Self {
            root_alone: self.root_alone && more.root_alone,
            of_root: self.of_root && more.of_root,
        }
    }

    /// Whether root made a link, which has one name only. A member of the group can replace it by a link of their own,
    /// which is told by its owner, or by another link that root made in a directory that the member can write.
    fn made(self, link: &FileStat) -> bool {
        self.root_alone || self.of_root && is_of_root(link)
    }
}

/// Whether a link belongs to root and has one name only: others can move such a link, but not make one.
fn is_of_root(link: &FileStat) -> bool {
    link.st_uid == 0 && link.st_nlink == 1
}

/// The parts of a path in the order they are walked.
fn parts(path: &Path) -> impl DoubleEndedIterator<Item = OsString> {
    path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_owned()),
        Component::ParentDir => Some("..".into()),
        _ => None,
    })
}

fn root() -> io::Result<(OwnedFd, Hands)> {
    let (dir, stat) = Pinned::root()?;
    let hands = Hands::on(&dir, &stat);
    Ok((dir.into_directory()?, hands))
}

/// Walks to the last entry of a path. `user` is `None` for a daemon that stays root.
fn find(path: &Path, user: Option<u32>, last_link: LastLink) -> io::Result<Found> {
    let absolute = std::path::absolute(path)?;
    let mut rest: VecDeque<OsString> = parts(&absolute).collect();
    let mut shown = PathBuf::from("/");
    let (mut dir, mut hands) = root()?;
    let (mut linked, mut links) = (false, 0);
    // once a link of others was followed, nothing after it is for root alone
    let mut others = false;
    // nor after a link in a directory that others can write, also when it is trusted
    let mut links_for_root = true;
    let mut astray = false;
    let mut last_is_of_others = false;
    loop {
        let name = rest.pop_front().unwrap_or_else(|| ".".into());
        let last = rest.is_empty();
        let end = |dir, name: OsString, stat| {
            Found::Entry(Box::new(Entry {
                dir,
                path: shown.join(&name),
                name,
                stat,
                root_alone: hands.root_alone && links_for_root && !others,
                linked,
                astray: astray || last_is_of_others,
            }))
        };
        let (found, stat) = match Pinned::at(&dir, name.as_os_str()) {
            Ok(found) => found,
            Err(e) if last && e.kind() == io::ErrorKind::NotFound => {
                return Ok(end(dir, name, None));
            }
            Err(e) => return Err(e),
        };
        if is(&stat, libc::S_IFLNK) {
            if last && last_link == LastLink::Refuse {
                return Err(refused(format!(
                    "'{}' is a link. Remove it, or set another path",
                    shown.join(&name).display()
                )));
            }
            links += 1;
            if links > MOST_LINKS {
                return Err(Errno::ELOOP.into());
            }
            let target = found.read_link()?;
            links_for_root &= hands.root_alone;
            let trusted = last_link == LastLink::RootMade && is_of_root(&stat);
            let mut of_others = others || !(trusted || hands.made(&stat));
            if last {
                if let Some(known) = known(&target) {
                    return Ok(Found::Known(known));
                }
                linked = true;
                let judged = matches!(last_link, LastLink::JudgeByOwner | LastLink::RootMade);
                if judged && stat.st_uid != 0 {
                    of_others = true;
                }
                last_is_of_others |= of_others;
            }
            others |= of_others;
            astray = others;
            if target.is_absolute() {
                (dir, hands) = root()?;
                shown = PathBuf::from("/");
            }
            for part in parts(&target).rev() {
                rest.push_front(part);
            }
            continue;
        }
        if last {
            return Ok(end(dir, name, Some(stat)));
        }
        if !is(&stat, libc::S_IFDIR) {
            return Err(Errno::ENOTDIR.into());
        }
        hands = hands.and(Hands::on(&found, &stat));
        // what is in a directory of the user is the user's to decide, whatever led there
        astray = others && user != Some(stat.st_uid);
        shown.push(&name);
        dir = found.into_directory()?;
    }
}

/// Whether nobody but root decides what is at a path.
pub fn is_for_root_alone(path: &Path) -> bool {
    matches!(find(path, None, LastLink::Refuse), Ok(Found::Entry(entry)) if entry.root_alone)
}

/// Checks and opens an entry, or makes it to write to it. The check is done again on what is open.
fn open_entry(
    entry: &Entry,
    flags: OFlag,
    mode: libc::mode_t,
    check: impl Fn(Option<&FileStat>) -> io::Result<()>,
) -> io::Result<File> {
    check(entry.stat.as_ref())?;
    let mut flags =
        flags | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_NOCTTY | OFlag::O_CLOEXEC;
    if entry.stat.is_none() {
        flags |= OFlag::O_CREAT | OFlag::O_EXCL;
    }
    let mode = Mode::from_bits_truncate(mode);
    let file = openat(&entry.dir, entry.name.as_os_str(), flags, mode)?;
    check(Some(&fstat(&file)?))?;
    Ok(file.into())
}

/// Finds and opens again when the entry was made, removed or replaced in between.
fn persist<T>(path: &Path, open: impl Fn() -> io::Result<io::Result<T>>) -> io::Result<T> {
    for _ in 0..TRIES {
        match open()? {
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::ENOENT | libc::EEXIST | libc::ELOOP)
                ) => {}
            done => return done,
        }
    }
    Err(refused(format!(
        "'{}' changes while it is opened",
        path.display()
    )))
}

fn check_log(entry: &Entry, user: Option<u32>, stat: Option<&FileStat>) -> io::Result<()> {
    let shown = entry.path.display();
    let regular = stat.filter(|s| is(s, libc::S_IFREG));
    let of_user = regular.is_some_and(|s| match user {
        Some(user) => s.st_uid == user,
        // a name that the user made while the directory was the user's is not told from one that root made
        None => s.st_uid == 0 && entry.root_alone,
    });
    if entry.astray && !of_user {
        return Err(refused(format!(
            "a link that others than root can change leads to '{shown}', which is not a file of the user that the \
             daemon runs as. Set the path of the file itself in the section [logs] of netdata.conf, or give the file \
             to that user"
        )));
    }
    if entry.linked && stat.is_some_and(|s| is(s, libc::S_IFCHR) || is(s, libc::S_IFBLK)) {
        return Err(refused(format!(
            "a link leads to the device '{shown}'. Set the path of the device itself in the section [logs] of \
             netdata.conf"
        )));
    }
    if regular.is_some_and(|s| s.st_nlink > 1) && !of_user {
        return Err(refused(format!(
            "'{shown}' has several names (hard links) and belongs to somebody else. Remove it, and the daemon makes a \
             new file"
        )));
    }
    Ok(())
}

fn append_to(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .append(true)
        .create(true)
        .mode(0o664)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    nd_sys::unix::open_shared(|| options.open(path))
}

fn open_known(known: Known) -> io::Result<Log> {
    Ok(match known {
        Known::Stream(stream) => Log::Stream(stream),
        Known::Null => Log::File(append_to(Path::new(NULL))?),
    })
}

/// Opens a log file, without blocking.
pub fn open_log(path: &Path, user: Option<u32>) -> io::Result<Log> {
    if let Some(known) = known(path) {
        return open_known(known);
    }
    if geteuid().is_root() {
        return open_log_as_root(path, user.filter(|uid| *uid != 0));
    }
    match find(path, user, LastLink::Follow) {
        Ok(Found::Known(known)) => open_known(known),
        _ => append_to(path).map(Log::File),
    }
}

fn open_log_as_root(path: &Path, user: Option<u32>) -> io::Result<Log> {
    persist(path, || {
        Ok(match find(path, user, LastLink::JudgeByOwner)? {
            Found::Known(known) => open_known(known),
            Found::Entry(entry) => {
                let flags = OFlag::O_WRONLY | OFlag::O_APPEND;
                open_entry(&entry, flags, 0o664, |stat| check_log(&entry, user, stat))
                    .map(Log::File)
            }
        })
    })
}

/// Opens the pid file as root, and empties it: a regular file with one name, never through a link.
pub fn open_pid_file(path: &Path, user: Option<u32>) -> io::Result<File> {
    let user = user.filter(|uid| *uid != 0);
    let file = persist(path, || {
        let Found::Entry(entry) = find(path, user, LastLink::Refuse)? else {
            return Err(Errno::ELOOP.into());
        };
        let shown = entry.path.display();
        if entry.astray {
            return Err(refused(format!(
                "a link that others than root can change leads to '{shown}'. Set a path without that link"
            )));
        }
        Ok(open_entry(&entry, OFlag::O_WRONLY, 0o644, |stat| {
            if stat.is_none_or(|s| is(s, libc::S_IFREG) && s.st_nlink == 1) {
                return Ok(());
            }
            Err(refused(format!(
                "'{shown}' is not a regular file with one name. Remove it, and the daemon makes a new file"
            )))
        }))
    })?;
    file.set_len(0)?;
    Ok(file)
}

fn is_the_null_device(stat: &FileStat) -> bool {
    is(stat, libc::S_IFCHR) && nd_sys::unix::is_null_device(number(stat.st_rdev))
}

fn check_regular(stat: &FileStat) -> io::Result<()> {
    if is(stat, libc::S_IFREG) {
        return Ok(());
    }
    Err(not_regular())
}

/// Opens a regular file, or the null device, without waiting for anybody.
fn open_to_read(path: &Path) -> io::Result<(File, FileStat)> {
    let check = |stat: &FileStat| match is_the_null_device(stat) {
        true => Ok(()),
        false => check_regular(stat),
    };
    check(&stat(path)?)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    let stat = fstat(&file)?;
    check(&stat)?;
    Ok((file, stat))
}

/// What [`read`] reads.
pub(crate) fn open_config(path: &Path) -> io::Result<File> {
    open_to_read(path).map(|(file, _)| file)
}

pub fn open_regular(path: &Path, options: &OpenOptions, links: Links) -> io::Result<File> {
    let (found, flags) = match links {
        Links::Followed => (std::fs::metadata(path), 0),
        Links::Refused => (std::fs::symlink_metadata(path), libc::O_NOFOLLOW),
    };
    // what is no file is not even opened
    match found {
        Ok(found) if found.is_symlink() => return Err(refused("it is a link".to_owned())),
        Ok(found) if !found.is_file() => return Err(not_regular()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let file = options
        .clone()
        .custom_flags(flags | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

pub fn create_private_dir(path: &Path, mode: u32) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(mode).create(path)
}

/// [`read`] for the file that the administrator names on the command line, which may also be a pipe, as `<(...)` and
/// `/dev/stdin` are. A pipe that stays silent for `patience` is an error.
pub fn read_named(path: &Path, most: u64, patience: Duration) -> io::Result<Vec<u8>> {
    if !is(&stat(path)?, libc::S_IFIFO) {
        return read(path, most);
    }
    // without waiting for somebody who writes
    let mut pipe = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !is(&fstat(&pipe)?, libc::S_IFIFO) {
        return Err(refused("it changes while it is opened".to_owned()));
    }
    let timeout = PollTimeout::try_from(patience).unwrap_or(PollTimeout::MAX);
    let mut data = Vec::new();
    let mut part = [0; 4096];
    loop {
        match poll(&mut [PollFd::new(pipe.as_fd(), PollFlags::POLLIN)], timeout) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "nobody writes to this pipe",
                ));
            }
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e.into()),
        }
        let length = match pipe.read(&mut part) {
            Ok(0) => return Ok(data),
            Ok(length) => length,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        };
        data.extend_from_slice(part.get(..length).unwrap_or_default());
        check_size(&data, most)?;
    }
}

/// Opens the file with the identity of the node to read it. A wrong refusal would make another node of it, so a link of
/// root counts wherever it is: a directory that Kubernetes mounts from a secret has such links, and all may write there.
pub fn open_identity(path: &Path, user: Option<u32>) -> io::Result<File> {
    if geteuid().is_root() {
        return open_identity_as_root(path, user.filter(|uid| *uid != 0));
    }
    let (file, stat) = open_to_read(path)?;
    check_regular(&stat)?;
    Ok(file)
}

fn open_identity_as_root(path: &Path, user: Option<u32>) -> io::Result<File> {
    persist(path, || {
        let Found::Entry(entry) = find(path, user, LastLink::RootMade)? else {
            return Err(refused("it is a link to a device".to_owned()));
        };
        if entry.stat.is_none() {
            return Err(Errno::ENOENT.into());
        }
        Ok(open_entry(&entry, OFlag::O_RDONLY, 0, |stat| {
            stat.map_or(Ok(()), |stat| {
                check_regular(stat)?;
                check_astray(&entry, user, stat)
            })
        }))
    })
}

fn check_astray(entry: &Entry, user: Option<u32>, stat: &FileStat) -> io::Result<()> {
    if !entry.astray || user == Some(stat.st_uid) {
        return Ok(());
    }
    Err(refused(format!(
        "a link that others than root can change leads to '{}', which does not belong to the user that the daemon runs \
         as",
        entry.path.display()
    )))
}

/// Opens a directory of the daemon.
pub fn open_own_dir(path: &Path, user: Option<u32>) -> io::Result<OwnedFd> {
    if geteuid().is_root() {
        return open_own_dir_as_root(path, user.filter(|uid| *uid != 0));
    }
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    Ok(nix::fcntl::open(path, flags, Mode::empty())?)
}

fn open_own_dir_as_root(path: &Path, user: Option<u32>) -> io::Result<OwnedFd> {
    let Found::Entry(entry) = find(path, user, LastLink::JudgeByOwner)? else {
        return Err(Errno::ENOTDIR.into());
    };
    let (dir, stat) = open_dir(&entry.dir, entry.name.as_os_str())?;
    check_astray(&entry, user, &stat)?;
    Ok(dir)
}

/// Where a unix socket is to be made.
pub struct SocketPlace {
    /// Its directory and its name there. A directory whose meaning is for root alone to decide is not needed.
    dir: Option<OwnedFd>,
    path: PathBuf,
}

impl SocketPlace {
    /// Gives the socket its name.
    pub fn bind(&self, socket: impl AsFd) -> io::Result<()> {
        if let Some(dir) = &self.dir {
            return nd_sys::unix::bind_in(socket, dir, self.path.as_os_str());
        }
        let address = UnixAddr::new(self.path.as_path())?;
        Ok(bind(socket.as_fd().as_raw_fd(), &address)?)
    }

    /// Lets every user connect to the socket that was made here, whatever the umask is.
    pub fn open_to_all(&self) -> io::Result<()> {
        let dir = self.dir.as_ref().map_or(AT_FDCWD, OwnedFd::as_fd);
        let (socket, stat) = Pinned::at(dir, self.path.as_path())?;
        if !is(&stat, libc::S_IFSOCK) || stat.st_uid != geteuid().as_raw() {
            return Err(refused("the new socket was replaced".to_owned()));
        }
        socket.open_to_all()
    }
}

fn check_old_socket(path: &Path, is_socket: bool) -> io::Result<()> {
    if is_socket {
        return Ok(());
    }
    Err(refused(format!(
        "'{}' is there already and is not a socket. Remove it, or set another path",
        path.display()
    )))
}

/// Removes the socket that an earlier run left at a path, but nothing else, and tells where to make the new one. Where
/// others than root decide what the path means, that is a name in the open directory.
pub fn make_place_for_socket(path: &Path, user: Option<u32>) -> io::Result<SocketPlace> {
    if geteuid().is_root() {
        return make_place_as_root(path, user.filter(|uid| *uid != 0));
    }
    match std::fs::symlink_metadata(path) {
        Ok(old) => {
            check_old_socket(path, old.file_type().is_socket())?;
            std::fs::remove_file(path)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(SocketPlace {
        dir: None,
        path: path.to_owned(),
    })
}

fn make_place_as_root(path: &Path, user: Option<u32>) -> io::Result<SocketPlace> {
    let Found::Entry(entry) = find(path, user, LastLink::Refuse)? else {
        return Err(Errno::ELOOP.into());
    };
    if entry.astray {
        return Err(refused(format!(
            "a link that others than root can change leads to '{}'. Set a path without that link",
            entry.path.display()
        )));
    }
    if let Some(old) = &entry.stat {
        check_old_socket(&entry.path, is(old, libc::S_IFSOCK))?;
        let name = entry.name.as_os_str();
        match unlinkat(&entry.dir, name, UnlinkatFlags::NoRemoveDir) {
            Err(e) if e != Errno::ENOENT => return Err(e.into()),
            _ => {}
        }
    }
    Ok(if entry.root_alone {
        SocketPlace {
            dir: None,
            path: entry.path,
        }
    } else {
        SocketPlace {
            dir: Some(entry.dir),
            path: entry.name.into(),
        }
    })
}

fn check_gift(stat: &FileStat, owner: Owner) -> io::Result<()> {
    if stat.st_nlink > 1 && stat.st_uid != owner.uid && !is(stat, libc::S_IFDIR) {
        return Err(refused(
            "it has several names (hard links) and belongs to somebody else".to_owned(),
        ));
    }
    Ok(())
}

/// Gives an open file away, if it is a regular file: a terminal or a pipe stays whose it is.
pub fn give(file: impl AsFd, owner: Owner) -> io::Result<()> {
    let stat = fstat(&file)?;
    if !is(&stat, libc::S_IFREG) || owner.has(&stat) {
        return Ok(());
    }
    check_gift(&stat, owner)?;
    fchown(file, Some(owner.uid), Some(owner.gid))
}

/// What could not be given away: the first ones, and how many there are.
#[derive(Default)]
struct Problems {
    first: Vec<String>,
    all: usize,
}

impl Problems {
    fn add(&mut self, path: &Path, owner: Owner, why: &io::Error) {
        self.all += 1;
        if self.first.len() < MOST_PROBLEMS {
            let Owner { uid, gid } = owner;
            let shown = path.display();
            self.first
                .push(format!("'{shown}' is not given to {uid}:{gid}: {why}"));
        }
    }

    fn told(mut self, dir: &Path) -> Vec<String> {
        let more = self.all - self.first.len();
        if more > 0 {
            self.first.push(format!(
                "{more} more entries of '{}' are not given away",
                dir.display()
            ));
        }
        self.first
    }
}

struct Giving {
    owner: Owner,
    /// Also what is in its directories, and what is no file.
    recursive: bool,
    problems: Problems,
}

/// Gives a directory of the daemon to its user, with the files in it. The directory may be a link, usually to another
/// disk. Links in it are not followed, and given to any user but root. An entry whose owner is right already costs one call. Returns what is wrong.
pub fn give_dir(dir: &Path, owner: Owner, recursive: bool) -> Vec<String> {
    let mut giving = Giving {
        owner,
        recursive,
        problems: Problems::default(),
    };
    if let Err(e) = giving.start(dir) {
        giving.problems.add(dir, owner, &e);
    }
    giving.problems.told(dir)
}

fn open_dir<P: ?Sized + NixPath>(parent: impl AsFd, name: &P) -> io::Result<(OwnedFd, FileStat)> {
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let dir = openat(parent, name, flags, Mode::empty())?;
    let stat = fstat(&dir)?;
    Ok((dir, stat))
}

impl Giving {
    fn start(&mut self, path: &Path) -> io::Result<()> {
        let user = Some(self.owner.uid).filter(|uid| *uid != 0);
        let Found::Entry(entry) = find(path, user, LastLink::Follow)? else {
            return Err(Errno::ENOTDIR.into());
        };
        let (dir, stat) = open_dir(&entry.dir, entry.name.as_os_str())?;
        if entry.astray && user != Some(stat.st_uid) {
            if self.owner.has(&stat) {
                return Ok(());
            }
            return Err(refused(format!(
                "a link in a directory that others than root can write leads to '{}'",
                entry.path.display()
            )));
        }
        self.directory(dir, &stat, path, 0)
    }

    fn directory(
        &mut self,
        dir: OwnedFd,
        stat: &FileStat,
        path: &Path,
        level: usize,
    ) -> io::Result<()> {
        if !self.owner.has(stat) {
            fchown(&dir, Some(self.owner.uid), Some(self.owner.gid))?;
        }
        if level >= MOST_LEVELS {
            return Err(io::Error::other(
                "there are too many directories in each other",
            ));
        }
        for entry in Dir::from_fd(dir.try_clone()?)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            if let Err(e) = self.entry(&dir, name, entry.file_type(), path, level)
                // it is gone, as files of a cache may be
                && e.kind() != io::ErrorKind::NotFound
            {
                self.problems.add(&within(path, name), self.owner, &e);
            }
        }
        Ok(())
    }

    fn entry(
        &mut self,
        dir: &OwnedFd,
        name: &CStr,
        kind: Option<Type>,
        path: &Path,
        level: usize,
    ) -> io::Result<()> {
        if !self.recursive && kind.is_some_and(|kind| kind != Type::File) {
            return Ok(());
        }
        // most entries need only this one call
        if kind != Some(Type::Directory) {
            let stat = fstatat(dir, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
            let wanted = self.recursive || is(&stat, libc::S_IFREG);
            if !wanted || (self.owner.has(&stat) && !is(&stat, libc::S_IFDIR)) {
                return Ok(());
            }
            // root would trust it from then on
            if self.owner.uid == 0 && is(&stat, libc::S_IFLNK) {
                return Ok(());
            }
            if !is(&stat, libc::S_IFDIR) {
                return self.other(dir, name);
            }
        }
        let (inner, stat) = open_dir(dir, name)?;
        self.directory(inner, &stat, &within(path, name), level + 1)
    }

    /// Gives away what is no directory: exactly what is checked.
    fn other(&self, dir: &OwnedFd, name: &CStr) -> io::Result<()> {
        let (found, stat) = Pinned::at(dir, name)?;
        check_gift(&stat, self.owner)?;
        found.set_owner(self.owner.uid, self.owner.gid)
    }
}

/// The links in directories of the daemon that root did not make, down to the last level: root is not to use what is
/// there. Names of the standard streams are no such links. Where a link of root leads to a directory, that one is searched too.
#[derive(Default)]
struct Strangers {
    first: Vec<PathBuf>,
    all: usize,
    /// Device and inode.
    seen: HashSet<(u64, u64)>,
}

/// The first links in these directories that do not belong to root, and how many there are.
pub fn links_of_others<'a>(dirs: impl IntoIterator<Item = &'a Path>) -> (Vec<PathBuf>, usize) {
    let mut found = Strangers::default();
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    for path in dirs {
        if let Ok(dir) = nix::fcntl::open(path, flags, Mode::empty()) {
            found.search(dir, path, 0);
        }
    }
    (found.first, found.all)
}

impl Strangers {
    /// What cannot be read or is gone has nothing that the daemon could use.
    fn search(&mut self, dir: OwnedFd, path: &Path, level: usize) {
        let is_new =
            fstat(&dir).is_ok_and(|stat| self.seen.insert((number(stat.st_dev), stat.st_ino)));
        if !is_new || level > MOST_LEVELS {
            return;
        }
        let Ok(Ok(mut entries)) = dir.try_clone().map(Dir::from_fd) else {
            return;
        };
        for entry in entries.iter().flatten() {
            let name = entry.file_name();
            let is_file = entry
                .file_type()
                .is_some_and(|kind| !matches!(kind, Type::Directory | Type::Symlink));
            if is_file || name == c"." || name == c".." {
                continue;
            }
            let Ok((link, stat)) = Pinned::at(&dir, name) else {
                continue;
            };
            let is_link = is(&stat, libc::S_IFLNK);
            if is_link && stat.st_uid != 0 {
                // the images for containers have such logs
                if link.read_link().is_ok_and(|to| known(&to).is_some()) {
                    continue;
                }
                self.all += 1;
                if self.first.len() < MOST_PROBLEMS {
                    self.first.push(within(path, name));
                }
                continue;
            }
            if !is_link && !is(&stat, libc::S_IFDIR) {
                continue;
            }
            let mut flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
            if !is_link {
                flags |= OFlag::O_NOFOLLOW;
            }
            if let Ok(inner) = openat(&dir, name, flags, Mode::empty()) {
                self.search(inner, &within(path, name), level + 1);
            }
        }
    }
}

fn within(path: &Path, name: &CStr) -> PathBuf {
    use std::os::unix::ffi::OsStrExt as _;
    path.join(OsStr::from_bytes(name.to_bytes()))
}

#[cfg(test)]
mod tests;
