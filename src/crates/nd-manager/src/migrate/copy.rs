// SPDX-License-Identifier: GPL-3.0-or-later

//! Copies a directory that belongs to the user of the Agent, as root.
//!
//! That user may have put anything there, and may change it at any moment. The copy has nothing but regular files,
//! directories and links, each with the owner and the mode of the original, so nobody can read or change more than before.
//! See [`Dir`] for why nothing outside is touched.

use super::dir::{Dir, Kind, printable};
use std::ffi::{CStr, CString};
use std::fs::{File, FileTimes, Metadata, Permissions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};

/// Files get their name when they are complete.
const NEW: &CStr = c".nd-manager-migrate.new";
/// A user could make more levels than this process can have open.
const MAX_DEPTH: usize = 64;
/// How often a file is copied that changes meanwhile.
const ATTEMPTS: usize = 3;
/// What a file or a directory needs beside its content, at most.
const BLOCK: u64 = 4096;

/// How much is in a directory.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub bytes: u64,
    pub entries: u64,
}

impl Size {
    pub fn add(&mut self, other: Size) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.entries = self.entries.saturating_add(other.entries);
    }
}

#[derive(Debug)]
pub struct Error {
    path: PathBuf,
    error: io::Error,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        use std::os::unix::ffi::OsStrExt;
        let path = printable(self.path.as_os_str().as_bytes());
        write!(f, "cannot copy {path}: {}", self.error)
    }
}

type Result<T> = std::result::Result<T, Error>;

/// Whether an entry of the directory itself is copied.
type Filter<'a> = &'a dyn Fn(&CStr) -> bool;

struct Position<'a> {
    path: PathBuf,
    depth: usize,
    filter: Filter<'a>,
}

impl<'a> Position<'a> {
    fn top(path: &Path, filter: Filter<'a>) -> Self {
        Position {
            path: path.to_owned(),
            depth: 0,
            filter,
        }
    }

    fn below(&self, name: &CStr) -> Self {
        use std::os::unix::ffi::OsStrExt;
        Position {
            path: self.path.join(std::ffi::OsStr::from_bytes(name.to_bytes())),
            depth: self.depth + 1,
            filter: &|_| true,
        }
    }

    fn error(&self, error: io::Error) -> Error {
        Error {
            path: self.path.clone(),
            error,
        }
    }

    fn names(&self, from: &Dir) -> Result<Vec<CString>> {
        if self.depth > MAX_DEPTH {
            return Err(self.error(io::Error::other(
                "there are too many directories in each other",
            )));
        }
        let names = from.names().map_err(|e| self.error(e))?;
        Ok(names
            .into_iter()
            .filter(|name| (self.filter)(name))
            .collect())
    }
}

pub fn measure(from: &Dir, path: &Path, filter: Filter) -> Result<Size> {
    measure_at(from, &Position::top(path, filter))
}

fn measure_at(from: &Dir, position: &Position) -> Result<Size> {
    let mut size = Size::default();
    for name in position.names(from)? {
        let at = position.below(&name);
        let error = |e| at.error(e);
        // What has gone is not there to be copied either.
        let Some(entry) = from.entry(&name).map_err(error)? else {
            continue;
        };
        size.add(Size {
            bytes: BLOCK,
            entries: 1,
        });
        // The Agent may still run and delete files.
        let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
        match entry.kind {
            Kind::Directory => match from.sub(&name) {
                Err(e) if gone(&e) => {}
                below => size.add(measure_at(&below.map_err(error)?, &at)?),
            },
            Kind::File => {
                let mut file = match from.read(&name) {
                    Err(e) if gone(&e) => continue,
                    file => file.map_err(error)?,
                };
                let end = file.metadata().map_err(error)?.len();
                let mut start = 0;
                while let Some((from, to)) = next_data(&mut file, start, end).map_err(error)? {
                    size.bytes = size.bytes.saturating_add(to - from);
                    start = to;
                }
            }
            Kind::Link | Kind::Special => {}
        }
    }
    Ok(size)
}

