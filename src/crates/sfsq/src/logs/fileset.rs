//! The file set of one call of the new operations: which files of a window
//! a statistical call reads, the part of the window that makes exact, and
//! what is left for the calls after it.
//!
//! The rule (design 2.2, "How a statistical call is bounded"): order the
//! window's files by their newest record, take the first `n`, and set the
//! call's lower edge one second past the newest file not taken. The taken
//! files are then exactly the files that can hold records in
//! `[edge, before)`, so counts over that part are exact after opening each
//! file once.
//!
//! Everything here is plain data over file descriptions; the caller builds
//! them from its registries and opens the taken files itself
//! ([`FileSource`]).

use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use super::Source;

/// Where a file's records are, as far as choosing it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A sealed file on local disk.
    Sealed,
    /// A write-ahead file still being written or not yet indexed. Its
    /// record-time range in nanoseconds lets a part that does not reach it
    /// skip it without decoding its tail.
    Wal { min_ns: u64, max_ns: u64 },
    /// A sealed file that exists only in remote storage.
    Remote,
}

/// One file of a window, as the registries describe it without opening it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDesc {
    pub id: file_registry::FileId,
    /// The seconds of its oldest and newest record, inclusive.
    pub min_s: u32,
    pub max_s: u32,
    /// Its size on disk or in remote storage (a write-ahead file: its
    /// durable bytes).
    pub bytes: u64,
    pub kind: FileKind,
}

impl FileDesc {
    fn overlaps(&self, window: &Range<u32>) -> bool {
        file_registry::range_overlaps(window, self.min_s, self.max_s)
    }

    /// The second of its newest record inside `window`: what the rule
    /// orders by, so that a file reaching past the window does not push the
    /// edge beyond the window's end.
    pub(super) fn newest_in(&self, window: &Range<u32>) -> u32 {
        self.max_s.min(window.end - 1)
    }
}

/// What the files not yet covered hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Remaining {
    pub files: u64,
    pub bytes: u64,
}

/// The files one call reads and what that makes exact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Indices into the described files, newest first.
    pub taken: Vec<usize>,
    /// The part of the window the taken files answer exactly: from the
    /// lower edge (or the window's start) to the window's end.
    pub covered: Range<u32>,
    /// The files that can hold records in the part not covered, which the
    /// next calls open (a taken file reaching below the edge among them).
    pub remaining: Remaining,
}

impl Selection {
    /// Whether nothing of `window` is left for another call.
    pub fn complete(&self, window: &Range<u32>) -> bool {
        self.covered.start <= window.start
    }

    /// Per taken file, whether this call is its home: the call whose
    /// covered part holds the file's newest record of the question's whole
    /// `window`. A file spanning several parts is opened by each, and only
    /// its home call reports a problem with it, so that a question reports
    /// each file once.
    pub fn home(&self, files: &[FileDesc], window: &Range<u32>) -> Vec<bool> {
        let mut home = Vec::with_capacity(self.taken.len());
        for &i in &self.taken {
            let newest = files[i].newest_in(window);
            home.push(self.covered.contains(&newest));
        }
        home
    }
}

/// The newest `n` files of `window` and the edge they make exact.
///
/// `n` is a lower bound: files whose newest record is in the same second as
/// the last one taken are taken with it, since the edge can only fall
/// between seconds. Files that do not overlap the window are ignored. An
/// empty window, or one without files, is covered whole.
pub fn select_newest(files: &[FileDesc], window: Range<u32>, n: usize) -> Selection {
    let mut order: Vec<usize> = Vec::new();
    if window.start < window.end {
        for (i, file) in files.iter().enumerate() {
            if file.overlaps(&window) {
                order.push(i);
            }
        }
    }
    // Newest first; the id breaks ties so the order does not depend on the
    // registries' iteration order.
    order.sort_by(|&a, &b| {
        let (fa, fb) = (&files[a], &files[b]);
        fb.newest_in(&window)
            .cmp(&fa.newest_in(&window))
            .then_with(|| fa.id.cmp(&fb.id))
    });

    let mut taken = n.max(1).min(order.len());
    while taken < order.len()
        && files[order[taken]].newest_in(&window) == files[order[taken - 1]].newest_in(&window)
    {
        taken += 1;
    }

    let Some(&first_left) = order.get(taken) else {
        return Selection {
            taken: order,
            covered: window,
            remaining: Remaining::default(),
        };
    };
    let edge = files[first_left].newest_in(&window) + 1;
    let rest = window.start..edge;
    let mut remaining = Remaining::default();
    for &i in &order {
        if files[i].overlaps(&rest) {
            remaining.files += 1;
            remaining.bytes += files[i].bytes;
        }
    }
    order.truncate(taken);
    Selection {
        taken: order,
        covered: edge..window.end,
        remaining,
    }
}

