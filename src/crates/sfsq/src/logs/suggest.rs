//! The completion of one key's values for the `suggest` operation: the
//! traces engine's suggestion mechanism (`crate::suggest`: the bounded set,
//! the deadline, the walk of a field's distinct values from dictionaries),
//! with the logs rule for matching and order.
//!
//! - **Matching**: a value matches when it contains the term without case
//!   (`sfst::ContainsMatcher`, the rule of the filter's `contains`); an
//!   empty term matches every value. Values that are not UTF-8 are skipped,
//!   since a condition could not name them.
//! - **Order**: values of newer files first (files in the order of
//!   [`select_newest`](super::select_newest), by their newest record), and
//!   by bytes within a file; a value is listed once, at its newest file.
//!   Long values are cut to [`crate::suggest::DISPLAY_MAX_BYTES`] and
//!   flagged; values sharing that prefix are one suggestion.
//! - **Time**: a file's values are its dictionaries' (or its tail's) whole,
//!   so a file that reaches into the window gives every value it holds,
//!   records outside the window included.
//!
//! The walk ([`SuggestWalk`]) reads files in that order, a batch at a time
//! (the caller makes each batch readable). A batch's files are read on the
//! engine's worker pool, each into a list of its own, and the lists are
//! taken in walk order: a file's values rank after those of every file
//! before it, so a value a file's own list drops (beaten by `limit` of that
//! file) could not be listed anyway, and the walk's list is what reading
//! the files one after another gives. The walk stops:
//!
//! - when the list is full and a further match was seen: once the file in
//!   which that happened is read, no later file can enter the list (its
//!   values rank after every listed one), so the list is final for the
//!   whole window;
//! - at the deadline. The files whose newest record is in the same second
//!   as the first file's are always read whole, so every call covers a part
//!   and a question continued call after call ends. After them the deadline
//!   is checked before each file and inside it; the call then covers the
//!   seconds of the files it read whole up to the first second it did not
//!   finish ([`select_newest`](super::select_newest) over those files).

use std::collections::HashMap;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use super::fileset::{FileDesc, FileSource, Selection, select_newest};
use super::filter::Level;
use super::open;
use super::workers::{Job, Pool, Taken, Units, lock, panic_message};
use crate::suggest::{Bounded, Clock, ValueScan, scan_dictionary, scan_values};

/// One suggested value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestedValue {
    /// The value, or its first [`crate::suggest::DISPLAY_MAX_BYTES`] bytes
    /// when `cut`.
    pub text: String,
    /// The text is a prefix of at least one longer value.
    pub cut: bool,
}

/// The values of the derived key `level` that contain `term` without case:
/// the six levels in their order, then `unknown`. No file is read.
pub fn suggest_levels(term: &str) -> Vec<&'static str> {
    let matcher = sfst::ContainsMatcher::new(term);
    let mut names = Vec::with_capacity(Level::ALL.len() + 1);
    for level in Level::ALL {
        names.push(level.name());
    }
    names.push("unknown");

    let mut out = Vec::new();
    for name in names {
        if matcher.as_ref().is_none_or(|m| m.is_match(name.as_bytes())) {
            out.push(name);
        }
    }
    out
}

/// Why a walk could not be set up or went on.
#[derive(Debug, thiserror::Error)]
pub enum SuggestError {
    /// The term is too long for the matcher to compile.
    #[error("the term cannot be searched (too long)")]
    Term,
    #[error("the call was cancelled")]
    Cancelled,
}

/// Why the walk stopped before reading every file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The deadline passed before the file at this position of the order
    /// was read whole.
    Deadline(usize),
    /// The list is full and final.
    Full,
}

