//! What the readings of a call's remote files lacked, fetched for many files
//! together: more pieces of a file, or all of it when it needs most of itself.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use chunk_file::Held;
use file_lifecycle::remote_read::Downloads;
use futures::StreamExt;
use otel_catalog::CatalogEntry;
use sfsq::logs::{FetchPieces, Fetched, Lacking};
use tokio_util::sync::CancellationToken;

use super::fileset::{
    FileSetError, FileSets, Opened, RemotePolicy, Unread, WindowFiles, not_downloaded,
};

/// The remote files a call fetches pieces of in one round.
pub(crate) const FILES_AT_ONCE: usize = 256;

/// The first piece of a file: with it, most files need no other for a count
/// over time (the key tree ends before 112 KB in nine of ten files of 25 MB).
pub(crate) const FIRST_PIECE: usize = 128 << 10;

/// Two pieces this close are read as one: a request costs more time than the
/// bytes between them.
const GAP: usize = 64 << 10;

/// The bytes a call may hold of the files that lack pieces: what they have, and
/// what a round fetches. A file alone may exceed it, by half of its size at the
/// most. Beside them a page keeps the pieces of the files that gave its rows,
/// and a walk that counts those of the files whose matches it keeps.
const HELD_BYTES: usize = 96 << 20;

/// The rounds of pieces after which a file is read whole: each is a wait.
const ROUNDS_MAX: usize = 8;

/// Fetches what the readings of one call lacked, for the engine.
pub(crate) struct RemotePieces {
    sets: Arc<FileSets>,
    /// The files of the call, by whose index it is asked.
    set: Arc<WindowFiles>,
    cancel: CancellationToken,
    runtime: tokio::runtime::Handle,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The files read by pieces: a file may have gone to the store only after
    /// it was described.
    entries: HashMap<usize, CatalogEntry>,
    /// The rounds of pieces each file had.
    rounds: HashMap<usize, usize>,
    /// Keep downloaded files in the cache until they are read: those of the
    /// last round, which are read when the next is asked for.
    pins: Vec<file_cache::CachedFile>,
    unread: Vec<Unread>,
    /// The files the store last failed to answer for, one after another.
    unanswered: usize,
    error: Option<FileSetError>,
}

impl State {
    /// The store was asked for `files` and did not answer for `unanswered`.
    fn note(&mut self, files: usize, unanswered: usize) {
        if unanswered < files {
            self.unanswered = 0;
        } else {
            self.unanswered += files;
        }
    }

    fn note_downloads(&mut self, downloads: Downloads) {
        let Downloads {
            made,
            timed_out,
            stopped,
        } = downloads;
        // What came before the store hung says nothing about it now.
        self.note(if stopped { timed_out } else { made }, timed_out);
    }

    /// The store does not answer: it is asked for nothing more. One file
    /// proves nothing about the others.
    fn unavailable(&self) -> bool {
        self.unanswered > 1
    }
}

/// What to do with one file in a round.
#[derive(Debug, PartialEq)]
enum Plan {
    Pieces(Vec<Range<usize>>),
    Whole,
    Later,
}

/// What a file wants next: the ranges that its reading lacked, at first
/// `first` bytes; `None` when the file is better read whole.
fn wanted(held: &Held, rounds: usize, first: usize) -> Option<Vec<Range<usize>>> {
    if held.held_bytes() == 0 {
        // All of a file not much larger.
        let whole = held.len() / 2 <= first;
        return Some(vec![Range {
            start: 0,
            end: if whole { held.len() } else { first },
        }]);
    }
    let want = held.missing(GAP);
    let bytes = held.held_bytes() + total(&want);
    (rounds < ROUNDS_MAX && bytes <= held.len() / 2).then_some(want)
}

fn total(ranges: &[Range<usize>]) -> usize {
    ranges.iter().map(Range::len).sum()
}

/// Plan a round over files that hold and want so much, in their order: pieces
/// for the first of them, at least one file's and no more than keep what all of
/// them hold within `limit`; the files to read whole only once none wants
/// pieces, because they wait for room in the cache.
fn plan(files: Vec<(usize, Option<Vec<Range<usize>>>)>, limit: usize) -> Vec<Plan> {
    let mut bytes: usize = files.iter().map(|(held, _)| held).sum();
    let mut taken = 0;
    let mut full = false;
    let mut plans = Vec::with_capacity(files.len());
    for (_, want) in files {
        plans.push(match want {
            None => Plan::Whole,
            Some(want) => {
                bytes += total(&want);
                full |= taken == FILES_AT_ONCE || bytes > limit && taken > 0;
                if full {
                    Plan::Later
                } else {
                    taken += 1;
                    Plan::Pieces(want)
                }
            }
        });
    }
    if taken > 0 {
        for plan in &mut plans {
            if *plan == Plan::Whole {
                *plan = Plan::Later;
            }
        }
    }
    plans
}

