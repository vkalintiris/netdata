//! How the logs engine gets a source's bytes, with its historical
//! **log-and-degrade** failure policy: a source that fails to open or read
//! is logged and contributes nothing, so one bad source never sinks a
//! query. (The traces engine does not share this shape: it maps its files
//! through `crate::source` and reports a failure as an explicit
//! partial-result reason.)
//!
//! A sealed SFST is opened and read with `pread`, only the ranges the query
//! decodes, large ones from a mapping ([`chunk_file::Image`]): mapping each
//! file of a window took the process's memory-map lock twice per file, and
//! the workers queued on it.
//! An in-memory candidate (an SFST indexed from a chunk of an active WAL)
//! shares its bytes by refcount; WAL tails are row-scanned, not read here.
//!
//! The evaluation of a source (`evaluate.rs`) opens it once, reads its
//! statistics and page candidates through one image, and hands the open
//! file to the running page only while the source owns a page cursor: an
//! open file keeps an SFST unlinked by retention mid-query readable.

use std::fs::File;
use std::sync::Arc;

use crate::source::Source;

/// A source opened: a sealed file, an in-memory chunk image, or the pieces
/// held of a remote file.
pub(super) enum Opened {
    File(File),
    Memory(Arc<Vec<u8>>),
    Held(Arc<chunk_file::Held>),
}

/// What an [`Opened`] source reads through: an image of the file, the
/// in-memory bytes, or the pieces.
pub(super) enum Contents<'f> {
    Image(chunk_file::Image<'f>),
    Memory(&'f [u8]),
    Held(&'f chunk_file::Held),
}

/// Open a candidate's [`Source`], logging and returning `None` on failure:
/// callers swap in an empty shard or skip the source.
pub(super) fn open(source: &Source) -> Option<Opened> {
    try_open(source)
        .inspect_err(|e| tracing::warn!("sfsq: failed to open {}: {e}", source.describe()))
        .ok()
}

/// Open a [`Source`] for the new operations, which report a failure in their
/// answer instead of logging it.
pub(super) fn try_open(source: &Source) -> std::io::Result<Opened> {
    match source {
        Source::File(path) => {
            let file = File::open(path)?;
            advise_random(&file);
            Ok(Opened::File(file))
        }
        Source::Memory(bytes) => Ok(Opened::Memory(Arc::clone(bytes))),
        Source::Held(held) => Ok(Opened::Held(Arc::clone(held))),
    }
}

/// [`try_open`], a failure said as an issue detail of the source
/// `describe` names. `describe` runs on failure only: naming a file
/// allocates.
pub(super) fn try_open_described<D: std::fmt::Display>(
    source: &Source,
    describe: impl Fn() -> D,
) -> Result<Opened, String> {
    try_open(source).map_err(|e| format!("{}: cannot open: {e}", describe()))
}

/// Tell the kernel not to read ahead around this file's reads: a query
/// reads a few small ranges of most files, and from a cold disk readahead
/// read several times what it asked for. A best-effort hint, and a no-op
/// off Linux: macOS has no `posix_fadvise`.
fn advise_random(file: &File) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open for the call; the advice reads no
        // memory and changes only the kernel's readahead for this open file.
        let rc = unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM) };
        if rc != 0 {
            tracing::debug!("sfsq: posix_fadvise(RANDOM) failed: {rc}");
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
}

impl Opened {
    /// The pieces of a remote file when a reading asked for others.
    pub(super) fn lacking(&self) -> Option<Arc<chunk_file::Held>> {
        match self {
            Opened::Held(held) if held.lacks() => Some(Arc::clone(held)),
            _ => None,
        }
    }

    /// The source for another reading of its own: what that one lacks is not
    /// noted here.
    pub(super) fn apart(self: &Arc<Self>) -> Arc<Opened> {
        match &**self {
            Opened::Held(held) => Arc::new(Opened::Held(Arc::new(held.with(Vec::new())))),
            _ => Arc::clone(self),
        }
    }

    /// Start reading the source: for a file, its length and its front.
    pub(super) fn read(&self) -> std::io::Result<Contents<'_>> {
        match self {
            Opened::File(file) => chunk_file::Image::read(file).map(Contents::Image),
            Opened::Memory(bytes) => Ok(Contents::Memory(bytes)),
            Opened::Held(held) => Ok(Contents::Held(held)),
        }
    }

    /// Read and parse the part, and run `f` on its reader. A failure to
    /// read or parse is said as an issue detail of the part `describe`
    /// names, which runs on failure only.
    pub(super) fn with_reader<T, D: std::fmt::Display>(
        &self,
        describe: impl Fn() -> D,
        f: impl FnOnce(&sfst::IndexReader<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let contents = self
            .read()
            .map_err(|e| format!("{}: cannot read: {e}", describe()))?;
        let reader = sfst::IndexReader::open_bytes(contents.bytes())
            .map_err(|e| format!("{}: {e}", describe()))?;
        f(&reader)
    }
}

impl Contents<'_> {
    pub(super) fn bytes(&self) -> chunk_file::Bytes<'_> {
        match self {
            Contents::Image(image) => chunk_file::Bytes::from(image),
            Contents::Memory(bytes) => chunk_file::Bytes::Slice(bytes),
            Contents::Held(held) => chunk_file::Bytes::from(*held),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The logs contract this module keeps: a source that fails to open
    /// degrades to `None` (logged), it does not error.
    #[test]
    fn failure_degrades_to_none() {
        let missing = Source::File(std::path::PathBuf::from("/nonexistent/sfsq-logs-open-test"));
        assert!(open(&missing).is_none());
    }

    /// The property the page rests on: a source opened during a query keeps
    /// serving after retention unlinks its file.
    #[test]
    fn an_open_file_survives_unlink() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("victim.sfst");
        std::fs::write(&path, b"bytes that outlive the unlink").unwrap();

        let opened = open(&Source::File(path.clone())).unwrap();
        std::fs::remove_file(&path).unwrap();

        let contents = opened.read().unwrap();
        assert_eq!(
            contents.bytes().read().unwrap(),
            b"bytes that outlive the unlink"
        );
        assert!(open(&Source::File(path)).is_none());
    }

    /// An in-memory chunk is shared, not copied.
    #[test]
    fn memory_source_is_shared() {
        let bytes = Arc::new(b"chunk image".to_vec());
        let opened = open(&Source::Memory(Arc::clone(&bytes))).unwrap();
        assert_eq!(Arc::strong_count(&bytes), 2);
        assert_eq!(
            opened.read().unwrap().bytes().read().unwrap(),
            b"chunk image"
        );
    }
}
