// SPDX-License-Identifier: GPL-3.0-or-later
//! The names and the writers of the files of a tier directory.
//!
//! On Linux the C daemon never calls fsync, and neither does this. On Windows both do; see [`Datafile::sync`].

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use nd_sys::{Access, NewFile};

use super::extent::{Extent, valid_extent_size};
use super::journal_v1::Transaction;
use super::{BLOCK_SIZE, block_ceil, put};
use crate::system::{self, SharedFile};

const DATAFILE_MAGIC: &[u8] = b"netdata-data-file";
const JOURNAL_MAGIC: &[u8] = b"netdata-journal-file";
const VERSION: &[u8] = b"1.0";
const MAGIC_BYTES: usize = 32;
const VERSION_BYTES: usize = 16;
/// The datafile superblock says tier 1 in every tier, and every file name starts with it.
const FILE_TIER: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    Datafile,
    Journal,
    JournalV2,
}

impl FileKind {
    const ALL: [Self; 3] = [Self::Datafile, Self::Journal, Self::JournalV2];

    const fn affixes(self) -> (&'static str, &'static str) {
        match self {
            Self::Datafile => ("datafile-1-", ".ndf"),
            Self::Journal => ("journalfile-1-", ".njf"),
            Self::JournalV2 => ("journalfile-1-", ".njfv2"),
        }
    }

    pub fn file_name(self, fileno: u32) -> String {
        let (prefix, suffix) = self.affixes();
        format!("{prefix}{fileno:010}{suffix}")
    }

    /// The kind and number of an exact file name. Anything else is not a dbengine file.
    pub(crate) fn parse(name: &str) -> Option<(Self, u32)> {
        Self::ALL.into_iter().find_map(|kind| {
            let (prefix, suffix) = kind.affixes();
            let digits = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
            if digits.len() != 10 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some((kind, digits.parse().ok()?))
        })
    }
}

/// The directory of one tier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierDir {
    path: PathBuf,
    /// Open files for direct I/O where the filesystem allows it (C: "dbengine use direct io").
    direct_io: bool,
}

impl TierDir {
    pub fn new(path: impl Into<PathBuf>, direct_io: bool) -> Self {
        Self {
            path: path.into(),
            direct_io,
        }
    }

    /// The directory of tier `tier` under the cache directory.
    pub(crate) fn of_tier(cache_dir: &Path, tier: usize, direct_io: bool) -> Self {
        let name = if tier == 0 {
            "dbengine".to_owned()
        } else {
            format!("dbengine-tier{tier}")
        };
        Self::new(cache_dir.join(name), direct_io)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Creates the directory unless it exists.
    pub fn create(&self) -> io::Result<()> {
        match system::create_directory(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            result => result,
        }
    }

    pub fn file(&self, kind: FileKind, fileno: u32) -> PathBuf {
        self.path.join(kind.file_name(fileno))
    }

    /// Renames an invalid file so that neither this daemon nor the C daemon takes it for a database file, and returns
    /// its new name. An older file set aside under the same number is kept.
    pub(crate) fn set_aside(&self, kind: FileKind, fileno: u32) -> io::Result<PathBuf> {
        let from = self.file(kind, fileno);
        let name = kind.file_name(fileno);
        let mut to = self.path.join(format!("{name}.invalid"));
        let mut copy = 1;
        while fs::symlink_metadata(&to).is_ok() {
            copy += 1;
            to = self.path.join(format!("{name}.invalid-{copy}"));
        }
        fs::rename(from, &to)?;
        Ok(to)
    }

    /// Opens a file for its writer.
    fn open_to_write(&self, path: &Path, create: bool) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(create)
            .truncate(create);
        self.open(|direct| system::open(&options, path, direct))
    }

    /// Opens a file for [`read_blocks`], and only for that: on Windows a program that reads a file, as backups do, can keep
    /// all others from writing to it.
    pub(crate) fn open_to_read(&self, path: &Path) -> io::Result<SharedFile> {
        let mut options = OpenOptions::new();
        options.read(true);
        self.open(|direct| SharedFile::open(&options, path, direct))
    }

