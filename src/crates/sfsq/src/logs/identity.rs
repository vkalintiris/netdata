//! A log record's identity: stable for as long as the record exists, and
//! unique across files and process instances.
//!
//! A [`RecordId`] is `(timestamp_ns, file, rank)`: the row's time, the full
//! [`file_registry::FileId`] of the file that holds it, and the number of
//! rows of that file with the same time that arrived before it.
//!
//! Why the rank does not change while a record moves from a WAL's tail to
//! an indexed chunk of it, and from the WAL to its sealed file:
//!
//! - arrival order is the order the WAL's frames hold the records in
//!   (frame by frame; inside a frame, resource, scope, then record). The
//!   indexing of a chunk, the indexing of the sealed file and the tail scan
//!   all read the frames in that order (`ng_index::indexing`,
//!   `populate_row_index`; [`WalScan`](super::WalScan));
//! - indexing orders rows by time with a stable sort
//!   (`sfst::row_index`, `build_time_order`), so the rows of one time keep
//!   arrival order inside an indexed part;
//! - chunks are consecutive frame ranges from the start of the WAL, fixed
//!   once complete (`wal::prefix`), the tail is the frames after them, and
//!   the sealed file indexes every frame of the same WAL under the same
//!   `FileId`.
//!
//! So the rows of one time that arrived before a row are the same set at
//! every stage, and counting them gives the same rank.
//!
//! [`FileRows`] is one file at one stage, as the timestamps of its parts in
//! arrival order: a sealed file is one indexed part; an active WAL is its
//! indexed chunks in chunk order, then its tail. A row's rank counts the rows
//! of its time in every earlier part as well as its own, so the identity of a
//! row in chunk `k` or in the tail needs the timestamps of the parts before
//! it.

use std::ops::{Range, RangeInclusive};

use rustc_hash::FxHashMap;

use super::cursor::NS_PER_S;

/// The identity of one log record. Ordered by time, then file, then rank:
/// the order the rows of a page are returned in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RecordId {
    pub timestamp_ns: i64,
    pub file: file_registry::FileId,
    /// Rows of `file` with time `timestamp_ns` that arrived before this one.
    pub rank: u32,
}

impl RecordId {
    /// The text form, `"{timestamp_ns}:{file stem}:{rank}"`. Opaque to
    /// consumers; one identity has exactly one text form.
    pub fn encode(&self) -> String {
        format!(
            "{}:{}:{}",
            self.timestamp_ns,
            self.file.to_stem(),
            self.rank
        )
    }

    /// Parse the text form. `None` for anything [`encode`](Self::encode)
    /// does not produce, including accepted spellings of the same numbers
    /// (a sign, padding): consumers compare identities as text, so a second
    /// spelling of one identity must not exist.
    pub fn decode(s: &str) -> Option<RecordId> {
        let mut fields = s.split(':');
        let timestamp_ns: i64 = fields.next()?.parse().ok()?;
        let file = file_registry::FileId::parse_stem(fields.next()?)?;
        let rank: u32 = fields.next()?.parse().ok()?;
        if fields.next().is_some() {
            return None;
        }

        let id = RecordId {
            timestamp_ns,
            file,
            rank,
        };
        (id.encode() == s).then_some(id)
    }

    /// The lowest and highest identities a file can hold, from its time
    /// range in whole seconds. A file whose range is wholly on one side of an
    /// anchor holds no row on the other side, so a page need not open it.
    /// `None` for a file with no rows.
    pub fn bounds(
        file: file_registry::FileId,
        summary: &sfst::Summary,
    ) -> Option<RangeInclusive<RecordId>> {
        if summary.record_count == 0 {
            return None;
        }

        let lowest = RecordId {
            timestamp_ns: i64::from(summary.min_timestamp_s) * NS_PER_S,
            file,
            rank: 0,
        };
        let highest = RecordId {
            timestamp_ns: i64::from(summary.max_timestamp_s) * NS_PER_S + (NS_PER_S - 1),
            file,
            rank: u32::MAX,
        };
        Some(lowest..=highest)
    }
}

/// The timestamps of one part of a file, indexed by the row's position in
/// that part.
#[derive(Debug, Clone, Copy)]
pub enum PartTimes<'a> {
    /// A sealed file or an indexed chunk: in time order, the rows of one time
    /// in arrival order (an SFST's `TIMS`, read through
    /// [`sfst::IndexReader::time_column`], which decodes only the blocks a
    /// question needs).
    Indexed(&'a sfst::TimeColumn),
    /// A WAL's tail: in arrival order ([`WalScan::timestamps`](super::WalScan::timestamps)).
    Tail(&'a [i64]),
}

impl PartTimes<'_> {
    fn at(self, position: u32) -> Result<Option<i64>, sfst::Error> {
        match self {
            PartTimes::Indexed(times) => times.at(position),
            PartTimes::Tail(times) => Ok(times.get(position as usize).copied()),
        }
    }

    /// How many rows of this part have time `ts`.
    fn count(self, ts: i64) -> Result<u32, sfst::Error> {
        match self {
            PartTimes::Indexed(times) => {
                let run = equal_run(times, ts)?;
                Ok(run.end - run.start)
            }
            PartTimes::Tail(times) => {
                let mut count = 0;
                for &t in times {
                    if t == ts {
                        count += 1;
                    }
                }
                Ok(count)
            }
        }
    }
}

/// The positions of a sorted part whose time is `ts`.
fn equal_run(times: &sfst::TimeColumn, ts: i64) -> Result<Range<u32>, sfst::Error> {
    Ok(times.lower_bound(ts)?..times.upper_bound(ts)?)
}

