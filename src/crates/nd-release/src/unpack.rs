// SPDX-License-Identifier: GPL-3.0-or-later

//! Unpacks the archive of a component: ustar in one zstd frame.
//!
//! The bytes come from a place that an unprivileged process can write, so they are hashed as they are unpacked and
//! nothing may use the result before this succeeds. The archive is read by the `tar` crate and written here, because
//! that crate's own unpacking skips or converts what it dislikes. Here, everything that is not a plain file, a
//! directory or a relative link inside the release is an error, as is everything that could be read in two ways.
//!
//! The archive decides names, contents, and whether a file can be run. Owner and mode are ours: root, 0755 or
//! 0644, no extended attributes.
//!
//! Memory is bounded by the zstd window and small buffers, disk by the limits in the release document.

use crate::digest::Digest;
use crate::document::Artifact;
use crate::files::{Entry, Line, file_mode};
use crate::sys::{DIR_MODE, Dir, IoError};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};
use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Write};
use tar::EntryType;

/// 8 MiB, what zstd uses at most without `--ultra` or `--long`.
pub(crate) const WINDOW_LOG: u32 = 23;

/// The longest path that ustar can hold.
const MAX_PATH: usize = 255;
const MAX_DEPTH: usize = 32;

const BLOCK: u64 = 512;

/// What tar programs round the size of an archive up to.
const RECORD: u64 = 20 * BLOCK;

#[derive(Debug, thiserror::Error)]
pub enum UnpackError {
    #[error("cannot read the download: {0}")]
    Read(io::Error),
    #[error("the download is damaged: it ends early, download it again")]
    Truncated,
    #[error("the download is damaged: it is longer than the release says, download it again")]
    TooLong,
    #[error(
        "the download is damaged: its digest is {found} instead of {expected}, download it again"
    )]
    Digest { expected: Digest, found: Digest },
    #[error("the archive cannot be decompressed: {0}")]
    Compression(String),
    #[error("the archive needs more than {} MiB of memory", (1 << WINDOW_LOG) >> 20)]
    Window,
    #[error("something follows the end of the archive")]
    TrailingData,
    #[error("the archive has no end")]
    NoEnd,
    #[error("the archive is not valid: {0}")]
    Archive(String),
    #[error("the archive holds more than the {0} entries the release allows")]
    TooManyEntries(u64),
    #[error("the archive holds more than the {0} bytes the release allows")]
    TooLarge(u64),
    #[error("the archive holds {path:?}: {reason}")]
    Entry { path: String, reason: EntryError },
    #[error(transparent)]
    Write(#[from] IoError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EntryError {
    #[error("it is not a plain relative path")]
    Path,
    #[error("it is neither a file, nor a directory, nor a symbolic link")]
    Kind,
    #[error("its header is not in the ustar format")]
    Format,
    #[error("its mode is not one of 0644 and 0755")]
    Mode,
    #[error("it is there twice")]
    Duplicate,
    #[error("its directory does not come before it")]
    NoDirectory,
    #[error("it links to a place outside the release")]
    Link,
    #[error("it has contents, and must not")]
    Contents,
}

/// Unpacks an archive into an empty directory and writes the list of its files. What is there after an error is for the
/// caller to remove.
pub(crate) fn unpack(
    blob: impl Read,
    artifact: &Artifact,
    into: &Dir,
    list: &mut impl Write,
) -> Result<(), UnpackError> {
    let mut source = Source {
        blob,
        left: artifact.size,
        hasher: Sha256::new(),
    };
    let result = extract(&mut source, artifact, into, list);
    if matches!(result, Err(UnpackError::Write(_))) {
        return result;
    }
    // Damage can look like anything, so it is the first thing to report.
    source.check(artifact.digest)?;
    result
}

/// The compressed bytes, hashed as they pass.
struct Source<R> {
    blob: R,
    left: u64,
    hasher: Sha256,
}

impl<R: Read> Read for Source<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.blob.read(&mut buf[..most])?;
        self.hasher.update(&buf[..n]);
        self.left -= n as u64;
        Ok(n)
    }
}

impl<R: Read> Source<R> {
    fn check(mut self, expected: Digest) -> Result<(), UnpackError> {
        io::copy(&mut self, &mut io::sink()).map_err(UnpackError::Read)?;
        if self.left > 0 {
            return Err(UnpackError::Truncated);
        }
        let more = (&mut self.blob).take(1);
        if io::copy(&mut { more }, &mut io::sink()).map_err(UnpackError::Read)? > 0 {
            return Err(UnpackError::TooLong);
        }
        let found = Digest::from(self.hasher);
        if found != expected {
            return Err(UnpackError::Digest { expected, found });
        }
        Ok(())
    }
}