    /// Opens a file, without direct I/O if the filesystem refuses it.
    fn open<T>(&self, open: impl Fn(bool) -> io::Result<T>) -> io::Result<T> {
        if self.direct_io {
            match open(true) {
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => {}
                result => return result,
            }
        }
        open(false)
    }
}

/// A buffer at a block aligned address, as direct I/O requires.
pub(crate) struct Aligned {
    storage: Vec<u8>,
    start: usize,
    length: usize,
}

impl Aligned {
    pub fn zeroed(length: usize) -> Self {
        let storage = vec![0; length + BLOCK_SIZE];
        let start = storage.as_ptr().align_offset(BLOCK_SIZE).min(BLOCK_SIZE);
        Self {
            storage,
            start,
            length,
        }
    }
    pub fn bytes(&self) -> &[u8] {
        &self.storage[self.start..self.start + self.length]
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.storage[self.start..self.start + self.length]
    }
}

/// Reads whole blocks at `offset` and returns how many bytes the file had there.
pub(crate) fn read_blocks(file: &SharedFile, offset: u64, out: &mut Aligned) -> io::Result<usize> {
    #[cfg(test)]
    faults::on_read(file.file(), offset)?;
    let out = out.bytes_mut();
    let mut done = 0;
    while done < out.len() {
        match file.read_at(&mut out[done..], offset + done as u64) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
        // a partial block is the end of the file, and direct I/O cannot continue inside it
        if !done.is_multiple_of(BLOCK_SIZE) {
            break;
        }
    }
    Ok(done)
}

/// How much is written before progress is told: on a disk with 100 KB/s that is every 1.3 seconds.
const STEP: usize = 128 << 10;

/// Writes once. C tries for 2.4 seconds here; the writer of the engine keeps the pages in memory and tries again later.
fn write_blocks(
    file: &File,
    mut offset: u64,
    bytes: &[u8],
    progress: &mut dyn FnMut(),
) -> io::Result<()> {
    for step in bytes.chunks(STEP) {
        #[cfg(test)]
        faults::on_write(file, step.len())?;
        nd_sys::write_all_at(file, step, offset)?;
        offset += step.len() as u64;
        progress();
    }
    Ok(())
}

fn superblock(magic: &[u8], tier: Option<u8>) -> Aligned {
    let mut block = Aligned::zeroed(BLOCK_SIZE);
    put(block.bytes_mut(), 0, magic);
    put(block.bytes_mut(), MAGIC_BYTES, VERSION);
    if let Some(tier) = tier {
        block.bytes_mut()[MAGIC_BYTES + VERSION_BYTES] = tier;
    }
    block
}

/// The comparison is of C strings: bytes after the terminator are not looked at.
fn superblock_matches(block: &[u8], magic: &[u8], tier: Option<u8>) -> bool {
    let string =
        |at: usize, value: &[u8]| block[at..].starts_with(value) && block[at + value.len()] == 0;
    string(0, magic)
        && string(MAGIC_BYTES, VERSION)
        && tier.is_none_or(|t| block[MAGIC_BYTES + VERSION_BYTES] == t)
}

/// Whether the file starts with the superblock of its kind.
pub(crate) fn has_superblock(file: &SharedFile, kind: FileKind) -> io::Result<bool> {
    let mut block = Aligned::zeroed(BLOCK_SIZE);
    read_blocks(file, 0, &mut block)?;
    Ok(match kind {
        FileKind::Datafile => superblock_matches(block.bytes(), DATAFILE_MAGIC, Some(FILE_TIER)),
        _ => superblock_matches(block.bytes(), JOURNAL_MAGIC, None),
    })
}

/// A file that grows by whole blocks.
#[derive(Debug)]
struct Appender {
    file: File,
    position: u64,
    /// As far as [`Self::sync`] has come.
    synced: u64,
}

