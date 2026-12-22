//! The counts a rows walk gives beside its page, from the evaluation it
//! made for the page.
//!
//! A walk learns the part its page covers only when it ends, so while it
//! reads it keeps, per file, the matches of every part that holds something
//! to count, with what reads the part again (the open part, or the scan of
//! a tail). Once the page is cut, each kept match is narrowed to the covered
//! part ([`PartMatch::narrow_indexed`], [`PartMatch::narrow_tail`]) and
//! counted as `stats` counts it ([`count_part`]), under the rules of `stats`
//! that sit around that function:
//!
//! - a file counts whole or not at all;
//! - a file outside the part, and a chunk of a write-ahead file wholly
//!   outside it, count nothing and name nothing as read by rows;
//! - the conditions an indexed part answered by reading rows are those of
//!   the parts counted.
//!
//! What is kept is capped ([`KEPT_FILES_MAX`]): past the cap the walk reads
//! no further file, as past its budget, so the page covers less and the
//! counts stay those of the part it covers.

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

use super::RowsError;
use crate::logs::cursor::NS_PER_S;
use crate::logs::fileset::FileDesc;
use crate::logs::filter::{Answered, At, FilterPlan, PartMatch};
use crate::logs::open::{self, Opened};
use crate::logs::pieces::{FetchPieces, ReadByPieces, Waiting};
use crate::logs::stats::{self, Acc, Part, Shared, Stats, StatsQuery, TimelineAsk, count_part};
use crate::logs::wal_scan::WalScan;
use crate::logs::workers::{Job, Pool, Taken, Units, in_order, lock, panic_message};
use crate::source::Source;

/// The most files a walk keeps the matches of, the files of its leading
/// second apart (a call reads those whatever it holds).
///
/// A kept sealed file holds a descriptor and one set of positions per
/// condition; a kept write-ahead file holds its chunks and the scan of its
/// tail. The walk already holds up to `limit + 1` open parts for its page
/// (501 at the largest page), so this keeps a counting walk's descriptors
/// in the same hundreds per call, and its sets, which are compressed and at
/// most a bit per record each, in megabytes. It is far above what a filter
/// that matches rarely keeps before its budget ends; it is reached by the
/// values of a key the query has a condition on, which every file read
/// holds something of.
pub(super) const KEPT_FILES_MAX: usize = 128;

/// What a walk counts of the part its page covers: the timeline and the
/// values of a `stats` call (see [`StatsQuery`]).
#[derive(Debug, Clone)]
pub struct RowsCounts {
    pub timeline: Option<TimelineAsk>,
    pub values: Vec<String>,
    pub by_limit: usize,
    pub values_limit: usize,
}

/// What a counting walk's workers share: what was asked and what is kept.
pub(super) struct Counting {
    ask: RowsCounts,
    kept: Mutex<Vec<KeptFile>>,
    /// The kept files that hold matches.
    holding: AtomicUsize,
}

impl Counting {
    pub(super) fn new(ask: RowsCounts) -> Counting {
        Counting {
            ask,
            kept: Mutex::new(Vec::new()),
            holding: AtomicUsize::new(0),
        }
    }

    /// What the walk keeps of a part's evaluation: the conditions that read
    /// rows in an indexed part, and the matches when they hold something to
    /// count (`matched`: a record meets the whole query). The values of a
    /// key are counted under the query without the key's conditions, so a
    /// part without a match can still hold records to count.
    pub(super) fn of_part(&self, found: PartMatch, matched: bool) -> (Vec<At>, Option<PartMatch>) {
        let mut searched = Vec::new();
        for (at, answered) in found.answers() {
            if answered == Answered::Rows {
                searched.push(at);
            }
        }
        let mut counts = matched;
        if !counts {
            for key in &self.ask.values {
                let conditioned = found.conditions().iter().any(|c| &c.key == key);
                if conditioned && !found.matched_without(key).is_empty() {
                    counts = true;
                    break;
                }
            }
        }
        (searched, counts.then_some(found))
    }

    /// Keep what a file's reading left to count.
    pub(super) fn keep(&self, file: KeptFile) {
        if file.indexed.is_empty() && file.tail.is_none() {
            return;
        }
        if file.holds() {
            self.holding.fetch_add(1, Ordering::Relaxed);
        }
        lock(&self.kept).push(file);
    }

    /// Whether the cap is reached: the walk then starts no further file.
    pub(super) fn full(&self) -> bool {
        self.holding.load(Ordering::Relaxed) >= KEPT_FILES_MAX
    }

