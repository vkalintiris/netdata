//! Remote files read over the pieces of them that are in memory
//! ([`Source::Held`]).
//!
//! A reading takes what it has and fails where it lacks a piece. Whatever it
//! returned is thrown away, the caller's [`FetchPieces`] gets what it lacked
//! for many files together, and those files are read again. So the workers
//! never wait for the network, and how the pieces come is not known here.

use std::sync::Arc;

use chunk_file::Held;

use super::fileset::FileSource;
use crate::source::Source;

/// Gets what readings of remote files lacked.
pub trait FetchPieces: Send + Sync {
    /// What to do with each of `lacking` (at least one), in their order.
    /// Blocking, and called from the thread that drives the call, never from a
    /// worker of the engine. At least one of the answers MUST NOT be
    /// [`Fetched::Later`], and a file must at some time be given whole.
    fn fetch(&self, lacking: &[Lacking]) -> Vec<Fetched>;
}

/// A file whose reading lacked pieces.
pub struct Lacking {
    /// The index of the file's description.
    pub file: usize,
    /// What the reading had, and noted as missing.
    pub held: Arc<Held>,
}

pub enum Fetched {
    /// Read the file again, from this source.
    Source(Source),
    /// Not in this round: ask again after the files given are read.
    Later,
    /// The file could not be got. The fetcher keeps the reason: the engine
    /// names the file only where it has already promised its rows.
    Unread,
}

/// Something read from one file, which may be a remote one.
pub(super) trait ReadByPieces {
    fn file(&self) -> usize;

    /// The pieces it was read over, when the reading lacked some.
    fn lacking(&self) -> Option<Arc<Held>>;

    /// Read it from `source` the next time.
    fn read_from(&mut self, source: Source) -> std::io::Result<()>;
}

impl ReadByPieces for (usize, FileSource) {
    fn file(&self) -> usize {
        self.0
    }

    fn lacking(&self) -> Option<Arc<Held>> {
        self.1.lacking()
    }

    fn read_from(&mut self, source: Source) -> std::io::Result<()> {
        // A remote file is one sealed part.
        if let Some(part) = self.1.indexed.first_mut() {
            part.source = source;
        }
        Ok(())
    }
}

/// The files of a call that wait for pieces.
pub(super) struct Waiting<T> {
    fetcher: Option<Arc<dyn FetchPieces>>,
    files: Vec<T>,
}

impl<T: ReadByPieces> Waiting<T> {
    /// Without a `fetcher` no file can be read again.
    pub(super) fn new(fetcher: Option<Arc<dyn FetchPieces>>) -> Waiting<T> {
        Waiting {
            fetcher,
            files: Vec::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Add files whose reading lacked pieces, before those that wait: a file
    /// begun holds memory until it is read.
    pub(super) fn add(&mut self, mut files: Vec<T>) {
        files.append(&mut self.files);
        self.files = files;
    }

    pub(super) fn files(&self) -> impl Iterator<Item = usize> {
        self.files.iter().map(ReadByPieces::file)
    }

    /// Keep the files that `needed` says are still to be read.
    pub(super) fn retain(&mut self, needed: impl FnMut(&T) -> bool) {
        self.files.retain(needed);
    }

    /// One round: the files to read again, and those that cannot be read.
    pub(super) fn fetch(&mut self) -> (Vec<T>, Vec<T>) {
        let files = std::mem::take(&mut self.files);
        if files.is_empty() {
            return (Vec::new(), files);
        }
        let Some(fetcher) = &self.fetcher else {
            return (Vec::new(), files);
        };
        let mut asked = Vec::with_capacity(files.len());
        let mut lacking = Vec::with_capacity(files.len());
        let mut ready = Vec::new();
        for file in files {
            match file.lacking() {
                Some(held) => {
                    lacking.push(Lacking {
                        file: file.file(),
                        held,
                    });
                    asked.push(file);
                }
                None => ready.push(file),
            }
        }
        let mut unread = Vec::new();
        let mut fetched = fetcher.fetch(&lacking).into_iter();
        for mut file in asked {
            match fetched.next().unwrap_or(Fetched::Unread) {
                Fetched::Source(source) => match file.read_from(source) {
                    Ok(()) => ready.push(file),
                    Err(e) => {
                        tracing::warn!("sfsq: cannot open a fetched remote file: {e}");
                        unread.push(file);
                    }
                },
                Fetched::Later => self.files.push(file),
                Fetched::Unread => unread.push(file),
            }
        }
        (ready, unread)
    }
}