impl Appender {
    fn create(dir: &TierDir, path: &Path, superblock: &Aligned) -> io::Result<Self> {
        let file = dir.open_to_write(path, true)?;
        if let Err(error) = write_blocks(&file, 0, superblock.bytes(), &mut || ()) {
            drop(file);
            let _ = fs::remove_file(path);
            return Err(error);
        }
        Ok(Self {
            file,
            position: BLOCK_SIZE as u64,
            synced: 0,
        })
    }

    fn open(dir: &TierDir, path: &Path, position: u64) -> io::Result<Self> {
        Ok(Self {
            file: dir.open_to_write(path, false)?,
            position,
            synced: position,
        })
    }

    fn sync(&mut self) -> io::Result<()> {
        if self.synced != self.position {
            system::sync(&self.file)?;
            self.synced = self.position;
        }
        Ok(())
    }

    /// Writes all parts at once, each from the start of a block, and returns where they are. The space is taken even when
    /// the write fails.
    fn append<T: AsRef<[u8]>>(
        &mut self,
        parts: &[T],
        progress: &mut dyn FnMut(),
    ) -> io::Result<Vec<u64>> {
        let padded = |part: &T| block_ceil(part.as_ref().len() as u64) as usize;
        let mut blocks = Aligned::zeroed(parts.iter().map(padded).sum());
        let mut offsets = Vec::with_capacity(parts.len());
        let mut at = 0;
        for part in parts {
            put(blocks.bytes_mut(), at, part.as_ref());
            offsets.push(self.position + at as u64);
            at += padded(part);
        }
        let start = self.position;
        self.position += at as u64;
        write_blocks(&self.file, start, blocks.bytes(), progress)?;
        Ok(offsets)
    }
}

/// A datafile open for appending extents.
#[derive(Debug)]
pub struct Datafile(Appender);

impl Datafile {
    pub(crate) fn create(dir: &TierDir, fileno: u32) -> io::Result<Self> {
        let path = dir.file(FileKind::Datafile, fileno);
        Appender::create(dir, &path, &superblock(DATAFILE_MAGIC, Some(FILE_TIER))).map(Self)
    }

    /// Opens an existing datafile whose next extent goes at `position`.
    pub fn open(dir: &TierDir, fileno: u32, position: u64) -> io::Result<Self> {
        Appender::open(dir, &dir.file(FileKind::Datafile, fileno), position).map(Self)
    }

    /// Where the next extent goes.
    pub(crate) fn position(&self) -> u64 {
        self.0.position
    }

    /// Appends extents together, and returns the offset of each. `progress` is called whenever the disk has taken a part.
    pub fn append(
        &mut self,
        extents: &[&Extent],
        progress: &mut dyn FnMut(),
    ) -> io::Result<Vec<u64>> {
        self.0.append(extents, progress)
    }

    /// Returns when a loss of power takes nothing of what was appended, on a system where the C daemon waits for that too.
    pub(crate) fn sync(&mut self) -> io::Result<()> {
        self.0.sync()
    }
}

/// A datafile open for reading extents, by many threads at the same time.
#[derive(Debug)]
pub struct Extents(SharedFile);

impl Extents {
    pub fn open(dir: &TierDir, fileno: u32) -> io::Result<Self> {
        dir.open_to_read(&dir.file(FileKind::Datafile, fileno))
            .map(Self)
    }

    /// The bytes of the extent of `size` bytes at `offset`, for [`super::extent::DecodedExtent::decode`].
    /// The whole padded extent must be in the file.
    pub fn read(&self, offset: u64, size: u32) -> io::Result<Vec<u8>> {
        if !valid_extent_size(u64::from(size)) || !offset.is_multiple_of(BLOCK_SIZE as u64) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "impossible extent",
            ));
        }
        let mut block = Aligned::zeroed(block_ceil(u64::from(size)) as usize);
        if read_blocks(&self.0, offset, &mut block)? != block.bytes().len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(block.bytes()[..size as usize].to_vec())
    }
}

/// A journal v1 open for appending.
#[derive(Debug)]
pub struct Journal(Appender);