impl RemotePieces {
    pub(crate) fn new(
        sets: &Arc<FileSets>,
        set: &Arc<WindowFiles>,
        cancel: &CancellationToken,
    ) -> Arc<RemotePieces> {
        Arc::new(RemotePieces {
            sets: Arc::clone(sets),
            set: Arc::clone(set),
            cancel: cancel.clone(),
            runtime: tokio::runtime::Handle::current(),
            state: Mutex::default(),
        })
    }

    /// The call reads `opened` next: serve its files, and keep those of them
    /// that the cache holds there.
    pub(crate) fn serve(&self, opened: &mut Opened) {
        let mut state = self.state();
        state.entries.extend(opened.by_pieces.drain(..));
        state.pins = std::mem::take(&mut opened.pins);
        state.note_downloads(opened.downloads);
    }

    /// How the call opens its next files when it asked for `remote`.
    pub(crate) fn policy(&self, remote: RemotePolicy) -> RemotePolicy {
        match remote {
            RemotePolicy::Fetch if self.state().unavailable() => RemotePolicy::Cached,
            _ => remote,
        }
    }

    /// What was opened is read. While a call waits for room in the cache it
    /// must hold none of it, or two calls could wait for each other.
    pub(crate) fn release(&self) {
        self.state().pins.clear();
    }