/// A row of a [`FileRows`]: its part and its position in that part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowAt {
    pub part: usize,
    pub position: u32,
}

/// One file at one stage: its parts in arrival order (see the module docs).
#[derive(Debug, Clone)]
pub struct FileRows<'a> {
    file: file_registry::FileId,
    parts: Vec<PartTimes<'a>>,
}

impl<'a> FileRows<'a> {
    /// A sealed file is one [`PartTimes::Indexed`]; an active WAL is one
    /// [`PartTimes::Indexed`] per chunk, in chunk order from the first, then
    /// its [`PartTimes::Tail`] if it has one. Leaving out a chunk would give
    /// the rows after it wrong ranks.
    pub fn new(file: file_registry::FileId, parts: Vec<PartTimes<'a>>) -> Self {
        Self { file, parts }
    }

    pub fn file(&self) -> file_registry::FileId {
        self.file
    }

    /// Rows of time `ts` in the parts before `part`.
    fn before(&self, part: usize, ts: i64) -> Result<u32, sfst::Error> {
        let mut count = 0;
        for &times in &self.parts[..part] {
            count += times.count(ts)?;
        }
        Ok(count)
    }

    /// The identity of the row `at`; `None` when the part or the position
    /// does not exist. An error is a part's timestamps that cannot be read.
    pub fn id(&self, at: RowAt) -> Result<Option<RecordId>, sfst::Error> {
        let Some(&times) = self.parts.get(at.part) else {
            return Ok(None);
        };
        let Some(ts) = times.at(at.position)? else {
            return Ok(None);
        };
        let local = match times {
            PartTimes::Indexed(sorted) => at.position - equal_run(sorted, ts)?.start,
            PartTimes::Tail(arrival) => {
                let mut earlier = 0;
                for &t in &arrival[..at.position as usize] {
                    if t == ts {
                        earlier += 1;
                    }
                }
                earlier
            }
        };
        Ok(Some(RecordId {
            timestamp_ns: ts,
            file: self.file,
            rank: self.before(at.part, ts)? + local,
        }))
    }

    /// The identities of every row of `part`, by position. One walk over the
    /// part, so a tail, which is not in time order, costs no more than
    /// reading its times. `None` for a part that does not exist.
    pub fn part_ids(&self, part: usize) -> Result<Option<Vec<RecordId>>, sfst::Error> {
        let Some(&times) = self.parts.get(part) else {
            return Ok(None);
        };
        let decoded;
        let positions = match times {
            PartTimes::Indexed(times) => {
                decoded = times.to_vec()?;
                &decoded[..]
            }
            PartTimes::Tail(times) => times,
        };

        // Per time: the rows of it seen so far in this part, counted from
        // the rows of it in the parts before.
        let mut next_rank: FxHashMap<i64, u32> = FxHashMap::default();
        let mut ids = Vec::with_capacity(positions.len());
        for &ts in positions {
            let rank = match next_rank.entry(ts) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(self.before(part, ts)?)
                }
            };
            ids.push(RecordId {
                timestamp_ns: ts,
                file: self.file,
                rank: *rank,
            });
            *rank += 1;
        }
        Ok(Some(ids))
    }

    /// Where the row `id` is at this stage; `None` when this file does not
    /// hold it (another file, or a row that no longer or not yet exists).
    pub fn locate(&self, id: &RecordId) -> Result<Option<RowAt>, sfst::Error> {
        if id.file != self.file {
            return Ok(None);
        }

        let ts = id.timestamp_ns;
        let mut rank = id.rank;
        for (part, &times) in self.parts.iter().enumerate() {
            match times {
                PartTimes::Indexed(sorted) => {
                    let run = equal_run(sorted, ts)?;
                    let count = run.end - run.start;
                    if rank < count {
                        return Ok(Some(RowAt {
                            part,
                            position: run.start + rank,
                        }));
                    }
                    rank -= count;
                }
                PartTimes::Tail(arrival) => {
                    for (position, &t) in arrival.iter().enumerate() {
                        if t != ts {
                            continue;
                        }
                        if rank == 0 {
                            return Ok(Some(RowAt {
                                part,
                                position: position as u32,
                            }));
                        }
                        rank -= 1;
                    }
                }
            }
        }
        Ok(None)
    }

    /// For an indexed part, the positions whose identity equals `anchor`
    /// (one, or none): the positions before the range sort before the
    /// anchor, those from its end sort after it. This is where a page that
    /// continues after the anchor, exclusive, starts in either direction.
    /// `None` for a tail, whose rows are not in time order
    /// ([`part_ids`](Self::part_ids) compares them one by one), and for a
    /// part that does not exist.
    pub fn around(
        &self,
        part: usize,
        anchor: &RecordId,
    ) -> Result<Option<Range<u32>>, sfst::Error> {
        let Some(&PartTimes::Indexed(sorted)) = self.parts.get(part) else {
            return Ok(None);
        };

        let run = equal_run(sorted, anchor.timestamp_ns)?;
        let range = match self.file.cmp(&anchor.file) {
            // Every row of this file at the anchor's time sorts before it.
            std::cmp::Ordering::Less => run.end..run.end,
            std::cmp::Ordering::Greater => run.start..run.start,
            std::cmp::Ordering::Equal => {
                // The ranks of this part's rows at that time start here.
                let first = self.before(part, anchor.timestamp_ns)?;
                let count = run.end - run.start;
                match anchor.rank.checked_sub(first) {
                    None => run.start..run.start,
                    Some(local) if local < count => run.start + local..run.start + local + 1,
                    Some(_) => run.end..run.end,
                }
            }
        };
        Ok(Some(range))
    }
}

#[cfg(test)]
mod tests;