impl Journal {
    pub(crate) fn create(dir: &TierDir, fileno: u32) -> io::Result<Self> {
        let path = dir.file(FileKind::Journal, fileno);
        Appender::create(dir, &path, &superblock(JOURNAL_MAGIC, None)).map(Self)
    }

    /// Opens an existing journal whose next transaction goes at `position`.
    pub(crate) fn open(dir: &TierDir, fileno: u32, position: u64) -> io::Result<Self> {
        Appender::open(dir, &dir.file(FileKind::Journal, fileno), position).map(Self)
    }

    /// As [`Datafile::sync`].
    pub(crate) fn sync(&mut self) -> io::Result<()> {
        self.0.sync()
    }

    /// Where the next transaction goes, which is the size a journal v2 records.
    pub fn position(&self) -> u64 {
        self.0.position
    }

    /// Appends transactions together. `progress` is called whenever the disk has taken a part.
    pub fn append(
        &mut self,
        transactions: &[Transaction],
        progress: &mut dyn FnMut(),
    ) -> io::Result<()> {
        let encoded: Vec<_> = transactions.iter().map(Transaction::encode).collect();
        self.0.append(&encoded, progress).map(|_| ())
    }
}

/// Creates datafile `fileno` and its journal, or neither.
pub fn create_pair(dir: &TierDir, fileno: u32) -> io::Result<(Datafile, Journal)> {
    let datafile = Datafile::create(dir, fileno)?;
    match Journal::create(dir, fileno) {
        Ok(journal) => Ok((datafile, journal)),
        Err(error) => {
            let _ = fs::remove_file(dir.file(FileKind::Datafile, fileno));
            Err(error)
        }
    }
}

/// What a journal v2 is called while it is written. Neither daemon takes it for a database file.
const UNFINISHED: &str = ".new";

/// Writes the journal v2 of datafile `fileno`, or leaves nothing. The file gets its name only when it is complete. A file
/// that already has the name is set aside; when that is not possible nothing is written. `progress` is called whenever the disk has taken a part.
pub fn write_journal_v2(
    dir: &TierDir,
    fileno: u32,
    bytes: &[u8],
    progress: &mut dyn FnMut(),
) -> io::Result<()> {
    let path = dir.file(FileKind::JournalV2, fileno);
    let name = FileKind::JournalV2.file_name(fileno);
    let unfinished = dir.path().join(format!("{name}{UNFINISHED}"));
    let new = NewFile::create(unfinished, path.clone(), Access::Usual)?;
    write_blocks(new.file(), 0, bytes, progress)?;
    if fs::symlink_metadata(&path).is_ok() {
        dir.set_aside(FileKind::JournalV2, fileno)?;
    }
    // an index that a loss of power has damaged would hide what the journal v1 still knows
    system::sync(new.file())?;
    new.replace()
}

/// Removes the journals v2 that were being written when a daemon died, and returns those that could not be removed. They do
/// no harm.
pub(crate) fn remove_unfinished(dir: &TierDir) -> io::Result<Vec<(PathBuf, io::Error)>> {
    let mut left = Vec::new();
    for entry in fs::read_dir(dir.path())? {
        let entry = entry?;
        let name = entry.file_name();
        let journal = name.to_str().and_then(|name| name.strip_suffix(UNFINISHED));
        if matches!(
            journal.and_then(FileKind::parse),
            Some((FileKind::JournalV2, _))
        ) && let Err(error) = fs::remove_file(entry.path())
        {
            left.push((entry.path(), error));
        }
    }
    Ok(left)
}

/// A disk that fails, for tests. It is looked up by the path of the file, so that nothing of it is in the real code.
#[cfg(test)]
pub(crate) mod faults {
    use std::collections::HashMap;
    use std::sync::{Condvar, Mutex, PoisonError};

