// SPDX-License-Identifier: GPL-3.0-or-later
//! How root opens files for the user that the daemon becomes, and how it gives them to that user.
//!
//! - A path is walked with one descriptor for each directory. A link on the way is followed where nobody but root can
//!   replace the entries. Any other link may only lead to what belongs to the user of the daemon already.
//! - What is open is checked, not what the path named before. Only then it is emptied or given away.
//! - A file with several names is used and given away only if it belongs to the user already.

use std::collections::VecDeque;
use std::ffi::{CStr, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt as _, fchown};
use std::path::{Component, Path, PathBuf};

use nix::NixPath;
use nix::dir::{Dir, Type};
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, openat, readlinkat};
use nix::sys::stat::{FileStat, Mode, fstat, fstatat};
use nix::unistd::{Gid, Uid, fchownat};

/// As many as the kernel follows.
const MOST_LINKS: usize = 40;
/// Openings of an entry that changes meanwhile.
const TRIES: usize = 5;
/// The caches of the daemon have three levels. Each one takes two descriptors.
const MOST_LEVELS: usize = 64;
const MOST_PROBLEMS: usize = 20;

/// The names of the standard streams, with what is opened for them.
const STREAMS: [(&str, &str); 7] = [
    ("/dev/stdout", "/proc/self/fd/1"),
    ("/dev/stderr", "/proc/self/fd/2"),
    ("/dev/fd/1", "/proc/self/fd/1"),
    ("/dev/fd/2", "/proc/self/fd/2"),
    ("/dev/null", "/dev/null"),
    ("/proc/self/fd/1", "/proc/self/fd/1"),
    ("/proc/self/fd/2", "/proc/self/fd/2"),
];

/// The user and the group that files are given to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Owner {
    pub uid: u32,
    pub gid: u32,
}

impl Owner {
    fn has(self, stat: &FileStat) -> bool {
        (stat.st_uid, stat.st_gid) == (self.uid, self.gid)
    }
}

fn is(stat: &FileStat, kind: libc::mode_t) -> bool {
    stat.st_mode & libc::S_IFMT == kind
}

fn refused(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

fn stream(path: &Path) -> Option<&'static str> {
    let known = STREAMS.iter().find(|(name, _)| Path::new(name) == path);
    known.map(|(_, opened)| *opened)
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
}

enum Found {
    Stream(&'static str),
    Entry(Entry),
}

fn is_for_root(dir: &FileStat) -> bool {
    dir.st_uid == 0 && dir.st_mode & 0o022 == 0
}

/// The parts of a path in the order they are walked.
fn parts(path: &Path) -> impl DoubleEndedIterator<Item = OsString> {
    path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_owned()),
        Component::ParentDir => Some("..".into()),
        _ => None,
    })
}

fn root() -> io::Result<(OwnedFd, bool)> {
    let flags = OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    let dir = nix::fcntl::open("/", flags, Mode::empty())?;
    let for_root = is_for_root(&fstat(&dir)?);
    Ok((dir, for_root))
}

fn look<P: ?Sized + NixPath>(dir: impl AsFd, name: &P) -> nix::Result<(OwnedFd, FileStat)> {
    let flags = OFlag::O_PATH | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let found = openat(dir, name, flags, Mode::empty())?;
    let stat = fstat(&found)?;
    Ok((found, stat))
}

