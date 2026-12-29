// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading files of `/proc` and `/sys` again and again.

use std::{
    borrow::Cow,
    fs::File,
    io::{self, Read},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    time::Duration,
};

/// More than any file of the kernel; a guard against a path that the user got wrong.
const MAX_SIZE: usize = 128 * 1024 * 1024;
const FIRST_SIZE: usize = 4096;

/// A file that stays open and is read as a whole each time. It keeps its memory.
#[derive(Debug)]
pub struct KeptFile {
    path: PathBuf,
    file: Option<File>,
    buffer: Vec<u8>,
    /// Some files of some kernels refuse to be read again.
    reopen: bool,
}

impl KeptFile {
    /// Fails when it cannot be opened. A module that needs the file then does not start.
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        Ok(Self {
            file: Some(open(&path)?),
            path,
            buffer: Vec::new(),
            reopen: false,
        })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The content now. After an error the next call opens the file again.
    pub fn read(&mut self) -> io::Result<&str> {
        let size = self.fill().map_err(|error| with_path(&self.path, &error))?;
        self.buffer.truncate(size);
        if std::str::from_utf8(&self.buffer).is_err() {
            self.buffer = String::from_utf8_lossy(&self.buffer)
                .into_owned()
                .into_bytes();
        }
        std::str::from_utf8(&self.buffer).map_err(io::Error::other)
    }

    fn fill(&mut self) -> io::Result<usize> {
        if !self.reopen {
            let file = match self.file.take() {
                Some(file) => file,
                None => File::open(&self.path)?,
            };
            match fill(&file, &mut self.buffer) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotSeekable | io::ErrorKind::InvalidInput
                    ) =>
                {
                    self.reopen = true;
                }
                result => {
                    let size = result?;
                    self.file = Some(file);
                    return Ok(size);
                }
            }
        }
        fill_once(File::open(&self.path)?, &mut self.buffer)
    }
}