/// How many files would fill `target` at the pace of a call that read
/// `taken` files in `elapsed`, within `[1, max]`: the count the answer's
/// continuation carries for the next call.
pub fn files_for_budget(taken: usize, elapsed: Duration, target: Duration, max: usize) -> usize {
    if taken == 0 {
        return max.max(1);
    }
    let elapsed = elapsed.as_secs_f64().max(f64::EPSILON);
    let files = (taken as f64 * target.as_secs_f64() / elapsed).floor();
    if files >= max as f64 {
        return max.max(1);
    }
    (files as usize).clamp(1, max.max(1))
}

/// One indexed part of a file: a sealed file, or one chunk of a write-ahead
/// file indexed in memory.
pub struct IndexedPart {
    pub summary: sfst::Summary,
    pub source: Source,
}

/// The not yet indexed records of a write-ahead file: a byte range to scan.
pub struct TailPart {
    pub path: PathBuf,
    pub range: wal::FrameRange,
    /// The file, opened while it was registered: when set, the tail is read
    /// through it, so a file sealed and unlinked during the call still reads
    /// (its frames never change). `None`: opened by `path` when scanned.
    pub file: Option<std::sync::Arc<std::fs::File>>,
}

impl TailPart {
    /// Scan the tail, keeping the per-row columns when `keep_ids`.
    pub fn scan(&self, keep_ids: bool) -> Result<super::WalScan, super::FlattenedScanError> {
        match &self.file {
            Some(file) => {
                let file = file.try_clone().map_err(wal::Error::from)?;
                super::WalScan::scan_flattened_range_file(file, self.range, keep_ids)
            }
            None if keep_ids => {
                super::WalScan::scan_flattened_range_with_ids(&self.path, self.range)
            }
            None => super::WalScan::scan_flattened_range(&self.path, self.range),
        }
    }
}

/// A taken file, opened for reading: its description (with the full
/// [`FileId`](file_registry::FileId) a record identity needs) and its parts
/// in the order [`FileRows`](super::FileRows) takes them: a sealed file as
/// one indexed part; a write-ahead file as its chunks from the first, then
/// its tail.
pub struct FileSource {
    pub file: FileDesc,
    pub indexed: Vec<IndexedPart>,
    pub tail: Option<TailPart>,
}

/// One field of a file, from its metadata: the highest tier any part of
/// the file gives it and the kinds of values its parts hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileField {
    pub name: String,
    pub tier: sfst::FieldTier,
    /// Empty for a field only a tail holds: a tail's scan keeps no kinds.
    pub kinds: sfst::ValueKinds,
}

/// Why a file's fields could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ReadFieldsError {
    #[error("cannot open {path}: {error}")]
    Open { path: String, error: std::io::Error },
    #[error("cannot read the metadata: {0}")]
    Metadata(#[from] sfst::Error),
    #[error("cannot scan the write-ahead tail: {0}")]
    Tail(#[from] super::FlattenedScanError),
}

/// The fields of a file, from the metadata at the front of each indexed
/// part (no position bitmap, no row) and the scan of its tail, sorted by
/// name.
pub fn read_fields(file: &FileSource) -> Result<Vec<FileField>, ReadFieldsError> {
    let mut fields: std::collections::BTreeMap<String, (sfst::FieldTier, sfst::ValueKinds)> =
        std::collections::BTreeMap::new();
    let mut add = |name: &str, tier: sfst::FieldTier, kinds: sfst::ValueKinds| {
        let entry = fields
            .entry(name.to_string())
            .or_insert((tier, sfst::ValueKinds::default()));
        entry.0 = entry.0.max(tier);
        entry.1 = entry.1.union(kinds);
    };

    for part in &file.indexed {
        // Declared outside the match: the reader borrows the image, which
        // borrows the open file.
        let opened;
        let image;
        let meta = match &part.source {
            Source::File(path) => {
                opened = std::fs::File::open(path).map_err(|error| ReadFieldsError::Open {
                    path: path.display().to_string(),
                    error,
                })?;
                image =
                    chunk_file::Image::read(&opened).map_err(|error| ReadFieldsError::Open {
                        path: path.display().to_string(),
                        error,
                    })?;
                sfst::MetaReader::open_bytes(chunk_file::Bytes::from(&image))?
            }
            Source::Memory(bytes) => sfst::MetaReader::open(bytes)?,
        };
        let kinds: std::collections::HashMap<String, sfst::ValueKinds> = meta
            .metadata()?
            .tree
            .derive_leaf_kinds()
            .into_iter()
            .collect();
        for field in meta.field_table()?.iter() {
            let field_kinds = kinds.get(&field.name).copied().unwrap_or_default();
            add(&field.name, field.tier, field_kinds);
        }
    }
    if let Some(tail) = &file.tail {
        let scan = tail.scan(false)?;
        for field in scan.field_table().iter() {
            add(&field.name, field.tier, sfst::ValueKinds::default());
        }
    }

    let mut out = Vec::with_capacity(fields.len());
    for (name, (tier, kinds)) in fields {
        out.push(FileField { name, tier, kinds });
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