/// The next part of a file that is not a hole. A user can make a file with a hole of any size, which must not fill a disk.
fn next_data(file: &mut File, start: u64, end: u64) -> io::Result<Option<(u64, u64)>> {
    if start >= end {
        return Ok(None);
    }
    let seek = |to: u64, whence| {
        // SAFETY: the call takes numbers.
        let found = unsafe { libc::lseek(file.as_raw_fd(), to as libc::off_t, whence) };
        u64::try_from(found).map_err(|_| io::Error::last_os_error())
    };
    let from = match seek(start, libc::SEEK_DATA) {
        Ok(from) => from,
        // Only a hole is left.
        Err(e) if e.raw_os_error() == Some(libc::ENXIO) => return Ok(None),
        // This file system does not tell.
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => return Ok(Some((start, end))),
        Err(e) => return Err(e),
    };
    let to = seek(from, libc::SEEK_HOLE)?;
    Ok((from < end).then_some((from, to.clamp(from + 1, end))))
}

/// Copies what is in one directory into another, over what is there with the same name, and leaves that one to root alone.
/// Returns what was left out.
/// `most` is how many bytes that may be, because somebody may add more all the time.
pub fn copy(from: &Dir, to: &Dir, path: &Path, filter: Filter, most: u64) -> Result<Vec<PathBuf>> {
    let mut copier = Copier {
        left: most,
        skipped: Vec::new(),
    };
    copier.directory(from, to, &Position::top(path, filter))?;
    to.remove(NEW)
        .map_err(|e| Position::top(path, filter).error(e))?;
    Ok(copier.skipped)
}

struct Copier {
    left: u64,
    skipped: Vec<PathBuf>,
}

impl Copier {
    fn directory(&mut self, from: &Dir, to: &Dir, position: &Position) -> Result<()> {
        // One that was there before can belong to a user who changes names in it between two of these calls. From here on
        // nobody can, not even who has it open.
        // SAFETY: these have no preconditions.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        give(to, uid, gid, 0o700).map_err(|e| position.error(e))?;
        for name in position.names(from)? {
            let at = position.below(&name);
            let error = |e| at.error(e);
            let Some(entry) = from.entry(&name).map_err(error)? else {
                continue;
            };
            let there = to.entry(&name).map_err(error)?.map(|e| e.kind);
            if there.is_some_and(|kind| kind != Kind::Directory && entry.kind == Kind::Directory) {
                to.remove(&name).map_err(error)?;
            }
            match entry.kind {
                Kind::Directory => {
                    let from = from.sub(&name).map_err(error)?;
                    if there != Some(Kind::Directory) {
                        to.make_dir(&name).map_err(error)?;
                    }
                    let to = to.sub(&name).map_err(error)?;
                    self.directory(&from, &to, &at)?;
                    let meta = from.0.metadata().map_err(error)?;
                    // Last, because from now on its owner can change it.
                    dress(&to.0, &meta, 0o3777).map_err(error)?;
                }
                Kind::File => self.file(from, to, &name).map_err(error)?,
                Kind::Link => {
                    let target = from.read_link(&name).map_err(error)?;
                    to.remove(&name).map_err(error)?;
                    to.make_link(&name, &target, &entry).map_err(error)?;
                }
                Kind::Special => self.skipped.push(at.path),
            }
        }
        Ok(())
    }

    fn file(&mut self, from: &Dir, to: &Dir, name: &CStr) -> io::Result<()> {
        for _ in 0..ATTEMPTS {
            let mut original = from.read(name)?;
            let before = original.metadata()?;
            let mut copy = to.create(NEW)?;
            self.data(&mut original, &mut copy, before.len())?;
            let after = original.metadata()?;
            let content = |m: &Metadata| (m.len(), m.mtime(), m.mtime_nsec());
            if content(&before) != content(&after) {
                continue;
            }
            // No program starts from there with the rights of its owner.
            dress(&copy, &after, 0o777)?;
            return to.rename(NEW, name);
        }
        Err(io::Error::other(
            "a process changes it all the time: look for one that still uses it",
        ))
    }

    fn data(&mut self, from: &mut File, to: &mut File, end: u64) -> io::Result<()> {
        let mut start = 0;
        while let Some((data, hole)) = next_data(from, start, end)? {
            self.left = self.left.checked_sub(hole - data).ok_or_else(|| {
                io::Error::other("there is more to copy than a moment ago: look for a process that still writes there")
            })?;
            from.seek(SeekFrom::Start(data))?;
            to.seek(SeekFrom::Start(data))?;
            // Shares the blocks where the file system can.
            io::copy(&mut Read::take(&mut *from, hole - data), to)?;
            start = hole;
        }
        to.flush()?;
        to.set_len(end)
    }
}