    use super::*;
    use crate::system::testing::path_of;
    pub use crate::system::testing::{DISK_BROKEN, DISK_FULL};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Fault {
        /// Writing fails with this error number.
        Write(i32),
        /// Writing does not return until the fault is gone.
        HangWrite,
        /// Writing takes so many bytes in a second.
        SlowWrite(u32),
        HangRead,
        /// Reading behind the first block fails.
        Read(i32),
        /// The next write panics.
        Panic,
        /// Writing more than this at once panics, but not that of a journal v2.
        PanicAbove(usize),
        /// The pages of the next extent that was written cannot be given to the readers.
        PanicInPublish,
    }

    static FAULTS: Mutex<Option<HashMap<PathBuf, Fault>>> = Mutex::new(None);
    static CHANGED: Condvar = Condvar::new();

    /// The disk of a tier directory has a fault until this is dropped, so that a test that fails does not wait for it.
    pub struct Broken(PathBuf);

    impl Broken {
        pub fn new(dir: &Path, fault: Fault) -> Self {
            set(dir, Some(fault));
            Self(dir.to_owned())
        }

        pub fn change(&self, fault: Fault) {
            set(&self.0, Some(fault));
        }
    }

    impl Drop for Broken {
        fn drop(&mut self) {
            set(&self.0, None);
        }
    }

    fn set(dir: &Path, fault: Option<Fault>) {
        let dir = fs::canonicalize(dir).unwrap();
        let mut faults = nd_base::lock(&FAULTS);
        let map = faults.get_or_insert_default();
        match fault {
            Some(fault) => map.insert(dir, fault),
            None => map.remove(&dir),
        };
        CHANGED.notify_all();
    }

    fn wait_while(file: &File, hangs: Fault) -> Option<Fault> {
        let path = path_of(file)?;
        let dir = path.parent()?;
        let mut faults = nd_base::lock(&FAULTS);
        loop {
            let fault = *faults.as_ref()?.get(dir)?;
            if fault != hangs {
                return Some(fault);
            }
            faults = CHANGED.wait(faults).unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub fn on_write(file: &File, bytes: usize) -> io::Result<()> {
        match wait_while(file, Fault::HangWrite) {
            Some(Fault::SlowWrite(rate)) => {
                let seconds = bytes as f64 / f64::from(rate);
                std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
                Ok(())
            }
            Some(Fault::PanicAbove(most)) if bytes > most => {
                let path = path_of(file).unwrap();
                assert!(
                    path.to_string_lossy().ends_with(UNFINISHED),
                    "a panic for the test"
                );
                Ok(())
            }
            Some(Fault::Write(code)) => Err(io::Error::from_raw_os_error(code)),
            Some(Fault::Panic) => {
                let path = path_of(file).unwrap();
                set(path.parent().unwrap(), None);
                panic!("a panic for the test");
            }
            _ => Ok(()),
        }
    }

    pub fn on_publish(dir: &Path) {
        let dir = fs::canonicalize(dir).unwrap();
        let fault = {
            let faults = nd_base::lock(&FAULTS);
            faults.as_ref().and_then(|map| map.get(&dir).copied())
        };
        if fault == Some(Fault::PanicInPublish) {
            set(&dir, None);
            panic!("a panic for the test");
        }
    }

    pub fn on_read(file: &File, offset: u64) -> io::Result<()> {
        match wait_while(file, Fault::HangRead) {
            Some(Fault::Read(code)) if offset > 0 => Err(io::Error::from_raw_os_error(code)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::faults::{Broken, Fault};
    use super::*;

    #[test]
    fn a_journal_v2_that_the_disk_does_not_take_leaves_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let dir = TierDir::new(temp.path(), false);
        fs::write(dir.file(FileKind::JournalV2, 1), "the one before").unwrap();
        let _full = Broken::new(temp.path(), Fault::Write(faults::DISK_FULL));
        let error = write_journal_v2(&dir, 1, &[0; 8192], &mut || ()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        let left = fs::read_dir(temp.path()).unwrap().count();
        assert_eq!(left, 1);
        let before = fs::read(dir.file(FileKind::JournalV2, 1)).unwrap();
        assert_eq!(before, b"the one before");
    }
}
