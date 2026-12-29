// SPDX-License-Identifier: GPL-3.0-or-later
//! The names and the writers of the files of a tier directory.
//!
//! The C daemon never calls fsync on Linux, and neither does this.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use super::extent::{Extent, valid_extent_size};
use super::journal_v1::Transaction;
use super::{BLOCK_SIZE, block_ceil, put};

const DATAFILE_MAGIC: &[u8] = b"netdata-data-file";
const JOURNAL_MAGIC: &[u8] = b"netdata-journal-file";
const VERSION: &[u8] = b"1.0";
const MAGIC_BYTES: usize = 32;
const VERSION_BYTES: usize = 16;
/// The datafile superblock says tier 1 in every tier, and every file name starts with it.
const FILE_TIER: u8 = 1;
const WRITE_ATTEMPTS: usize = 9;
const RETRY_DELAY: Duration = Duration::from_millis(300);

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
    pub fn parse(name: &str) -> Option<(Self, u32)> {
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
    pub fn of_tier(cache_dir: &Path, tier: usize, direct_io: bool) -> Self {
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
        match fs::DirBuilder::new().mode(0o775).create(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            result => result,
        }
    }

    pub fn file(&self, kind: FileKind, fileno: u32) -> PathBuf {
        self.path.join(kind.file_name(fileno))
    }

    /// Renames an invalid file so that neither this daemon nor the C daemon takes it for a database file, and returns
    /// its new name. An older file set aside under the same number is kept.
    pub fn set_aside(&self, kind: FileKind, fileno: u32) -> io::Result<PathBuf> {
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

    /// Opens a file, without direct I/O if the filesystem refuses it.
    pub(crate) fn open(&self, path: &Path, create: bool) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(create)
            .truncate(create)
            .mode(0o600);
        if self.direct_io {
            match options.clone().custom_flags(libc::O_DIRECT).open(path) {
                Err(e) if e.raw_os_error() == Some(libc::EINVAL) => {}
                result => return result,
            }
        }
        options.open(path)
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
    pub fn copy_of(bytes: &[u8]) -> Self {
        let mut aligned = Self::zeroed(block_ceil(bytes.len() as u64) as usize);
        put(aligned.bytes_mut(), 0, bytes);
        aligned
    }
    pub fn bytes(&self) -> &[u8] {
        &self.storage[self.start..self.start + self.length]
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.storage[self.start..self.start + self.length]
    }
}

/// Reads whole blocks at `offset` and returns how many bytes the file had there.
pub(crate) fn read_blocks(file: &File, offset: u64, out: &mut Aligned) -> io::Result<usize> {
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

/// Writes with C's retry policy: some errors cannot heal and are returned at once.
fn write_blocks(file: &File, offset: u64, bytes: &Aligned) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        let Err(error) = file.write_all_at(bytes.bytes(), offset) else {
            return Ok(());
        };
        let permanent = matches!(
            error.raw_os_error(),
            Some(
                libc::ENOSPC
                    | libc::EDQUOT
                    | libc::EFBIG
                    | libc::EBADF
                    | libc::EACCES
                    | libc::EROFS
                    | libc::EINVAL
            )
        );
        if permanent || attempt == WRITE_ATTEMPTS {
            return Err(error);
        }
        attempt += 1;
        thread::sleep(RETRY_DELAY);
    }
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
pub(crate) fn has_superblock(file: &File, kind: FileKind) -> io::Result<bool> {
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
}

impl Appender {
    fn create(dir: &TierDir, path: &Path, superblock: &Aligned) -> io::Result<Self> {
        let file = dir.open(path, true)?;
        if let Err(error) = write_blocks(&file, 0, superblock) {
            drop(file);
            let _ = fs::remove_file(path);
            return Err(error);
        }
        Ok(Self {
            file,
            position: BLOCK_SIZE as u64,
        })
    }

    /// The space is taken even when the write fails.
    fn append(&mut self, bytes: &[u8]) -> io::Result<u64> {
        let block = Aligned::copy_of(bytes);
        let offset = self.position;
        self.position += block.bytes().len() as u64;
        write_blocks(&self.file, offset, &block)?;
        Ok(offset)
    }
}

/// A datafile open for appending and reading extents.
#[derive(Debug)]
pub struct Datafile(Appender);

impl Datafile {
    pub fn create(dir: &TierDir, fileno: u32) -> io::Result<Self> {
        let path = dir.file(FileKind::Datafile, fileno);
        Appender::create(dir, &path, &superblock(DATAFILE_MAGIC, Some(FILE_TIER))).map(Self)
    }

    /// Opens an existing datafile whose next extent goes at `position`.
    pub fn open(dir: &TierDir, fileno: u32, position: u64) -> io::Result<Self> {
        let file = dir.open(&dir.file(FileKind::Datafile, fileno), false)?;
        Ok(Self(Appender { file, position }))
    }

    /// Where the next extent goes.
    pub fn position(&self) -> u64 {
        self.0.position
    }

    /// Appends an extent and returns its offset.
    pub fn append(&mut self, extent: &Extent) -> io::Result<u64> {
        self.0.append(extent.bytes())
    }

    /// The bytes of the extent of `size` bytes at `offset`, for [`super::extent::DecodedExtent::decode`].
    /// The whole padded extent must be in the file.
    pub fn read_extent(&self, offset: u64, size: u32) -> io::Result<Vec<u8>> {
        if !valid_extent_size(u64::from(size)) || !offset.is_multiple_of(BLOCK_SIZE as u64) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "impossible extent",
            ));
        }
        let mut block = Aligned::zeroed(block_ceil(u64::from(size)) as usize);
        if read_blocks(&self.0.file, offset, &mut block)? != block.bytes().len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(block.bytes()[..size as usize].to_vec())
    }
}

