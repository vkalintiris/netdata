//! Reading remote files by pieces: a file is read over the pieces of it that
//! are in memory, the pieces the reading lacked are fetched for many files
//! together, and those files are read again.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use chunk_file::Held;
use futures::StreamExt;
use otel_catalog::CatalogEntry;
use tokio_util::sync::CancellationToken;

use super::fileset::{FileSets, Unread, WindowFiles, not_downloaded};

/// The remote files a call reads by pieces at a time: with [`HELD_BYTES`],
/// bounds what it holds.
pub(crate) const FILES_AT_ONCE: usize = 256;

/// The first piece of a file: with it, most files need no other for a count
/// over time (the key tree ends before 112 KB in nine of ten files of 25 MB).
pub(crate) const FIRST_PIECE: usize = 128 << 10;

/// Two pieces this close are read as one: a request costs more time than the
/// bytes between them.
const GAP: usize = 64 << 10;

/// The bytes a call may hold of the files it reads by pieces: those of the
/// files that wait, and the pieces that the round fetches. A file alone may
/// exceed it, by half of its size at the most.
const HELD_BYTES: usize = 96 << 20;

/// The rounds of pieces after which a file is read whole: each is a wait.
const ROUNDS_MAX: usize = 8;

/// A remote file being read by pieces.
pub(crate) struct PieceFile {
    /// Its index among the call's files.
    pub(crate) file: usize,
    entry: CatalogEntry,
    held: Arc<Held>,
    /// What to fetch before the next reading.
    want: Vec<Range<usize>>,
    rounds: usize,
}

impl PieceFile {
    /// Nothing held; its first `first` bytes wanted, or all of a file not
    /// much larger.
    pub(super) fn new(file: usize, entry: CatalogEntry, first: usize) -> PieceFile {
        let len = usize::try_from(entry.size.as_u64()).unwrap_or(usize::MAX);
        let wanted = 0..if len / 2 <= first { len } else { first };
        PieceFile {
            file,
            entry,
            held: Arc::new(Held::new(len)),
            want: vec![wanted],
            rounds: 0,
        }
    }

    fn wanted_bytes(&self) -> usize {
        self.want.iter().map(Range::len).sum()
    }

    /// The file as one that the store did not give.
    pub(crate) fn unread(&self) -> Unread {
        not_downloaded(self.file)
    }

    /// The file as a reading takes it.
    pub(crate) fn source(&self, set: &WindowFiles) -> sfsq::logs::FileSource {
        sfsq::logs::FileSource {
            file: set.files[self.file].clone(),
            indexed: vec![sfsq::logs::IndexedPart {
                summary: self.entry.summary(),
                source: sfsq::Source::Held(Arc::clone(&self.held)),
            }],
            tail: None,
        }
    }

    /// Take what the last reading lacked as the next pieces to fetch; `false`
    /// when the file is better read whole.
    pub(crate) fn ask_missing(&mut self) -> bool {
        self.want = self.held.missing(GAP);
        let bytes = self.held.held_bytes() + self.wanted_bytes();
        self.rounds < ROUNDS_MAX && bytes <= self.held.len() / 2
    }
}

/// What [`FileSets::fetch_round`] did. Of a cancelled call it is empty.
#[derive(Default)]
pub(crate) struct Round {
    /// The files to read over what they now hold.
    pub(crate) files: Vec<PieceFile>,
    /// The files of which a piece could not be fetched.
    pub(crate) unread: Vec<Unread>,
    /// The store gave nothing to any of the files and does not answer: another
    /// round would wait as long for nothing.
    pub(crate) unavailable: bool,
}

/// Take the files of the next round from the front of `waiting`: at least one,
/// and no more than keep what is held, by the files left too, within `limit`.
fn cut_round(waiting: &mut VecDeque<PieceFile>, limit: usize) -> Vec<PieceFile> {
    let mut round = Vec::new();
    let mut bytes: usize = waiting.iter().map(|file| file.held.held_bytes()).sum();
    while let Some(file) = waiting.pop_front() {
        bytes += file.wanted_bytes();
        if bytes > limit && !round.is_empty() {
            waiting.push_front(file);
            break;
        }
        round.push(file);
    }
    round
}