/// Gives a copy the owner, the mode and the time of its original. In this order, because a new owner takes bits of the mode
/// away.
fn dress(copy: &File, original: &Metadata, bits: u32) -> io::Result<()> {
    if let Ok(modified) = original.modified() {
        copy.set_times(FileTimes::new().set_modified(modified))?;
    }
    fchown(copy, Some(original.uid()), Some(original.gid()))?;
    copy.set_permissions(Permissions::from_mode(original.mode() & bits))
}

/// Gives a directory to a user.
pub fn give(dir: &Dir, uid: libc::uid_t, gid: libc::gid_t, mode: u32) -> io::Result<()> {
    fchown(&dir.0, Some(uid), Some(gid))?;
    dir.0.set_permissions(Permissions::from_mode(mode))
}

/// Writes a file with the owner and the mode of another one, at once and for good.
pub fn replace(dir: &Dir, name: &CStr, data: &[u8], like: &File) -> io::Result<()> {
    let written = dir.create(NEW).and_then(|mut file| {
        file.write_all(data)?;
        let like = like.metadata()?;
        fchown(&file, Some(like.uid()), Some(like.gid()))?;
        file.set_permissions(Permissions::from_mode(like.mode() & 0o777))?;
        file.sync_all()?;
        dir.rename(NEW, name)?;
        dir.0.sync_all()
    });
    written.inspect_err(|_| {
        let _ = dir.remove(NEW);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    struct Place(PathBuf);

    impl Place {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("nd-copy-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            for dir in ["from", "to"] {
                fs::create_dir_all(path.join(dir)).unwrap();
            }
            Place(path)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        fn dir(&self, name: &str) -> Dir {
            Dir(File::open(self.path(name)).unwrap())
        }

        fn copy(&self) -> Result<Vec<PathBuf>> {
            let from = self.dir("from");
            let size = measure(&from, Path::new("/x"), &|_| true)?;
            copy(
                &from,
                &self.dir("to"),
                Path::new("/x"),
                &|_| true,
                size.bytes,
            )
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_copy_is_the_same_but_for_what_is_dangerous() {
        let place = Place::new("same");
        let from = place.path("from");
        let odd = "a\nb ' \" \\ ü";
        fs::create_dir_all(from.join("sub/deep")).unwrap();
        fs::write(from.join("sub/deep").join(odd), "odd").unwrap();
        fs::write(from.join("setuid"), "x").unwrap();
        fs::set_permissions(from.join("setuid"), Permissions::from_mode(0o6750)).unwrap();
        fs::set_permissions(from.join("sub"), Permissions::from_mode(0o2750)).unwrap();
        symlink("/etc/shadow", from.join("link")).unwrap();
        symlink("nowhere", from.join("broken")).unwrap();
        let pipe = CString::new(from.join("pipe").to_str().unwrap()).unwrap();
        // SAFETY: the path is a valid string.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        // What a copy that was killed left behind.
        fs::write(place.path("to/link"), "old").unwrap();
        fs::write(place.path("to/sub"), "old").unwrap();
        fs::write(place.path("to").join(NEW.to_str().unwrap()), "old").unwrap();

        for _ in 0..2 {
            assert_eq!(place.copy().unwrap(), [Path::new("/x/pipe")]);
            let to = place.path("to");
            assert_eq!(fs::read(to.join("sub/deep").join(odd)).unwrap(), b"odd");
            let mode = |name: &str| fs::symlink_metadata(to.join(name)).unwrap().mode() & 0o7777;
            assert_eq!((mode("setuid"), mode("sub")), (0o750, 0o2750));
            assert_eq!(
                fs::read_link(to.join("link")).unwrap(),
                Path::new("/etc/shadow")
            );
            assert_eq!(
                fs::read_link(to.join("broken")).unwrap(),
                Path::new("nowhere")
            );
            assert_eq!(fs::read_dir(&to).unwrap().count(), 4);
            let time = |path: PathBuf| fs::metadata(path).unwrap().modified().unwrap();
            assert_eq!(time(from.join("setuid")), time(to.join("setuid")));
        }
        let size = measure(&place.dir("from"), Path::new("/x"), &|name| name != c"sub").unwrap();
        assert_eq!(
            size,
            Size {
                bytes: 4 * BLOCK + 1,
                entries: 4
            }
        );
    }

    #[test]
    fn nothing_outside_is_touched() {
        let place = Place::new("outside");
        fs::create_dir_all(place.path("outside/dir")).unwrap();
        for name in ["outside/dir/file", "outside/new", "outside/file"] {
            fs::write(place.path(name), "theirs").unwrap();
        }
        fs::create_dir(place.path("from/dir")).unwrap();
        for name in ["from/dir/file", "from/file"] {
            fs::write(place.path(name), "ours").unwrap();
        }
        // All that the copy writes has a name that leads outside.
        symlink("../outside/dir", place.path("to/dir")).unwrap();
        fs::hard_link(place.path("outside/file"), place.path("to/file")).unwrap();
        let new = place.path("to").join(NEW.to_str().unwrap());
        symlink("../outside/new", &new).unwrap();
        place.copy().unwrap();
        for name in ["outside/dir/file", "outside/new", "outside/file"] {
            assert_eq!(fs::read(place.path(name)).unwrap(), b"theirs", "{name}");
        }
        for name in ["to/dir/file", "to/file"] {
            assert_eq!(fs::read(place.path(name)).unwrap(), b"ours", "{name}");
        }
        assert!(new.symlink_metadata().is_err());
    }

    #[test]
    fn nobody_can_change_a_directory_while_it_is_copied() {
        let place = Place::new("closed");
        fs::create_dir(place.path("from/sub")).unwrap();
        fs::write(place.path("from/sub/file"), "12345").unwrap();
        fs::create_dir(place.path("to/sub")).unwrap();
        for name in ["to", "to/sub"] {
            fs::set_permissions(place.path(name), Permissions::from_mode(0o777)).unwrap();
        }
        // It ends in the middle.
        let (from, to) = (place.dir("from"), place.dir("to"));
        copy(&from, &to, Path::new("/x"), &|_| true, 4).unwrap_err();
        for name in ["to", "to/sub"] {
            let mode = fs::metadata(place.path(name)).unwrap().mode();
            assert_eq!(mode & 0o7777, 0o700, "{name}");
        }
    }

    #[test]
    fn holes_stay_holes() {
        let place = Place::new("holes");
        let mut file = File::create(place.path("from/big")).unwrap();
        file.write_all(b"start").unwrap();
        file.set_len(1 << 40).unwrap();
        file.seek(SeekFrom::Start(1 << 39)).unwrap();
        file.write_all(b"middle").unwrap();
        let size = measure(&place.dir("from"), Path::new("/x"), &|_| true).unwrap();
        assert!(size.bytes < 1 << 20, "{size:?}");
        place.copy().unwrap();
        let mut copy = File::open(place.path("to/big")).unwrap();
        assert_eq!(copy.metadata().unwrap().len(), 1 << 40);
        assert!(copy.metadata().unwrap().blocks() * 512 < 1 << 20);
        let mut text = [0; 6];
        copy.seek(SeekFrom::Start(1 << 39)).unwrap();
        copy.read_exact(&mut text).unwrap();
        assert_eq!(&text, b"middle");
    }

    #[test]
    fn a_copy_has_limits() {
        let place = Place::new("limits");
        fs::write(place.path("from/x"), "12345").unwrap();
        let (from, to) = (place.dir("from"), place.dir("to"));
        let error = copy(&from, &to, Path::new("/x"), &|_| true, 4).unwrap_err();
        assert!(error.to_string().contains("more to copy"), "{error}");
        let mut deep = place.path("from");
        for _ in 0..MAX_DEPTH + 2 {
            deep.push("d");
        }
        fs::create_dir_all(deep).unwrap();
        let error = place.copy().unwrap_err();
        assert!(
            error.to_string().contains("too many directories"),
            "{error}"
        );
    }

    #[test]
    fn a_file_that_grows_all_the_time_is_an_error() {
        let place = Place::new("grows");
        let mut file = File::create(place.path("from/log")).unwrap();
        file.write_all(&vec![1; 8 << 20]).unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    file.write_all(b"x").unwrap();
                }
            });
            let (from, to) = (place.dir("from"), place.dir("to"));
            let result = copy(&from, &to, Path::new("/x"), &|_| true, u64::MAX);
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            result
        });
        let error = result.unwrap_err();
        assert!(
            error.to_string().contains("changes it all the time"),
            "{error}"
        );
        assert!(!place.path("to/log").exists());
    }
}