    /// The files that could not be got since this was last asked, or what ends
    /// the call.
    pub(crate) fn take_unread(&self) -> Result<Vec<Unread>, FileSetError> {
        let mut state = self.state();
        match state.error.take() {
            Some(e) => Err(e),
            None => {
                let mut unread = std::mem::take(&mut state.unread);
                unread.sort_by_key(|u| u.file);
                unread.dedup_by_key(|u| u.file);
                Ok(unread)
            }
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The pieces `wants` of the files at those places of `lacking`, all
    /// together, into `out`.
    async fn fetch_round(
        &self,
        state: &mut State,
        lacking: &[Lacking],
        wants: Vec<(usize, Vec<Range<usize>>)>,
        out: &mut [Fetched],
    ) {
        let Some(remote) = &self.sets.remote else {
            unreachable!("files read by pieces come from a remote store");
        };
        #[cfg(test)]
        self.sets.count_pieces(&wants);
        let mut failed = Vec::new();
        let files = wants.len();
        let entries = &state.entries;
        let mut fetched = futures::stream::iter(wants)
            .map(|(k, want)| async move {
                let entry = &entries[&lacking[k].file];
                (k, remote.read_pieces(entry, want).await)
            })
            .buffer_unordered(files.max(1));
        while let Some((k, read)) = fetched.next().await {
            let Lacking { file, held } = &lacking[k];
            match read {
                Ok(pieces) => {
                    *state.rounds.entry(*file).or_default() += 1;
                    let held = Arc::new(held.with(pieces));
                    out[k] = Fetched::Source(sfsq::Source::Held(held));
                }
                Err(e) => failed.push((*file, e)),
            }
        }
        drop(fetched);
        for (file, _) in &failed {
            state.unread.push(not_downloaded(*file));
        }
        let unanswered = failed.iter().filter(|(_, e)| e.unavailable).count();
        state.note(files, unanswered);
        // The store's own words are for the journal, once for the round.
        if let Some((file, e)) = failed.first() {
            tracing::warn!(
                "cannot read pieces of {} remote files, among them {}: {}",
                failed.len(),
                state.entries[file].remote_key,
                e.text
            );
        }
    }

    /// A batch of the files `whole`, places of `lacking`, through the download
    /// cache, into `out`.
    async fn fetch_whole(
        &self,
        state: &mut State,
        lacking: &[Lacking],
        whole: &[usize],
        out: &mut [Fetched],
    ) {
        let files: Vec<usize> = whole.iter().map(|&k| lacking[k].file).collect();
        let batch = self.sets.batches(&self.set, &files, RemotePolicy::Fetch)[0];
        let opened = self
            .sets
            .open(&self.set, batch, RemotePolicy::Fetch, &self.cancel)
            .await;
        for &k in &whole[..batch.len()] {
            out[k] = Fetched::Unread;
        }
        match opened {
            Ok(opened) => {
                for (file, source) in opened.files {
                    let place = files.iter().position(|&i| i == file);
                    let part = source.indexed.into_iter().next();
                    if let (Some(place), Some(part)) = (place, part) {
                        out[whole[place]] = Fetched::Source(part.source);
                    }
                }
                state.unread.extend(opened.unread);
                state.pins = opened.pins;
                state.note_downloads(opened.downloads);
            }
            Err(e) => state.error = Some(e),
        }
    }
}

impl FetchPieces for RemotePieces {
    fn fetch(&self, lacking: &[Lacking]) -> Vec<Fetched> {
        let mut state = self.state();
        state.pins.clear();
        let mut out: Vec<Fetched> = lacking.iter().map(|_| Fetched::Unread).collect();
        if state.unavailable() {
            for Lacking { file, .. } in lacking {
                state.unread.push(not_downloaded(*file));
            }
            return out;
        }
        if state.error.is_some() || self.cancel.is_cancelled() {
            return out;
        }

        let files = lacking.iter().map(|Lacking { file, held }| {
            let rounds = state.rounds.get(file).copied().unwrap_or(0);
            let want = wanted(held, rounds, self.sets.first_piece);
            (held.held_bytes(), want)
        });
        let mut pieces = Vec::new();
        let mut whole = Vec::new();
        for (k, plan) in plan(files.collect(), HELD_BYTES).into_iter().enumerate() {
            match plan {
                Plan::Pieces(want) => pieces.push((k, want)),
                Plan::Whole => whole.push(k),
                Plan::Later => out[k] = Fetched::Later,
            }
        }
        self.runtime.block_on(async {
            if whole.is_empty() {
                let fetch = self.fetch_round(&mut state, lacking, pieces, &mut out);
                tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => {}
                    _ = fetch => {}
                }
            } else {
                for &k in &whole {
                    out[k] = Fetched::Later;
                }
                self.fetch_whole(&mut state, lacking, &whole, &mut out)
                    .await;
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(range: Range<usize>) -> Vec<Range<usize>> {
        std::iter::once(range).collect()
    }

    #[test]
    fn a_round_keeps_what_is_held_within_its_limit() {
        let pieces = |want: usize| Plan::Pieces(one(0..want));
        // The files, each with what it holds and wants (nothing: read whole).
        for (files, plans) in [
            (
                vec![(10, Some(20)), (0, Some(30)), (40, Some(1))],
                vec![pieces(20), pieces(30), Plan::Later],
            ),
            // What the third holds while it waits leaves room for one.
            (
                vec![(10, Some(20)), (0, Some(30)), (60, Some(1))],
                vec![pieces(20), Plan::Later, Plan::Later],
            ),
            // The first is over the limit alone, and is read alone.
            (
                vec![(90, Some(50)), (0, Some(1))],
                vec![pieces(50), Plan::Later],
            ),
            (
                vec![(10, None), (0, Some(30))],
                vec![Plan::Later, pieces(30)],
            ),
            (vec![(90, None), (90, None)], vec![Plan::Whole, Plan::Whole]),
        ] {
            let mut asked = Vec::new();
            for (held, want) in files {
                asked.push((held, want.map(|want| one(0..want))));
            }
            assert_eq!(plan(asked, 100), plans);
        }
    }

    #[test]
    fn a_file_that_needs_most_of_itself_is_read_whole() {
        let empty = Held::new("a", 1_000);
        assert_eq!(wanted(&empty, 0, 100), Some(one(0..100)));
        assert_eq!(wanted(&empty, 0, 500), Some(one(0..1_000)));
        let mut large = Held::new("a", 10 << 20).with(vec![(0, vec![0; 100])]);
        // Two reads close together are one piece.
        for start in [1 << 20, (1 << 20) + 4_000] {
            assert!(
                chunk_file::Bytes::from(&large)
                    .get(start..start + 10)
                    .unwrap()
                    .read()
                    .is_err()
            );
        }
        assert_eq!(
            wanted(&large, 1, 100),
            Some(one(1 << 20..(1 << 20) + 4_010))
        );
        assert_eq!(wanted(&large, ROUNDS_MAX, 100), None);
        large = large.with(Vec::new());
        let most = chunk_file::Bytes::from(&large)
            .get(1 << 20..7 << 20)
            .unwrap();
        assert!(most.read().is_err());
        assert_eq!(wanted(&large, 1, 100), None);
    }
}
