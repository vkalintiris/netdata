// SPDX-License-Identifier: GPL-3.0-or-later

//! What an archive put on disk, to find out later whether it is still so.
//!
//! Releases share files, so a file that was changed in place, by an administrator or a failing disk, is changed in all
//! of them, and an update that reused it would carry the change along. The list is made while the archive is unpacked,
//! from the bytes that are written.
//!
//! It is text, one line for each entry: its kind, what it holds, and its path, with tabs between them. The digest of
//! the archive covers all of it, so no path and no link has a control character, which unpacking refuses.

use crate::digest::Digest;
use crate::sys::{DIR_MODE, Dir, IoError, Kind, is_owned};
use rustix::io::Errno;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// More than a release with the most entries, and with paths of ordinary length, needs.
pub(crate) const MAX_SIZE: u64 = 1 << 28;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Dir,
    File { program: bool, digest: Digest },
    Link(String),
}

/// One entry and its path, as a line without its end.
pub(crate) struct Line<'a>(pub &'a str, pub &'a Entry);

impl fmt::Display for Line<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let Line(path, entry) = self;
        match entry {
            Entry::Dir => write!(f, "dir\t\t{path}"),
            Entry::File { program, digest } => {
                let kind = if *program { "program" } else { "file" };
                write!(f, "{kind}\t{}\t{path}", digest.hex())
            }
            Entry::Link(target) => write!(f, "link\t{target}\t{path}"),
        }
    }
}

/// How a file differs from what was installed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileChange {
    /// Its contents, owner or mode are others, or it is of another kind.
    Changed(PathBuf),
    Missing(PathBuf),
    /// It was not part of the release.
    Added(PathBuf),
}

impl fmt::Display for FileChange {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            FileChange::Changed(path) => write!(f, "changed: {}", path.display()),
            FileChange::Missing(path) => write!(f, "missing: {}", path.display()),
            FileChange::Added(path) => write!(f, "added: {}", path.display()),
        }
    }
}

/// The entries of an archive, or of all archives of a release: they have no files in common, only directories.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Files(BTreeMap<String, Entry>);

impl FromStr for Files {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let entry = |line: &str| {
            let mut parts = line.splitn(3, '\t');
            let (kind, value, path) = (parts.next()?, parts.next()?, parts.next()?);
            let entry = match kind {
                "dir" => Entry::Dir,
                "file" | "program" => Entry::File {
                    program: kind == "program",
                    digest: Digest::from_hex(value)?,
                },
                "link" => Entry::Link(value.to_owned()),
                _ => return None,
            };
            Some((path.to_owned(), entry))
        };
        // Without its end, the last line may be only a part of what it was.
        if !text.is_empty() && !text.ends_with('\n') {
            return Err("it ends early".into());
        }
        let entries = text.lines().enumerate().map(|(i, line)| {
            entry(line).ok_or_else(|| format!("line {} is not an entry of a release", i + 1))
        });
        Ok(Files(entries.collect::<Result<_, _>>()?))
    }
}

impl Files {
    /// Compares a directory with the list. Reads all of its files.
    pub fn changes(self, tree: &Dir) -> Result<Vec<FileChange>, IoError> {
        let mut comparison = Comparison {
            expected: self.0,
            changes: Vec::new(),
        };
        comparison.walk(tree, Path::new(""))?;
        let missing = comparison.expected.into_keys();
        let mut changes = comparison.changes;
        changes.extend(missing.map(|path| FileChange::Missing(path.into())));
        changes.sort();
        Ok(changes)
    }
}

struct Comparison {
    /// What was not found yet.
    expected: BTreeMap<String, Entry>,
    changes: Vec<FileChange>,
}

impl Comparison {
    fn walk(&mut self, dir: &Dir, at: &Path) -> Result<(), IoError> {
        for name in dir.entries()? {
            let path = at.join(&name);
            let expected = path.to_str().and_then(|p| self.expected.remove(p));
            let Some(expected) = expected else {
                self.changes.push(FileChange::Added(path));
                continue;
            };
            let kind = dir.kind(&name)?;
            let same = match &expected {
                Entry::Dir => kind == Some(Kind::Dir) && dir.dir(&name)?.is_owned(DIR_MODE)?,
                Entry::Link(target) => {
                    kind == Some(Kind::Link)
                        && dir.read_link(&name)?.as_bytes() == target.as_bytes()
                }
                Entry::File { program, digest } => {
                    kind == Some(Kind::File) && is_same_file(dir, &name, *program, *digest)?
                }
            };
            if !same {
                self.changes.push(FileChange::Changed(path.clone()));
            }
            if expected == Entry::Dir && kind == Some(Kind::Dir) {
                self.walk(&dir.dir(&name)?, &path)?;
            }
        }
        Ok(())
    }
}

fn is_same_file(dir: &Dir, name: &OsStr, program: bool, digest: Digest) -> Result<bool, IoError> {
    let file = dir.open_file(name)?;
    let error = |e| IoError::new("read", &dir.join(name), e);
    if !is_owned(&file, file_mode(program)).map_err(|e| error(e.into()))? {
        return Ok(false);
    }
    holds(file, digest).map_err(error)
}

fn holds(data: impl Read, digest: Digest) -> io::Result<bool> {
    match Digest::of_reader(data) {
        Ok(found) => Ok(found == digest),
        // A bad block is a change too, and the most likely one if nobody touched the file.
        Err(e) if e.raw_os_error() == Some(Errno::IO.raw_os_error()) => Ok(false),
        Err(e) => Err(e),
    }
}

pub(crate) fn file_mode(program: bool) -> u32 {
    if program { 0o755 } else { 0o644 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_read_as_it_was_written() {
        let entries = [
            ("a", Entry::Dir),
            (
                "a/b c",
                Entry::File {
                    program: false,
                    digest: Digest::of(b"x"),
                },
            ),
            (
                "a/ö",
                Entry::File {
                    program: true,
                    digest: Digest::of(b""),
                },
            ),
            ("l", Entry::Link("a/b c".into())),
        ];
        let lines = entries.iter().map(|(p, e)| format!("{}\n", Line(p, e)));
        let text: String = lines.collect();
        let expected = entries.map(|(path, entry)| (path.to_owned(), entry));
        assert_eq!(text.parse::<Files>().unwrap(), Files(expected.into()));
        assert_eq!("".parse::<Files>().unwrap(), Files(BTreeMap::new()));
    }

    #[test]
    fn a_bad_block_is_a_change() {
        struct Broken(Errno);
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(self.0.into())
            }
        }
        let digest = Digest::of(b"x");
        assert!(holds(&b"x"[..], digest).unwrap());
        assert!(!holds(&b"y"[..], digest).unwrap());
        assert!(!holds((&b"x"[..]).chain(Broken(Errno::IO)), digest).unwrap());
        assert!(holds(Broken(Errno::NOMEM), digest).is_err());
    }
}