type Decoder<R> = zstd::stream::read::Decoder<'static, BufReader<R>>;

/// The decompressed bytes. It keeps its own errors, because the archive reader hides what they are.
struct Stream<R: Read> {
    decoder: Decoder<R>,
    left: u64,
    /// What the release allows, for the message.
    unpacked_size: u64,
    error: Option<UnpackError>,
}

impl<R: Read> Read for Stream<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // One byte over the limit is enough to know.
        let most = buf
            .len()
            .min(usize::try_from(self.left).map_or(usize::MAX, |n| n.saturating_add(1)));
        match self.decoder.read(&mut buf[..most]) {
            Ok(n) if n as u64 > self.left => {
                self.left = 0;
                self.error = Some(UnpackError::TooLarge(self.unpacked_size));
                Err(io::Error::other("too large"))
            }
            Ok(n) => {
                self.left -= n as u64;
                Ok(n)
            }
            Err(e) => {
                let message = e.to_string();
                self.error = Some(match message.as_str() {
                    // The library has no code for it in its public interface.
                    "Frame requires too much memory for decoding" => UnpackError::Window,
                    _ => UnpackError::Compression(message),
                });
                Err(e)
            }
        }
    }
}

fn extract(
    source: &mut Source<impl Read>,
    artifact: &Artifact,
    into: &Dir,
    list: &mut impl Write,
) -> Result<(), UnpackError> {
    let compression = |e: io::Error| UnpackError::Compression(e.to_string());
    let mut decoder = Decoder::new(source).map_err(compression)?.single_frame();
    decoder.window_log_max(WINDOW_LOG).map_err(compression)?;
    // Each entry has a header and less than a block of padding.
    let most = artifact.unpacked_size + 2 * BLOCK * artifact.entries + RECORD;
    let mut stream = Stream {
        decoder,
        left: most,
        unpacked_size: artifact.unpacked_size,
        error: None,
    };

    let result =
        write_entries(&mut stream, artifact, into, list).and_then(|()| read_end(&mut stream));
    match stream.error {
        Some(error) => Err(error),
        None => {
            result?;
            // One frame was read. Another one, or anything else, would be a way to hide something.
            match stream.decoder.finish().fill_buf() {
                Ok([]) => Ok(()),
                Ok(_) => Err(UnpackError::TrailingData),
                Err(e) => Err(UnpackError::Read(e)),
            }
        }
    }
}

/// The archive ends with two blocks of zeros, of which its reader took one. More zeros fill the last record.
fn read_end(stream: &mut impl Read) -> Result<(), UnpackError> {
    let mut zeros = 0;
    let mut buf = [0; 4096];
    loop {
        match stream.read(&mut buf).map_err(archive)? {
            0 if zeros < BLOCK => return Err(UnpackError::NoEnd),
            0 => return Ok(()),
            n if buf[..n].iter().any(|b| *b != 0) => return Err(UnpackError::TrailingData),
            n => zeros += n as u64,
        }
    }
}

fn archive(e: io::Error) -> UnpackError {
    UnpackError::Archive(e.to_string())
}

fn write_entries(
    stream: &mut impl Read,
    artifact: &Artifact,
    into: &Dir,
    list: &mut impl Write,
) -> Result<(), UnpackError> {
    let mut archive_reader = tar::Archive::new(stream);
    let mut entries = 0;
    let mut bytes = 0;
    // Raw: the reader would collect the long names of GNU and PAX in memory without a limit. Here they are entries of a
    // kind that is refused.
    for entry in archive_reader.entries().map_err(archive)?.raw(true) {
        let mut entry = entry.map_err(archive)?;
        entries += 1;
        if entries > artifact.entries {
            return Err(UnpackError::TooManyEntries(artifact.entries));
        }
        bytes += entry.size().min(artifact.unpacked_size + 1);
        if bytes > artifact.unpacked_size {
            return Err(UnpackError::TooLarge(artifact.unpacked_size));
        }
        let (path, entry) = write_entry(&mut entry, into)?;
        writeln!(list, "{}", Line(&path, &entry))
            .map_err(|e| IoError::new("write the list of files of", into.path(), e))?;
    }
    Ok(())
}

