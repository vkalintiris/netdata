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

use super::fileset::{FileSets, Unread, UnreadReason, WindowFiles};

/// The remote files a call reads by pieces at a time: with [`ROUND_BYTES`],
/// bounds what it holds.
pub(crate) const FILES_AT_ONCE: usize = 256;

/// The first piece of a file: with it, most files need no other for a count
/// over time (the key tree ends before 112 KB in nine of ten files of 25 MB).
pub(crate) const FIRST_PIECE: usize = 128 << 10;

/// Two pieces this close are read as one: a request costs more time than the
/// bytes between them.
const GAP: usize = 64 << 10;

/// What the files of one round may hold together, the pieces they want
/// included. The files that wait hold what they already had: a call holds
/// this twice at the most, and a first piece for each of its files.
const ROUND_BYTES: usize = 64 << 20;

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

    /// What the file holds once its wanted pieces are there.
    fn bytes(&self) -> usize {
        self.held.held_bytes() + self.want.iter().map(Range::len).sum::<usize>()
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
        self.rounds < ROUNDS_MAX && self.bytes() <= self.held.len() / 2
    }
}

/// Take the files of the next round from the front of `waiting`: at least one,
/// and no more than hold `limit` bytes together.
fn cut_round(waiting: &mut VecDeque<PieceFile>, limit: usize) -> Vec<PieceFile> {
    let mut round = Vec::new();
    let mut bytes = 0;
    while let Some(file) = waiting.pop_front() {
        bytes += file.bytes();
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
    /// pieces they want, all together. A file of which one could not be
    /// fetched is returned as unread. A cancelled call returns at once, with
    /// neither.
    ///
    /// A file read again goes back to the front, so that those begun end
    /// first.
    pub(crate) async fn fetch_round(
        &self,
        waiting: &mut VecDeque<PieceFile>,
        cancel: &CancellationToken,
    ) -> (Vec<PieceFile>, Vec<Unread>) {
        let Some(remote) = &self.remote else {
            unreachable!("files read by pieces come from a remote store");
        };
        let files = cut_round(waiting, ROUND_BYTES);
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
                    Err(e) => {
                        // The store's own words are for the journal.
                        let object = &file.entry.remote_key;
                        tracing::warn!("cannot read pieces of remote file {object}: {e}");
                        Err(Unread {
                            file: file.file,
                            reason: UnreadReason::RemoteUnavailable(
                                super::fileset::DOWNLOAD_FAILED.to_string(),
                            ),
                        })
                    }
                }
            })
            .buffer_unordered(at_once)
            .collect::<Vec<_>>();
        let fetched = tokio::select! {
            biased;
            _ = cancel.cancelled() => return (Vec::new(), Vec::new()),
            fetched = fetched => fetched,
        };
        let mut read = Vec::with_capacity(fetched.len());
        let mut unread = Vec::new();
        for file in fetched {
            match file {
                Ok(file) => read.push(file),
                Err(file) => unread.push(file),
            }
        }
        (read, unread)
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
            made.want = vec![held..held + want];
            made
        };
        let mut waiting = VecDeque::from([
            file(0, 10, 20),
            file(1, 0, 30),
            file(2, 40, 1),
            file(3, 200, 1),
            file(4, 0, 100),
        ]);
        let mut rounds = Vec::new();
        while !waiting.is_empty() {
            let mut round = Vec::new();
            for file in cut_round(&mut waiting, 100) {
                round.push(file.file);
            }
            rounds.push(round);
        }
        // The fourth is over the limit alone, and is read alone.
        assert_eq!(rounds, [vec![0, 1], vec![2], vec![3], vec![4]]);
    }
}