/// Walks to the last entry of a path. `user` is who the daemon will run as, if that is not root.
fn find(path: &Path, user: Option<u32>, last_link: LastLink) -> io::Result<Found> {
    let absolute = std::path::absolute(path)?;
    let mut rest: VecDeque<OsString> = parts(&absolute).collect();
    let mut shown = PathBuf::from("/");
    let (mut dir, mut root_alone) = root()?;
    let (mut linked, mut links) = (false, 0);
    // once a link of others was followed, nothing after it is for root alone
    let mut others = false;
    let mut astray = false;
    let mut last_is_of_others = false;
    loop {
        let name = rest.pop_front().unwrap_or_else(|| ".".into());
        let last = rest.is_empty();
        let end = |dir, name: OsString, stat| {
            Found::Entry(Entry {
                dir,
                path: shown.join(&name),
                name,
                stat,
                root_alone: root_alone && !others,
                linked,
                astray: astray || last_is_of_others,
            })
        };
        let (found, stat) = match look(&dir, name.as_os_str()) {
            Ok(found) => found,
            Err(Errno::ENOENT) if last => return Ok(end(dir, name, None)),
            Err(e) => return Err(e.into()),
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
            let target = PathBuf::from(readlinkat(&found, "")?);
            let mut of_others = !root_alone || others;
            if last {
                if let Some(stream) = stream(&target) {
                    return Ok(Found::Stream(stream));
                }
                linked = true;
                if last_link == LastLink::JudgeByOwner && stat.st_uid != 0 {
                    of_others = true;
                }
                last_is_of_others |= of_others;
            }
            others |= of_others;
            astray = others;
            if target.is_absolute() {
                (dir, root_alone) = root()?;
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
        root_alone &= is_for_root(&stat);
        // what is in a directory of the user is the user's to decide, whatever led there
        astray = others && user != Some(stat.st_uid);
        shown.push(&name);
        dir = found;
    }
}

/// Whether nobody but root decides what is at a path.
pub fn is_for_root_alone(path: &Path) -> bool {
    matches!(find(path, None, LastLink::Refuse), Ok(Found::Entry(entry)) if entry.root_alone)
}

/// Checks and opens an entry, or makes it. The check is done again on what is open.
fn open_entry(
    entry: &Entry,
    flags: OFlag,
    mode: libc::mode_t,
    check: impl Fn(Option<&FileStat>) -> io::Result<()>,
) -> io::Result<File> {
    check(entry.stat.as_ref())?;
    let mut flags = flags
        | OFlag::O_WRONLY
        | OFlag::O_NOFOLLOW
        | OFlag::O_NONBLOCK
        | OFlag::O_NOCTTY
        | OFlag::O_CLOEXEC;
    if entry.stat.is_none() {
        flags |= OFlag::O_CREAT | OFlag::O_EXCL;
    }
    let mode = Mode::from_bits_truncate(mode);
    let file = openat(&entry.dir, entry.name.as_os_str(), flags, mode)?;
    check(Some(&fstat(&file)?))?;
    Ok(file.into())
}

/// Finds and opens again when the entry was made, removed or replaced in between.
fn persist(
    path: &Path,
    open: impl Fn() -> io::Result<Result<File, io::Error>>,
) -> io::Result<File> {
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

fn open_stream(path: &str) -> io::Result<File> {
    OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
}

/// Opens a log file as root, without blocking. `user` is who the daemon will run as.
pub(crate) fn open_log(path: &Path, user: Option<u32>) -> io::Result<File> {
    let user = user.filter(|uid| *uid != 0);
    if let Some(stream) = stream(path) {
        return open_stream(stream);
    }
    persist(path, || {
        Ok(match find(path, user, LastLink::JudgeByOwner)? {
            Found::Stream(stream) => open_stream(stream),
            Found::Entry(entry) => open_entry(&entry, OFlag::O_APPEND, 0o664, |stat| {
                check_log(&entry, user, stat)
            }),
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
        Ok(open_entry(&entry, OFlag::empty(), 0o644, |stat| {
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
/// disk. Links in it are given, not followed. An entry whose owner is right already costs one call. Returns what is wrong.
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
            if !is(&stat, libc::S_IFDIR) {
                return self.other(dir, name);
            }
        }
        let (inner, stat) = open_dir(dir, name)?;
        self.directory(inner, &stat, &within(path, name), level + 1)
    }

    /// Gives away what is no directory, through a descriptor of exactly what is checked.
    fn other(&self, dir: &OwnedFd, name: &CStr) -> io::Result<()> {
        let (found, stat) = look(dir, name)?;
        check_gift(&stat, self.owner)?;
        fchownat(
            &found,
            c"",
            Some(Uid::from_raw(self.owner.uid)),
            Some(Gid::from_raw(self.owner.gid)),
            AtFlags::AT_EMPTY_PATH,
        )?;
        Ok(())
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
    use std::os::unix::fs::{MetadataExt as _, lchown, symlink};

    use super::*;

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
            let user = Owner {
                uid: id(meta.uid()),
                gid: id(meta.gid()),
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
            open_log(&self.at(name), Some(user.uid))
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
        for (name, opened) in STREAMS {
            place.link(name, "a.log");
            let found = find(
                &place.at("a.log"),
                Some(place.other().uid),
                LastLink::JudgeByOwner,
            )
            .unwrap();
            assert!(matches!(found, Found::Stream(to) if to == opened), "{name}");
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
        assert!(place.log("up/nd-log-test-never-made", place.user).is_err());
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
    fn a_directory_that_all_can_write_is_not_for_root_alone() {
        let Some(place) = Place::new() else { return };
        assert!(!is_for_root_alone(&place.at("file")));
        assert!(!is_for_root_alone(Path::new("/none/at/all")));
    }
}