fn write_entry(
    entry: &mut tar::Entry<impl Read>,
    into: &Dir,
) -> Result<(String, Entry), UnpackError> {
    let header = entry.header();
    let raw = header.path_bytes().into_owned();
    let refuse = |reason| UnpackError::Entry {
        path: String::from_utf8_lossy(&raw).into_owned(),
        reason,
    };
    if header.as_ustar().is_none() {
        return Err(refuse(EntryError::Format));
    }
    let kind = header.entry_type();
    if !matches!(
        kind,
        EntryType::Regular | EntryType::Directory | EntryType::Symlink
    ) {
        return Err(refuse(EntryError::Kind));
    }
    let parts = split(&raw, kind == EntryType::Directory).ok_or(refuse(EntryError::Path))?;
    let (name, parents) = parts.split_last().ok_or(refuse(EntryError::Path))?;
    let mode = header.mode().map_err(archive)?;
    let size = entry.size();
    if kind != EntryType::Regular && size != 0 {
        return Err(refuse(EntryError::Contents));
    }

    let mut parent = None;
    for part in parents {
        let dir = parent.as_ref().unwrap_or(into);
        // A link is not a directory here, so nothing is ever written through one.
        parent = Some(dir.dir(OsStr::new(part)).map_err(|e| {
            if e.is(Errno::NOENT) || e.is(Errno::NOTDIR) || e.is(Errno::LOOP) {
                refuse(EntryError::NoDirectory)
            } else {
                e.into()
            }
        })?);
    }
    let parent = parent.as_ref().unwrap_or(into);
    let name = OsStr::new(name);
    let taken = |e: IoError| {
        if e.is(Errno::EXIST) {
            refuse(EntryError::Duplicate)
        } else {
            e.into()
        }
    };

    let written = match kind {
        EntryType::Directory => {
            if mode != DIR_MODE {
                return Err(refuse(EntryError::Mode));
            }
            parent.make_dir(name, DIR_MODE).map_err(taken)?;
            Entry::Dir
        }
        EntryType::Regular => {
            // Not only what is refused below matters: a setuid bit here is a mistake the publisher should hear of.
            if !matches!(mode, 0o644 | 0o755) {
                return Err(refuse(EntryError::Mode));
            }
            let mut copied = None;
            parent
                .write_file(name, mode, |file| {
                    copied = Some(copy(entry, file)?);
                    Ok(())
                })
                .map_err(taken)?;
            Entry::File {
                program: mode == file_mode(true),
                digest: copied.expect("the file was written").map_err(archive)?,
            }
        }
        _ => {
            // The mode of a link means nothing, and programs write different ones.
            let target = entry.header().link_name_bytes().unwrap_or_default();
            if !stays_inside(&target, parents.len()) {
                return Err(refuse(EntryError::Link));
            }
            let target = std::str::from_utf8(&target).map_err(|_| refuse(EntryError::Link))?;
            parent.symlink(OsStr::new(target), name).map_err(taken)?;
            Entry::Link(target.to_owned())
        }
    };
    Ok((parts.join("/"), written))
}

/// Copies an entry and returns the digest of its contents. Returns errors of the file as such, but errors of the archive
/// as a value, to tell a full disk from a broken archive.
fn copy(
    entry: &mut tar::Entry<impl Read>,
    file: &mut impl Write,
) -> io::Result<io::Result<Digest>> {
    let mut left = entry.size();
    let mut hasher = Sha256::new();
    let mut buf = [0; 16 * 1024];
    while left > 0 {
        match entry.read(&mut buf) {
            Ok(0) => return Ok(Err(io::Error::other("a file ends early"))),
            Ok(n) => {
                file.write_all(&buf[..n])?;
                hasher.update(&buf[..n]);
                left -= n as u64;
            }
            Err(e) => return Ok(Err(e)),
        }
    }
    Ok(Ok(hasher.into()))
}

/// The parts of a path, if it is one that can be read in only one way.
pub(crate) fn split(path: &[u8], directory: bool) -> Option<Vec<&str>> {
    let path = std::str::from_utf8(path).ok()?;
    let path = if directory {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    let parts: Vec<&str> = path.split('/').collect();
    let plain = |part: &&str| !matches!(*part, "" | "." | "..") && !part.contains(char::is_control);
    (path.len() <= MAX_PATH && parts.len() <= MAX_DEPTH && parts.iter().all(plain)).then_some(parts)
}

/// Whether a link in a directory of this depth leads to a place inside the tree, whatever other links it passes.
///
/// `..` may only come first. There it climbs real directories, whose number is known. After a name it would climb from
/// wherever that name leads, if it is a link: `a/b/c -> ../../x` makes `a/b/c/../..` a place above the tree.
pub(crate) fn stays_inside(target: &[u8], depth: usize) -> bool {
    let Ok(target) = std::str::from_utf8(target) else {
        return false;
    };
    let parts: Vec<&str> = target.split('/').collect();
    let up = parts.iter().take_while(|p| **p == "..").count();
    let rest = parts[up..].join("/");
    up <= depth && (rest.is_empty() && up > 0 || split(rest.as_bytes(), false).is_some())
}

#[cfg(test)]
mod tests;