/// The walk of one call; see the module docs.
pub struct SuggestWalk {
    /// Indices into the described files, newest first.
    order: Vec<usize>,
    /// Per position of `order`: the second of its file's newest record in
    /// the window.
    seconds: Vec<u32>,
    window: Range<u32>,
    /// The positions of the files that are always read whole.
    first_group: usize,
    field: String,
    /// `None`: the empty term, which matches every value.
    matcher: Option<sfst::ContainsMatcher>,
    /// Ranked by the position of the file the value was first seen in.
    set: Bounded<usize, ()>,
    /// The positions handed out by [`Self::next_batch`].
    handed: usize,
    /// The positions read (whole, failed or unreadable).
    read: usize,
    stop: Option<Stop>,
    failed: Vec<(usize, String)>,
    /// The most values listed.
    limit: usize,
    /// Tests: a deadline that passes once this many values were scanned.
    after_values: Option<usize>,
}

/// What a walk found.
#[derive(Debug)]
pub struct Suggestions {
    pub values: Vec<SuggestedValue>,
    /// More values matched than `limit`: the list holds the first `limit`
    /// in the order of the module docs.
    pub truncated: bool,
    /// The files whose values the list holds whole and the part of the
    /// window that makes complete: the whole window when the list is full,
    /// else the part [`select_newest`] gives for the files read before the
    /// first second not finished.
    pub selection: Selection,
    /// The walk stopped at the deadline.
    pub deadline_stopped: bool,
    /// Files that could not be read, by index of description, with the
    /// reason. Their values are missing.
    pub failed: Vec<(usize, String)>,
}

impl SuggestWalk {
    /// The walk over the files of `window` that overlap it. `field` is a
    /// stored field (not `level`, see [`suggest_levels`]); `limit` is at
    /// least one.
    pub fn new(
        files: &[FileDesc],
        window: Range<u32>,
        field: &str,
        term: &str,
        limit: usize,
    ) -> Result<Self, SuggestError> {
        let matcher = match term.is_empty() {
            true => None,
            false => Some(sfst::ContainsMatcher::new(term).ok_or(SuggestError::Term)?),
        };
        let order = select_newest(files, window.clone(), usize::MAX).taken;
        let mut seconds = Vec::with_capacity(order.len());
        for &i in &order {
            seconds.push(files[i].newest_in(&window));
        }
        let mut first_group = 0;
        while first_group < order.len() && seconds[first_group] == seconds[0] {
            first_group += 1;
        }
        Ok(Self {
            order,
            seconds,
            window,
            first_group,
            field: field.to_string(),
            matcher,
            set: Bounded::new(Some(limit.max(1))),
            limit: limit.max(1),
            handed: 0,
            read: 0,
            stop: None,
            failed: Vec::new(),
            after_values: None,
        })
    }

    /// Tests: a deadline that passes once `n` values were scanned in a
    /// file that may stop, so a stop inside a file is reproducible.
    #[doc(hidden)]
    pub fn deadline_after_values(mut self, n: usize) -> Self {
        self.after_values = Some(n);
        self
    }

    /// The files of the window, in walk order.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// The next files to make readable, at most `n`, in walk order; empty
    /// once the walk has stopped or every file was handed out. A batch is
    /// handed out only after the one before it was read.
    pub fn next_batch(&mut self, n: usize, deadline: Instant) -> Vec<usize> {
        if self.stop.is_some() {
            return Vec::new();
        }
        debug_assert_eq!(self.read, self.handed, "a batch is read before the next");
        let left = self.read < self.order.len();
        if left && self.read >= self.first_group && Instant::now() >= deadline {
            self.stop = Some(Stop::Deadline(self.read));
            return Vec::new();
        }
        let end = (self.handed + n).min(self.order.len());
        let batch = self.order[self.handed..end].to_vec();
        self.handed = end;
        batch
    }