    /// How many more files reach the cap, when of `read` so many are kept; no
    /// limit once it is reached: then only the leading second is still read.
    pub(super) fn files_to_full(&self, read: usize) -> usize {
        let holding = self.holding.load(Ordering::Relaxed);
        match KEPT_FILES_MAX.saturating_sub(holding) {
            0 => usize::MAX,
            _ if holding == 0 => usize::MAX,
            room => (room * read).div_ceil(holding).max(1),
        }
    }

    /// What was kept, for the page of the walk over `plan`.
    pub(super) fn page(
        &self,
        plan: FilterPlan,
        pieces: Option<Arc<dyn FetchPieces>>,
    ) -> PageCounts {
        PageCounts {
            plan,
            ask: self.ask.clone(),
            kept: std::mem::take(&mut *lock(&self.kept)),
            pieces,
        }
    }
}

/// What a walk keeps of one file it read.
pub(super) struct KeptFile {
    /// The index of the file's description.
    index: usize,
    /// The file's seconds, from its description.
    seconds: (u32, u32),
    indexed: Vec<KeptIndexed>,
    tail: Option<KeptTail>,
}

/// An indexed part: what `stats` needs of it without its matches, and its
/// matches when they hold something to count.
struct KeptIndexed {
    /// The part's seconds, from its summary.
    seconds: (u32, u32),
    searched: Vec<At>,
    matches: Option<(Arc<Opened>, String, PartMatch)>,
}

/// A tail with something to count: its scan, its description, its matches.
struct KeptTail {
    scan: Arc<WalScan>,
    description: String,
    found: PartMatch,
}

impl KeptFile {
    pub(super) fn new(index: usize, file: &FileDesc) -> KeptFile {
        KeptFile {
            index,
            seconds: (file.min_s, file.max_s),
            indexed: Vec::new(),
            tail: None,
        }
    }

    /// An indexed part as [`Counting::of_part`] left it, with the open part
    /// and its description when its matches are kept.
    pub(super) fn indexed(
        &mut self,
        summary: &sfst::Summary,
        searched: Vec<At>,
        matches: Option<(Arc<Opened>, String, PartMatch)>,
    ) {
        if searched.is_empty() && matches.is_none() {
            return;
        }
        self.indexed.push(KeptIndexed {
            seconds: (summary.min_timestamp_s, summary.max_timestamp_s),
            searched,
            matches,
        });
    }

    pub(super) fn tail(&mut self, scan: Arc<WalScan>, description: String, found: PartMatch) {
        self.tail = Some(KeptTail {
            scan,
            description,
            found,
        });
    }

    fn holds(&self) -> bool {
        self.tail.is_some() || self.indexed.iter().any(|part| part.matches.is_some())
    }
}

impl ReadByPieces for KeptFile {
    fn file(&self) -> usize {
        self.index
    }

    fn lacking(&self) -> Option<Arc<chunk_file::Held>> {
        let mut matches = self.indexed.iter().filter_map(|part| part.matches.as_ref());
        matches.find_map(|(opened, _, _)| opened.lacking())
    }

    fn read_from(&mut self, source: Source) -> std::io::Result<()> {
        // A remote file is one sealed part.
        let matches = self.indexed.first_mut().and_then(|p| p.matches.as_mut());
        if let Some((opened, _, _)) = matches {
            *opened = Arc::new(open::try_open(&source)?);
        }
        Ok(())
    }
}

/// What a page's walk kept to count, until the page's part is final.
pub(super) struct PageCounts {
    plan: FilterPlan,
    ask: RowsCounts,
    kept: Vec<KeptFile>,
    pieces: Option<Arc<dyn FetchPieces>>,
}

impl std::fmt::Debug for PageCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageCounts")
            .field("ask", &self.ask)
            .field("kept", &self.kept.len())
            .finish_non_exhaustive()
    }
}

