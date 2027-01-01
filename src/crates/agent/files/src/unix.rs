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
mod tests {
    use std::fs;
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, lchown, symlink};

    use nix::sys::socket::{AddressFamily, SockFlag, SockType, socket};

    use super::*;

    fn unix_socket() -> OwnedFd {
        socket(
            AddressFamily::Unix,
            SockType::Stream,
            SockFlag::empty(),
            None,
        )
        .unwrap()
    }

    /// A directory with everything in it of one user. As root that is somebody else, as the rules know root.
    struct Place {
        dir: tempfile::TempDir,
        user: Owner,
    }

    impl Place {
        /// `None`, with a line that says so, for a root that knows no other user: in a user namespace with one user.
        fn new() -> Option<Self> {
            let dir = tempfile::tempdir().unwrap();
            let meta = dir.path().metadata().unwrap();
            let id = |id: u32| if id == 0 { 12345 } else { id };
            // on BSD a new directory has the group of the one that it is in
            let user = Owner {
                uid: id(meta.uid()),
                gid: id(nix::unistd::getegid().as_raw()),
            };
            if let Err(e) = lchown(dir.path(), Some(user.uid), Some(user.gid)) {
                assert_eq!(e.raw_os_error(), Some(libc::EINVAL), "{e}");
                eprintln!("SKIPPED: there is no user {} here", user.uid);
                return None;
            }
            Some(Self { dir, user })
        }

        fn at(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn own(&self, name: &str) {
            // no change for a user that is not root
            lchown(self.at(name), Some(self.user.uid), Some(self.user.gid)).unwrap();
        }

        fn file(&self, name: &str, text: &str) {
            fs::write(self.at(name), text).unwrap();
            self.own(name);
        }

        fn dir(&self, name: &str) {
            fs::create_dir(self.at(name)).unwrap();
            self.own(name);
        }

        fn link(&self, target: impl AsRef<Path>, name: &str) {
            symlink(target, self.at(name)).unwrap();
            self.own(name);
        }

        fn text(&self, name: &str) -> String {
            fs::read_to_string(self.at(name)).unwrap()
        }

        /// For whom the files here are those of somebody else.
        fn other(&self) -> Owner {
            Owner {
                uid: self.user.uid + 1,
                gid: self.user.gid,
            }
        }

        fn log(&self, name: &str, user: Owner) -> io::Result<File> {
            open_log_as_root(&self.at(name), Some(user.uid)).map(|log| match log {
                Log::File(file) => file,
                Log::Stream(stream) => panic!("{stream:?}"),
            })
        }

        fn pid(&self, name: &str, user: Owner) -> io::Result<File> {
            open_pid_file(&self.at(name), Some(user.uid))
        }
    }

    fn why<T>(result: io::Result<T>) -> String {
        match result {
            Ok(_) => "it was opened".to_owned(),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn a_log_is_made_or_continued() {
        let Some(place) = Place::new() else { return };
        for user in [place.user, place.other()] {
            place
                .log("a.log", user)
                .unwrap()
                .write_all(b"line\n")
                .unwrap();
        }
        assert_eq!(place.text("a.log"), "line\nline\n");
        assert!(place.log("none/a.log", place.user).is_err());
        assert!(place.log("", place.user).is_err());
    }

    #[test]
    fn a_link_of_others_leads_only_to_files_of_the_user() {
        let Some(place) = Place::new() else { return };
        place.file("file", "old\n");
        place.link("file", "a.log");
        place.link(place.at("a.log"), "b.log");
        place.link("missing", "c.log");
        for name in ["a.log", "b.log"] {
            let mut file = place.log(name, place.user).unwrap();
            file.write_all(b"new\n").unwrap();
            let error = why(place.log(name, place.other()));
            assert!(error.contains("netdata.conf"), "{error}");
        }
        assert_eq!(place.text("file"), "old\nnew\nnew\n");
        assert!(why(place.log("c.log", place.user)).contains("netdata.conf"));
        assert!(!place.at("missing").exists());

        place.link("loop", "loop");
        assert!(place.log("loop", place.user).is_err());
    }

    #[test]
    fn a_link_to_a_standard_stream_is_one_whoever_made_it() {
        let Some(place) = Place::new() else { return };
        for (name, meaning) in KNOWN {
            place.link(name, "a.log");
            let found = find(
                &place.at("a.log"),
                Some(place.other().uid),
                LastLink::JudgeByOwner,
            )
            .unwrap();
            assert!(
                matches!(found, Found::Known(known) if known == meaning),
                "{name}"
            );
            fs::remove_file(place.at("a.log")).unwrap();
        }
        place.link("/dev/null", "null.log");
        place.log("null.log", place.other()).unwrap();
        for name in ["/dev/zero", "/dev/../dev/null"] {
            place.link(name, "a.log");
            assert!(place.log("a.log", place.user).is_err(), "{name}");
            fs::remove_file(place.at("a.log")).unwrap();
        }
    }

    #[test]
    fn a_directory_behind_a_link_of_others_must_be_the_users() {
        let Some(place) = Place::new() else { return };
        place.dir("dir");
        place.link("dir", "link");
        place.log("link/a.log", place.user).unwrap();
        place.pid("link/pid", place.user).unwrap();
        assert!(place.log("link/b.log", place.other()).is_err());
        assert!(place.pid("link/pid2", place.other()).is_err());
        // the parent of a directory of the user is judged by itself
        place.link("dir/../..", "up");
        let above = fs::metadata(place.at("up")).unwrap().uid();
        // on macOS that parent is the user's own: each user has a directory for temporary files
        if above != place.user.uid {
            assert!(place.log("up/nd-log-test-never-made", place.user).is_err());
        }
        assert_eq!(fs::read_dir(place.at("dir")).unwrap().count(), 2);
    }

    #[test]
    fn files_with_several_names_are_used_only_by_their_user() {
        let Some(place) = Place::new() else { return };
        place.file("file", "old");
        fs::hard_link(place.at("file"), place.at("a.log")).unwrap();
        place.log("a.log", place.user).unwrap();
        assert!(why(place.log("a.log", place.other())).contains("several names"));
        assert!(why(place.pid("a.log", place.user)).contains("one name"));
        assert_eq!(place.text("file"), "old");

        let file = File::open(place.at("file")).unwrap();
        assert!(why(give(&file, place.other())).contains("several names"));
        give(&file, place.user).unwrap();
    }

    #[test]
    fn the_pid_file_is_a_file_of_its_own() {
        let Some(place) = Place::new() else { return };
        place.file("file", "old");
        place.link("file", "link");
        place.link("missing", "dangling");
        place.dir("dir");
        nix::unistd::mkfifo(&place.at("fifo"), Mode::S_IRWXU).unwrap();
        for name in ["link", "dangling", "dir", "fifo"] {
            assert!(place.pid(name, place.user).is_err(), "{name}");
        }
        assert_eq!(place.text("file"), "old");
        assert!(!place.at("missing").exists());

        place.pid("file", place.other()).unwrap();
        assert_eq!(place.text("file"), "");
        place.pid("new", place.user).unwrap();
        assert_eq!(place.text("new"), "");
    }

    #[test]
    fn a_pipe_stays_whose_it_is() {
        let pipe = io::pipe().unwrap().0;
        let nobody = Owner { uid: 1, gid: 1 };
        give(&pipe, nobody).unwrap();
    }

    #[test]
    fn what_is_the_users_already_is_left_alone() {
        let Some(place) = Place::new() else { return };
        place.dir("dir");
        place.file("dir/file", "");
        fs::hard_link(place.at("dir/file"), place.at("name")).unwrap();
        place.link("/", "link");
        place.link("dir", "to-dir");
        for dir in ["", "to-dir"] {
            let problems = give_dir(&place.at(dir), place.user, true);
            assert_eq!(problems, Vec::<String>::new());
        }
        let problems = give_dir(&place.at("link"), place.user, false);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(give_dir(&place.at("none"), place.user, false).len(), 1);
    }

    #[test]
    fn a_tree_that_is_too_deep_or_full_of_problems_ends() {
        let Some(place) = Place::new() else { return };
        let mut deep = String::new();
        for _ in 0..MOST_LEVELS + 5 {
            deep.push_str("d/");
            place.dir(&deep);
        }
        let problems = give_dir(place.dir.path(), place.user, true);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("too many directories"));

        place.dir("full");
        for n in 0..MOST_PROBLEMS + 5 {
            let name = format!("full/{n}");
            place.file(&name, "");
            fs::hard_link(place.at(&name), place.at(&format!("{n}"))).unwrap();
        }
        // the directory itself can be given away by root only
        let mut giving = Giving {
            owner: place.other(),
            recursive: false,
            problems: Problems::default(),
        };
        let (dir, mut stat) = open_dir(nix::fcntl::AT_FDCWD, &place.at("full")).unwrap();
        stat.st_uid = giving.owner.uid;
        giving.directory(dir, &stat, &place.at("full"), 0).unwrap();
        let problems = giving.problems.told(&place.at("full"));
        assert_eq!(problems.len(), MOST_PROBLEMS + 1);
        assert!(problems[0].contains("several names"), "{problems:?}");
        assert!(problems[MOST_PROBLEMS].starts_with("5 more"));
        assert_eq!(
            fs::metadata(place.at("full/0")).unwrap().uid(),
            place.user.uid
        );
    }

    #[test]
    fn a_link_of_root_beside_a_group_that_can_write_is_trusted() {
        let made = |mode: libc::mode_t, uid: u32, names: libc::nlink_t| {
            let mut stat = fstat(File::open("/").unwrap()).unwrap();
            (stat.st_mode, stat.st_uid, stat.st_nlink) = (mode, uid, names);
            stat
        };
        let dir = |mode, uid| made(libc::S_IFDIR | mode, uid, 2);
        let link = |uid, names| made(libc::S_IFLNK | 0o777, uid, names);
        let top = Hands::of(&dir(0o755, 0));
        for (dirs, link, trusted) in [
            (&[dir(0o775, 0)][..], link(0, 1), true),
            (&[dir(0o775, 0)], link(0, 2), false),
            (&[dir(0o775, 0)], link(1000, 1), false),
            (&[dir(0o775, 1000)], link(0, 1), false),
            (&[dir(0o1777, 0)], link(0, 1), false),
            (&[dir(0o775, 0), dir(0o755, 0)], link(0, 1), true),
            (&[dir(0o755, 1000), dir(0o755, 0)], link(0, 1), false),
            (&[dir(0o755, 0)], link(1000, 1), true),
        ] {
            let hands = dirs
                .iter()
                .fold(top, |hands, dir| hands.and(Hands::of(dir)));
            assert_eq!(hands.made(&link), trusted);
        }
    }

    #[test]
    fn only_a_file_of_a_sane_size_is_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        fs::write(at("file"), "12345").unwrap();
        symlink("file", at("link")).unwrap();
        nix::unistd::mkfifo(&at("fifo"), Mode::S_IRWXU).unwrap();
        symlink("/dev/zero", at("zero")).unwrap();
        symlink("/dev/null", at("null")).unwrap();
        assert_eq!(read(&at("link"), 5).unwrap(), b"12345");
        assert_eq!(read(&at("null"), 5).unwrap(), b"");
        let refused = |name: &str, most| read(&at(name), most).unwrap_err().kind();
        assert_eq!(refused("file", 4), io::ErrorKind::FileTooLarge);
        assert_eq!(refused("missing", 5), io::ErrorKind::NotFound);
        for name in ["fifo", "zero", "."] {
            assert_eq!(refused(name, 5), io::ErrorKind::InvalidInput, "{name}");
        }
    }

    #[test]
    fn what_the_daemon_reads_is_judged_as_its_logs() {
        let Some(place) = Place::new() else { return };
        place.dir("dir");
        place.file("dir/file", "old");
        place.link("dir/file", "link");
        place.link("dir", "to-dir");
        nix::unistd::mkfifo(&place.at("fifo"), Mode::S_IRWXU).unwrap();
        let file = |name: &str, user: Owner| open_identity_as_root(&place.at(name), Some(user.uid));
        let dir = |name: &str, user: Owner| open_own_dir_as_root(&place.at(name), Some(user.uid));
        for name in ["dir/file", "link", "to-dir/file"] {
            file(name, place.user).unwrap();
        }
        file("dir/file", place.other()).unwrap();
        dir("to-dir", place.user).unwrap();
        for name in ["link", "to-dir/file"] {
            assert!(why(file(name, place.other())).contains("does not belong"));
        }
        assert!(why(dir("to-dir", place.other())).contains("does not belong"));
        assert!(file("fifo", place.user).is_err());
        assert_eq!(
            file("none", place.user).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_pipe_with_configuration_is_read_to_its_end() {
        let patience = Duration::from_millis(200);
        let (from, mut to) = io::pipe().unwrap();
        let path = PathBuf::from(format!("/dev/fd/{}", from.as_raw_fd()));
        if !path.exists() {
            eprintln!("SKIPPED: no file system here has a name for every descriptor");
            return;
        }
        let writer = std::thread::spawn(move || {
            for _ in 0..2 {
                to.write_all(&[b'x'; 5000]).unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        assert_eq!(read_named(&path, 10_000, patience).unwrap().len(), 10_000);
        writer.join().unwrap();
        assert!(read(&path, 10_000).is_err());

        let (from, mut to) = io::pipe().unwrap();
        let path = PathBuf::from(format!("/dev/fd/{}", from.as_raw_fd()));
        let failed = |most| read_named(&path, most, patience).unwrap_err().kind();
        assert_eq!(failed(5), io::ErrorKind::TimedOut);
        to.write_all(b"123456").unwrap();
        assert_eq!(failed(5), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn a_trusted_link_where_a_group_can_write_is_not_for_root_alone() {
        let place = tempfile::tempdir_in("/srv").ok();
        let Some(place) = place.filter(|dir| is_for_root_alone(&dir.path().join("file"))) else {
            eprintln!("SKIPPED: /srv is not for a root alone that this process is");
            return;
        };
        let at = |name: &str| place.path().join(name);
        fs::create_dir(at("shared")).unwrap();
        fs::set_permissions(at("shared"), fs::Permissions::from_mode(0o775)).unwrap();
        symlink(place.path(), at("own")).unwrap();
        symlink(place.path(), at("shared/link")).unwrap();
        assert!(is_for_root_alone(&at("own/file")));
        assert!(!is_for_root_alone(&at("shared/link/file")));
    }

    #[test]
    fn links_of_others_are_found_at_every_level() {
        let Some(place) = Place::new() else { return };
        place.dir("dir");
        place.file("dir/file", "");
        place.link("missing", "dir/link");
        place.link("dir", "to-dir");
        place.link("/dev/stdout", "dir/log");
        let dirs = [place.at("dir"), place.at(""), place.at("none")];
        let (links, all) = links_of_others(dirs.iter().map(PathBuf::as_path));
        assert_eq!(links, [place.at("dir/link"), place.at("to-dir")]);
        assert_eq!(all, 2);
    }

    #[test]
    fn only_a_regular_file_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        fs::write(at("file"), "x").unwrap();
        symlink("file", at("link")).unwrap();
        symlink("missing", at("dangling")).unwrap();
        nix::unistd::mkfifo(&at("fifo"), Mode::S_IRWXU).unwrap();
        let mut options = OpenOptions::new();
        options.read(true);
        let open = |name: &str, links| open_regular(&at(name), &options, links).map(drop);
        open("file", Links::Refused).unwrap();
        open("link", Links::Followed).unwrap();
        for name in ["link", "dangling"] {
            assert!(why(open(name, Links::Refused)).contains("a link"), "{name}");
        }
        for name in ["fifo", ".", "/dev/null"] {
            let refused = open(name, Links::Followed).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{name}");
        }
        options.write(true).create(true);
        open_regular(&at("new"), &options, Links::Refused).unwrap();
        assert!(at("new").exists());
    }

    #[test]
    fn a_private_directory_is_closed_to_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b");
        create_private_dir(&path, 0o700).unwrap();
        create_private_dir(&path, 0o700).unwrap();
        assert_eq!(path.metadata().unwrap().mode() & 0o077, 0);
        assert_eq!(name_on_disk("a:b"), "a:b");
    }

    #[test]
    fn a_new_socket_can_be_opened_to_all() {
        let dir = tempfile::tempdir().unwrap();
        let place = make_place_for_socket(&dir.path().join("sock"), None).unwrap();
        assert!(place.open_to_all().is_err());
        let path = dir.path().join("sock");
        place.bind(unix_socket()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        place.open_to_all().unwrap();
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o666);
    }

    #[test]
    fn only_an_old_socket_makes_place_for_a_new_one() {
        let Some(place) = Place::new() else { return };
        place.dir("dir");
        place.file("dir/file", "old");
        place.link("file", "dir/link");
        place.link("dir", "to-dir");
        let make = |name: &str, user: Owner| make_place_as_root(&place.at(name), Some(user.uid));
        for _ in 0..2 {
            let made = make("to-dir/sock", place.user).unwrap();
            made.bind(unix_socket()).unwrap();
            let kind = fs::symlink_metadata(place.at("dir/sock")).unwrap();
            assert!(kind.file_type().is_socket());
        }
        assert!(make("to-dir/sock", place.other()).is_err());
        assert!(why(make("dir/file", place.user).map(drop)).contains("not a socket"));
        assert!(why(make("dir/link", place.user).map(drop)).contains("is a link"));
        assert_eq!(fs::read_dir(place.at("dir")).unwrap().count(), 3);
    }

    #[test]
    fn a_directory_that_all_can_write_is_not_for_root_alone() {
        let Some(place) = Place::new() else { return };
        assert!(!is_for_root_alone(&place.at("file")));
        assert!(!is_for_root_alone(Path::new("/none/at/all")));
    }
}