    /// Read the batch handed out last: `files` are its readable files (by
    /// index of description), `unread` the indices of those that could not
    /// be made readable (the caller reports them). The files are read on the
    /// engine's worker pool, each into a list of its own, and the lists are
    /// taken in walk order: the walk's list is then what reading the files
    /// one after another gives. Blocking: run it off any async runtime
    /// thread.
    pub fn read_batch(
        &mut self,
        files: Vec<(usize, FileSource)>,
        unread: &[usize],
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<(), SuggestError> {
        if self.read >= self.handed || self.stop.is_some() {
            return Ok(());
        }

        let mut by_index: HashMap<usize, FileSource> = HashMap::with_capacity(files.len());
        for (index, source) in files {
            by_index.insert(index, source);
        }
        // The readable files of the batch in walk order, and per position
        // its unit.
        let mut units = Vec::new();
        let mut unit_of = HashMap::new();
        for position in self.read..self.handed {
            let index = self.order[position];
            if unread.contains(&index) {
                continue;
            }
            if let Some(source) = by_index.remove(&index) {
                unit_of.insert(position, units.len());
                units.push((position, source));
            }
        }
        let total = units.len();
        let mut results = Vec::with_capacity(total);
        for _ in 0..total {
            results.push(Mutex::new(None));
        }
        let job = Arc::new(SuggestJob {
            files: units,
            results,
            first_group: self.first_group,
            field: self.field.clone(),
            matcher: self.matcher.clone(),
            limit: self.limit,
            after_values: self.after_values,
            deadline,
            stop: cancel.child_token(),
            units: Units::new(total),
        });
        if total > 0 {
            Pool::shared().submit(Arc::clone(&job) as Arc<dyn Job>);
            job.units.wait();
        }
        if cancel.is_cancelled() {
            return Err(SuggestError::Cancelled);
        }

        while self.read < self.handed && self.stop.is_none() {
            let position = self.read;
            let index = self.order[position];
            if unread.contains(&index) {
                self.read += 1;
                continue;
            }
            let Some(&unit) = unit_of.get(&position) else {
                self.failed
                    .push((index, "the file was not made readable".to_string()));
                self.read += 1;
                continue;
            };
            match lock(&job.results[unit]).take() {
                // Not started: the deadline passed before it.
                None => self.stop = Some(Stop::Deadline(position)),
                Some(Ok(found)) if !found.whole => self.stop = Some(Stop::Deadline(position)),
                Some(Ok(found)) => {
                    self.set.absorb(found.set);
                    self.read += 1;
                }
                Some(Err(e)) => {
                    self.failed.push((index, e));
                    self.read += 1;
                }
            }
            if self.stop.is_none() && self.set.truncated {
                self.stop = Some(Stop::Full);
            }
        }
        Ok(())
    }

    /// What the walk found, over the files it was built from.
    pub fn finish(self, files: &[FileDesc]) -> Suggestions {
        let truncated = self.set.truncated;
        let mut values = Vec::new();
        for ranked in self.set.into_ranked() {
            values.push(SuggestedValue {
                text: ranked.text.into(),
                cut: ranked.cut,
            });
        }
        let (selection, deadline_stopped) = match self.stop {
            Some(Stop::Full) => {
                let taken = self.order[..self.read].to_vec();
                let selection = Selection {
                    taken,
                    covered: self.window.clone(),
                    remaining: super::fileset::Remaining::default(),
                };
                (selection, false)
            }
            Some(Stop::Deadline(position)) => {
                // The second of the file not finished is not covered: back
                // up to the first file of that second.
                let mut start = position;
                while start > 0 && self.seconds[start - 1] == self.seconds[position] {
                    start -= 1;
                }
                (select_newest(files, self.window.clone(), start), true)
            }
            None => (
                select_newest(files, self.window.clone(), self.order.len()),
                false,
            ),
        };
        Suggestions {
            values,
            truncated,
            selection,
            deadline_stopped,
            failed: self.failed,
        }
    }
}

/// What one file of a batch gave: its own list, and whether its values
/// were all offered to it.
struct FileValues {
    set: Bounded<usize, ()>,
    whole: bool,
}

/// One batch's readable files on the worker pool, a unit per file in walk
/// order, each read into a list of its own.
struct SuggestJob {
    /// The file's position in the walk order, and the file.
    files: Vec<(usize, FileSource)>,
    /// Per unit, once run.
    results: Vec<Mutex<Option<Result<FileValues, String>>>>,
    first_group: usize,
    field: String,
    matcher: Option<sfst::ContainsMatcher>,
    limit: usize,
    after_values: Option<usize>,
    deadline: Instant,
    /// Fires with the call's cancellation, and at the deadline once the
    /// files of the first group are taken: no unit starts after it.
    stop: CancellationToken,
    units: Units,
}

impl Job for SuggestJob {
    fn take(&self) -> Option<Taken> {
        let taken = self.units.take(&self.stop)?;
        let (position, _) = &self.files[taken.unit];
        if *position >= self.first_group && Instant::now() >= self.deadline {
            self.stop.cancel();
            // Not run: finished with its result left empty.
            self.units.finish();
            return self.units.take(&self.stop);
        }
        Some(taken)
    }