impl FileSets {
    /// Take the files of a round from the front of `waiting` and fetch the
    /// pieces they want, all together. A cancelled call returns at once.
    ///
    /// A file read again goes back to the front, so that those begun end
    /// first.
    pub(crate) async fn fetch_round(
        &self,
        waiting: &mut VecDeque<PieceFile>,
        cancel: &CancellationToken,
    ) -> Round {
        let Some(remote) = &self.remote else {
            unreachable!("files read by pieces come from a remote store");
        };
        let files = cut_round(waiting, HELD_BYTES);
        #[cfg(test)]
        for file in &files {
            self.pieces_read
                .fetch_add(file.want.len(), std::sync::atomic::Ordering::Relaxed);
        }
        let at_once = files.len().max(1);
        let fetched = futures::stream::iter(files)
            .map(|mut file| async move {
                let want = std::mem::take(&mut file.want);
                match remote.read_pieces(&file.entry, want).await {
                    Ok(pieces) => {
                        file.held = Arc::new(file.held.with(pieces));
                        file.rounds += 1;
                        Ok(file)
                    }
                    Err(e) => Err((file, e)),
                }
            })
            .buffer_unordered(at_once)
            .collect::<Vec<_>>();
        let fetched = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Round::default(),
            fetched = fetched => fetched,
        };
        let mut round = Round::default();
        let mut failed = Vec::new();
        for file in fetched {
            match file {
                Ok(file) => round.files.push(file),
                Err((file, e)) => {
                    round.unread.push(file.unread());
                    failed.push((file, e));
                }
            }
        }
        // The store's own words are for the journal, once for the round.
        if let Some((file, e)) = failed.first() {
            tracing::warn!(
                "cannot read pieces of {} remote files, among them {}: {}",
                failed.len(),
                file.entry.remote_key,
                e.text
            );
            round.unavailable = round.files.is_empty() && failed.iter().all(|(_, e)| e.unavailable);
        }
        round
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_round_holds_no_more_than_its_limit() {
        let file = |file: usize, held: usize, want: usize| {
            let entry = CatalogEntry {
                id: file_registry::FileId::new(
                    file_registry::Identity::new(
                        file_registry::MachineId::new(uuid::Uuid::from_u128(1)).unwrap(),
                        file_registry::InstanceId::new(uuid::Uuid::from_u128(2)).unwrap(),
                    ),
                    0,
                    file as u64,
                    0,
                ),
                remote_key: String::new(),
                min_timestamp_s: 0,
                max_timestamp_s: 0,
                record_count: 0,
                content_meta: Default::default(),
                size: file_registry::ByteSize(1 << 20),
                uploaded_at_ns: file_registry::TimestampNs(0),
                remote_etag: None,
            };
            let mut made = PieceFile::new(file, entry, 1);
            made.held = Arc::new(made.held.with(vec![(0, vec![0; held])]));
            made.want = std::iter::once(held..held + want).collect();
            made
        };
        // The files, each with what it holds and wants, and the rounds.
        for (files, rounds) in [
            (
                vec![(10, 20), (0, 30), (40, 1), (0, 100)],
                vec![vec![0, 1], vec![2], vec![3]],
            ),
            // What the third holds while it waits leaves room for one.
            (vec![(10, 20), (0, 30), (60, 1)], vec![vec![0], vec![1, 2]]),
            // The first is over the limit alone, and is read alone.
            (vec![(90, 50), (0, 10)], vec![vec![0], vec![1]]),
        ] {
            let mut waiting = VecDeque::new();
            for (i, (held, want)) in files.into_iter().enumerate() {
                waiting.push_back(file(i, held, want));
            }
            let mut got = Vec::new();
            while !waiting.is_empty() {
                let round = cut_round(&mut waiting, 100);
                got.push(round.iter().map(|file| file.file).collect::<Vec<_>>());
            }
            assert_eq!(got, rounds);
        }
    }
}