impl PageCounts {
    /// The counts of `covered`, the part the page states, on the engine's
    /// worker pool: what `stats` counts over that part in the files read.
    pub(super) fn count(
        self,
        covered: Range<u32>,
        cancel: &CancellationToken,
    ) -> Result<Stats, RowsError> {
        let query = StatsQuery {
            plan: self.plan,
            part: covered.clone(),
            timeline: self.ask.timeline,
            values: self.ask.values,
            by_limit: self.ask.by_limit,
            values_limit: self.ask.values_limit,
        };
        let shared = Arc::new(Shared::new(&query));
        let keys = query.values.len();

        // A file outside the part is not one of a `stats` call over it.
        let mut files = Vec::new();
        for file in self.kept {
            if file_registry::range_overlaps(&covered, file.seconds.0, file.seconds.1) {
                files.push(file);
            }
        }

        let mut acc = Acc::new(keys);
        let mut waiting = Waiting::new(self.pieces);
        while !files.is_empty() || !waiting.is_empty() {
            let threads = Pool::shared().threads();
            let mut accs = Vec::with_capacity(threads);
            for _ in 0..threads {
                accs.push(Mutex::new(Acc::new(keys)));
            }
            let total = files.len();
            let job = Arc::new(CountJob {
                shared: Arc::clone(&shared),
                window: i64::from(covered.start) * NS_PER_S..i64::from(covered.end) * NS_PER_S,
                keys,
                files: files.into_iter().map(|f| Mutex::new(Some(f))).collect(),
                lacking: Mutex::new(Vec::new()),
                accs,
                cancel: cancel.clone(),
                units: Units::new(total),
            });
            Pool::shared().submit(Arc::clone(&job) as Arc<dyn Job>);
            job.units.wait();
            if cancel.is_cancelled() {
                return Err(RowsError::Cancelled);
            }
            for worker in &job.accs {
                acc.merge(std::mem::replace(&mut *lock(worker), Acc::new(keys)));
            }
            waiting.add(in_order(&job.lacking));
            let unread;
            (files, unread) = waiting.fetch();
            for file in unread {
                let reason = "it could not be fetched from the remote store to be counted";
                acc.failed(file.index, reason.to_string());
            }
        }
        Ok(stats::finish(acc, &query, &shared))
    }
}

/// The kept files of a page on the worker pool: a unit per file.
struct CountJob {
    /// Over the covered part.
    shared: Arc<Shared>,
    /// The covered part, in nanoseconds.
    window: Range<i64>,
    keys: usize,
    /// Per unit, until it runs: a file is dropped as soon as it is counted.
    files: Vec<Mutex<Option<KeptFile>>>,
    /// The files that asked for pieces not in memory, with their units.
    lacking: Mutex<Vec<(usize, KeptFile)>>,
    /// Per worker: what its units counted.
    accs: Vec<Mutex<Acc>>,
    cancel: CancellationToken,
    units: Units,
}

impl Job for CountJob {
    fn take(&self) -> Option<Taken> {
        self.units.take(&self.cancel)
    }

    fn run(&self, unit: usize, worker: usize) {
        let file = lock(&self.files[unit]).take();
        if !self.cancel.is_cancelled()
            && let Some(mut file) = file
        {
            let index = file.index;
            // A file counts whole or not at all, as in `stats`: its parts
            // are gathered apart and added only once every part is counted.
            let mut counted = Acc::new(self.keys);
            let read = catch_unwind(AssertUnwindSafe(|| {
                count_file(&mut counted, &mut file, &self.shared, &self.window)
            }));
            if file.lacking().is_some() {
                lock(&self.lacking).push((unit, file));
                self.units.finish();
                return;
            }
            let mut acc = lock(&self.accs[worker]);
            match read {
                Ok(Ok(())) => acc.merge(counted),
                Ok(Err(reason)) => acc.failed(index, reason),
                Err(payload) => acc.failed(
                    index,
                    format!("counting it panicked: {}", panic_message(&*payload)),
                ),
            }
        }
        self.units.finish();
    }
}

/// Count every kept part of one file into `acc`, each narrowed to `window`:
/// to narrow it again changes nothing, so a file that lacked pieces is counted
/// again as it is.
fn count_file(
    acc: &mut Acc,
    file: &mut KeptFile,
    shared: &Shared,
    window: &Range<i64>,
) -> Result<(), String> {
    for part in &mut file.indexed {
        // A chunk wholly outside the part is not read.
        if stats::outside(part.seconds.0, part.seconds.1, window) {
            continue;
        }
        for at in &part.searched {
            acc.searched(*at);
        }
        let Some((opened, description, found)) = &mut part.matches else {
            continue;
        };
        opened.with_reader(
            || &description,
            |reader| {
                found
                    .narrow_indexed(reader, window.clone())
                    .map_err(|e| format!("{description}: {e}"))?;
                count_part(acc, file.index, &Part::Indexed(reader), found, shared)
                    .map_err(|e| format!("{description}: {e}"))
            },
        )?;
    }
    if let Some(tail) = &mut file.tail {
        tail.found.narrow_tail(&tail.scan, window.clone());
        count_part(
            acc,
            file.index,
            &Part::Tail(&tail.scan),
            &tail.found,
            shared,
        )
        .map_err(|e| format!("{}: {e}", tail.description))?;
    }
    Ok(())
}