    fn run(&self, unit: usize, _worker: usize) {
        let (position, source) = &self.files[unit];
        let may_stop = *position >= self.first_group;
        let mut set = Bounded::new(Some(self.limit));
        let mut clock = Clock::new(may_stop.then_some(self.deadline), self.after_values);
        let read = catch_unwind(AssertUnwindSafe(|| {
            read_file(
                &mut set,
                self.matcher.as_ref(),
                &self.field,
                *position,
                source,
                may_stop,
                &mut clock,
            )
        }));
        let result = match read {
            Ok(Ok(whole)) => Ok(FileValues { set, whole }),
            Ok(Err(e)) => Err(e),
            Err(payload) => Err(format!("reading it panicked: {}", panic_message(&*payload))),
        };
        *lock(&self.results[unit]) = Some(result);
        self.units.finish();
    }
}

/// Offer the values of one file to `set`, its own list; `false` when the
/// deadline stopped it before its values were all offered.
fn read_file(
    set: &mut Bounded<usize, ()>,
    matcher: Option<&sfst::ContainsMatcher>,
    field: &str,
    position: usize,
    source: &FileSource,
    may_stop: bool,
    clock: &mut Clock,
) -> Result<bool, String> {
    for part in &source.indexed {
        let describe = || part.source.describe();
        // Once the list is full the rest of this file is read whole: a
        // later part may hold values that rank before listed ones.
        clock.armed = may_stop && !set.truncated;
        let opened = open::try_open(&part.source)
            .map_err(|e| format!("{}: cannot open: {e}", describe()))?;
        let contents = opened
            .read()
            .map_err(|e| format!("{}: cannot read: {e}", describe()))?;
        let meta = sfst::MetaReader::open_bytes(contents.bytes())
            .map_err(|e| format!("{}: {e}", describe()))?;
        let scan = scan_dictionary(&meta, field, clock, |value| {
            offer(set, matcher, position, value)
        })
        .map_err(|e| format!("{}: {e}", describe()))?;
        // A part stopped once the list is full lost nothing: its values
        // come in byte order, so the rest rank after every listed one.
        if let ValueScan::Interrupted = scan
            && !set.truncated
        {
            return Ok(false);
        }
    }
    if let Some(tail) = &source.tail {
        clock.armed = may_stop && !set.truncated;
        let scan = tail
            .scan(false)
            .map_err(|e| format!("{}: the write-ahead tail: {e}", tail.path.display()))?;
        if let Some(mut values) = scan.field_values(field) {
            // In byte order, as a dictionary gives them (see above).
            values.sort_unstable();
            let values = values.into_iter().map(str::as_bytes);
            let scan = scan_values(values, clock, |value| offer(set, matcher, position, value));
            if let ValueScan::Interrupted = scan
                && !set.truncated
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Offer `value` when it matches; `true` when the set changed.
fn offer(
    set: &mut Bounded<usize, ()>,
    matcher: Option<&sfst::ContainsMatcher>,
    position: usize,
    value: &[u8],
) -> bool {
    if let Some(m) = matcher
        && !m.is_match(value)
    {
        return false;
    }
    let Ok(text) = std::str::from_utf8(value) else {
        return false;
    };
    set.offer(text, position, ())
}

#[cfg(test)]
mod tests;