/// A journal v1 open for appending.
#[derive(Debug)]
pub struct Journal(Appender);

impl Journal {
    pub fn create(dir: &TierDir, fileno: u32) -> io::Result<Self> {
        let path = dir.file(FileKind::Journal, fileno);
        Appender::create(dir, &path, &superblock(JOURNAL_MAGIC, None)).map(Self)
    }

    /// Opens an existing journal whose next transaction goes at `position`.
    pub fn open(dir: &TierDir, fileno: u32, position: u64) -> io::Result<Self> {
        let file = dir.open(&dir.file(FileKind::Journal, fileno), false)?;
        Ok(Self(Appender { file, position }))
    }

    /// Where the next transaction goes, which is the size a journal v2 records.
    pub fn position(&self) -> u64 {
        self.0.position
    }

    pub fn append(&mut self, transaction: &Transaction) -> io::Result<()> {
        self.0.append(&transaction.encode()).map(|_| ())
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
/// that already has the name is set aside; when that is not possible nothing is written.
pub fn write_journal_v2(dir: &TierDir, fileno: u32, bytes: &[u8]) -> io::Result<()> {
    let path = dir.file(FileKind::JournalV2, fileno);
    let name = FileKind::JournalV2.file_name(fileno);
    let unfinished = dir.path().join(format!("{name}{UNFINISHED}"));
    let write = || {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o664)
            .open(&unfinished)?
            .write_all_at(bytes, 0)?;
        if fs::symlink_metadata(&path).is_ok() {
            dir.set_aside(FileKind::JournalV2, fileno)?;
        }
        fs::rename(&unfinished, &path)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&unfinished);
    })
}

/// Removes the journals v2 that were being written when a daemon died.
pub(crate) fn remove_unfinished(dir: &TierDir) -> io::Result<()> {
    for entry in fs::read_dir(dir.path())? {
        let entry = entry?;
        let name = entry.file_name();
        let journal = name.to_str().and_then(|name| name.strip_suffix(UNFINISHED));
        if matches!(
            journal.and_then(FileKind::parse),
            Some((FileKind::JournalV2, _))
        ) {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