fn with_path(path: &Path, error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn open(path: &Path) -> io::Result<File> {
    File::open(path).map_err(|error| with_path(path, &error))
}

/// Reads from the start without moving the file. The bytes after the returned size are old.
fn fill(file: &File, buffer: &mut Vec<u8>) -> io::Result<usize> {
    let mut size = 0;
    loop {
        if size == buffer.len() {
            if size >= MAX_SIZE {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            // the room that was allocated before is there already, but Rust wants it filled
            let wanted = (size * 2).max(buffer.capacity()).max(FIRST_SIZE);
            buffer.resize(wanted.min(MAX_SIZE), 0);
        }
        let Some(room) = buffer.get_mut(size..) else {
            return Ok(size);
        };
        match file.read_at(room, size as u64) {
            Ok(0) => return Ok(size),
            Ok(count) => size += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn fill_once(file: File, buffer: &mut Vec<u8>) -> io::Result<usize> {
    buffer.clear();
    file.take(MAX_SIZE as u64).read_to_end(buffer)
}

/// A whole file that is read once or seldom.
pub fn read_once(path: &Path) -> io::Result<String> {
    let mut buffer = Vec::new();
    fill_once(open(path)?, &mut buffer).map_err(|error| with_path(path, &error))?;
    Ok(match String::from_utf8_lossy(&buffer) {
        Cow::Borrowed(text) => text.to_owned(),
        Cow::Owned(text) => text,
    })
}

/// A small file with one value, as those of `/sys`. One that cannot be read and never could is left alone for a minute. One
/// that could is read again next time, as some fail now and then; after [`FAILURES`] failures in a row it too is left alone.
#[derive(Debug)]
pub struct Attribute {
    path: PathBuf,
    kept: Option<File>,
    keep: bool,
    retry_at: Option<Duration>,
    /// It was read once.
    worked: bool,
    /// In a row.
    failures: u8,
}

const RETRY_AFTER: Duration = Duration::from_secs(60);
const FAILURES: u8 = 5;

impl Attribute {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            kept: None,
            keep: false,
            retry_at: None,
            worked: false,
            failures: 0,
        }
    }
    /// Keeps it open, which makes reading faster. Mind the number of open files.
    pub fn keep_open(self, keep: bool) -> Self {
        Self { keep, ..self }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `now` is [`Tick::uptime`](crate::Tick). `parse` gets the content without the space around it.
    pub fn read<T>(&mut self, now: Duration, parse: impl FnOnce(&str) -> T) -> Option<T> {
        if self.retry_at.is_some_and(|at| now < at) {
            return None;
        }
        let mut buffer = [0; 4096];
        match self.fill(&mut buffer) {
            Ok(size) => {
                self.retry_at = None;
                self.worked = true;
                self.failures = 0;
                let text = String::from_utf8_lossy(buffer.get(..size).unwrap_or_default());
                Some(parse(text.trim()))
            }
            Err(error) => {
                self.kept = None;
                self.failures = self.failures.saturating_add(1);
                if !self.worked || self.failures >= FAILURES {
                    // said once, not at each retry of a file that stays unreadable
                    if self.retry_at.is_none() {
                        tracing::info!(source = "collector", "{}", with_path(&self.path, &error));
                    }
                    self.retry_at = Some(now + RETRY_AFTER);
                }
                None
            }
        }
    }
    /// The digits it starts with; zero when it does not start with any, as for `-1`.
    pub fn number(&mut self, now: Duration) -> Option<u64> {
        self.read(now, number)
    }

    fn fill(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let file = match self.kept.take() {
            Some(file) => file,
            None => File::open(&self.path)?,
        };
        let size = file.read_at(buffer, 0)?;
        if self.keep {
            self.kept = Some(file);
        }
        Ok(size)
    }
}

/// The digits at the start of a word; zero when there are none.
pub fn number(word: &str) -> u64 {
    nd_text::number::str2uint64(word.as_bytes()).0
}
/// As [`number`], with a sign.
pub fn signed(word: &str) -> i64 {
    nd_text::number::str2ll(word.as_bytes()).0
}
pub fn hex(word: &str) -> u64 {
    nd_text::number::str2uint64_hex(word.as_bytes()).0
}
/// Zero when it is not a number. A dot at the end is fine.
pub fn decimal(word: &str) -> f64 {
    nd_text::number::str2ndd(word.as_bytes()).0
}

/// What separates words: white space and control characters, and the characters given.
#[derive(Clone, Copy, Debug)]
pub struct Separators([bool; 128]);

impl Separators {
    pub const SPACE: Self = Self::new("");

    /// Only ASCII characters count.
    pub const fn new(more: &str) -> Self {
        let mut all = [false; 128];
        let mut at = 0;
        while at <= b' ' as usize {
            all[at] = true;
            at += 1;
        }
        all[127] = true;
        let more = more.as_bytes();
        let mut at = 0;
        while at < more.len() {
            if more[at] < 128 {
                all[more[at] as usize] = true;
            }
            at += 1;
        }
        Self(all)
    }
    fn has(&self, byte: u8) -> bool {
        self.0.get(usize::from(byte)).is_some_and(|is| *is)
    }

    /// The words of a line. Separators in a row count as one.
    pub fn words<'a>(&self, line: &'a str) -> Words<'a, '_> {
        Words {
            rest: line,
            separators: self,
        }
    }
    /// The first `N` words, or None when there are fewer. This is the way to take words by their places.
    pub fn first<'a, const N: usize>(&self, line: &'a str) -> Option<[&'a str; N]> {
        let mut words = self.words(line);
        let mut found = [""; N];
        for word in &mut found {
            *word = words.next()?;
        }
        Some(found)
    }
}

#[derive(Clone, Debug)]
pub struct Words<'a, 's> {
    rest: &'a str,
    separators: &'s Separators,
}

impl<'a> Iterator for Words<'a, '_> {
    type Item = &'a str;
    fn next(&mut self) -> Option<&'a str> {
        let bytes = self.rest.as_bytes();
        let start = bytes.iter().position(|b| !self.separators.has(*b))?;
        let length = bytes
            .iter()
            .skip(start)
            .position(|b| self.separators.has(*b))
            .unwrap_or(bytes.len() - start);
        let (word, rest) = self.rest.get(start..)?.split_at_checked(length)?;
        self.rest = rest;
        Some(word)
    }
}

/// How a key of a file goes into `S`.
pub type Key<S> = (&'static str, fn(&mut S, u64));

/// Finds the keys of files that list the same keys in the same order each time, so most of them cost one comparison.
pub struct Keys<S: 'static> {
    keys: &'static [Key<S>],
    /// What was at each place the last time, and which key it was.
    places: Vec<(Box<str>, Option<usize>)>,
}

impl<S> Keys<S> {
    pub fn new(keys: &'static [Key<S>]) -> Self {
        Self {
            keys,
            places: Vec::new(),
        }
    }

    /// Takes the pairs of a file or section. Keys that the table does not have are skipped, and a field whose key is not
    /// there keeps its value: start from `S::default()`, with an `Option` where it matters. Returns how many were found.
    pub fn read<'a>(
        &mut self,
        into: &mut S,
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> usize {
        let mut found = 0;
        for (place, (name, value)) in pairs.into_iter().enumerate() {
            let known = match self.places.get(place) {
                Some((there, known)) if **there == *name => *known,
                _ => {
                    let known = self.keys.iter().position(|(key, _)| *key == name);
                    let entry = (Box::from(name), known);
                    match self.places.get_mut(place) {
                        Some(there) => *there = entry,
                        None => self.places.push(entry),
                    }
                    known
                }
            };
            if let Some((_, set)) = known.and_then(|at| self.keys.get(at)) {
                set(into, number(value));
                found += 1;
            }
        }
        found
    }

    /// A file with one key and its value on each line.
    pub fn read_lines(&mut self, into: &mut S, text: &str, separators: &Separators) -> usize {
        let pair = |line| separators.first::<2>(line).map(|[key, value]| (key, value));
        self.read(into, text.lines().filter_map(pair))
    }
}
