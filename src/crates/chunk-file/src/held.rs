//! A container of which only some pieces are in memory ([`Held`]).

use std::ops::Range;
use std::sync::{Arc, Mutex};

/// The pieces of a container held in memory, for one that lies elsewhere (in
/// an object store). A read inside a piece answers from it; any other read
/// fails and its range is noted.
///
/// The user reads what it can, fetches the ranges noted
/// ([`missing`](Self::missing)), and reads again over
/// [`with`](Self::with) them. A reading that left a range noted MUST be
/// thrown away whatever it returned: a layer above may have taken the failed
/// read for something else.
pub struct Held {
    name: Arc<str>,
    len: usize,
    pieces: Vec<Piece>,
    missing: Mutex<Vec<Range<usize>>>,
}

#[derive(Clone)]
struct Piece {
    start: usize,
    bytes: Arc<[u8]>,
}

impl Held {
    /// The container `name`, of `len` bytes, none of them held.
    pub fn new(name: &str, len: usize) -> Held {
        Held {
            name: name.into(),
            len,
            pieces: Vec::new(),
            missing: Mutex::new(Vec::new()),
        }
    }

    /// These pieces and `more`, each with its start; nothing noted yet.
    pub fn with(&self, more: Vec<(usize, Vec<u8>)>) -> Held {
        let mut pieces = self.pieces.clone();
        for (start, bytes) in more {
            pieces.push(Piece {
                start,
                bytes: bytes.into(),
            });
        }
        Held {
            name: Arc::clone(&self.name),
            len: self.len,
            pieces,
            missing: Mutex::new(Vec::new()),
        }
    }

    /// What to call the container in an error.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The container's length.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes in memory.
    pub fn held_bytes(&self) -> usize {
        self.pieces.iter().map(|piece| piece.bytes.len()).sum()
    }

    /// Whether a read asked for bytes that are not held.
    pub fn lacks(&self) -> bool {
        !self.noted().is_empty()
    }

    /// The ranges asked for and not held, in order; those at most `gap` bytes
    /// apart are one.
    pub fn missing(&self, gap: usize) -> Vec<Range<usize>> {
        let mut noted = self.noted().clone();
        noted.sort_unstable_by_key(|range| (range.start, range.end));
        let mut merged: Vec<Range<usize>> = Vec::with_capacity(noted.len());
        for range in noted {
            match merged.last_mut() {
                Some(last) if range.start <= last.end.saturating_add(gap) => {
                    last.end = last.end.max(range.end);
                }
                _ => merged.push(range),
            }
        }
        merged
    }

    /// The bytes of `range`, which the caller bounds by [`len`](Self::len).
    pub(crate) fn range(&self, range: Range<usize>) -> std::io::Result<&[u8]> {
        if range.is_empty() {
            return Ok(&[]);
        }
        for piece in &self.pieces {
            if range.start >= piece.start
                && let Some(bytes) = piece
                    .bytes
                    .get(range.start - piece.start..range.end - piece.start)
            {
                return Ok(bytes);
            }
        }
        self.noted().push(range);
        Err(std::io::Error::other("bytes of the container not held"))
    }

    fn noted(&self) -> std::sync::MutexGuard<'_, Vec<Range<usize>>> {
        self.missing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Bytes;

    #[test]
    fn a_read_answers_from_a_piece_or_is_noted() {
        let data: Vec<u8> = (0..100).collect();
        let none = Held::new("a", data.len());
        assert!(Bytes::from(&none).read().is_err());
        assert_eq!(none.missing(0), [Range { start: 0, end: 100 }]);

        let held = none.with(vec![(0, data[0..10].to_vec()), (40, data[40..60].to_vec())]);
        assert!(!held.lacks());
        assert_eq!(held.held_bytes(), 30);
        let bytes = Bytes::from(&held);
        assert_eq!(bytes.len(), 100);
        assert!(bytes.get(0..101).is_none());
        for range in [0..10, 3..7, 40..60, 59..60, 25..25] {
            let got = bytes.get(range.clone()).unwrap().read().unwrap();
            assert_eq!(got, &data[range]);
        }
        let window = bytes.get(30..70).unwrap().get(12..20).unwrap();
        assert_eq!(window.read().unwrap(), &data[42..50]);
        assert!(!held.lacks());

        // Over the end of a piece, between two, before the first of them.
        for range in [90..95, 55..61, 10..12, 14..16] {
            assert!(bytes.get(range).unwrap().read().is_err());
        }
        assert!(held.lacks());
        assert_eq!(held.missing(0), [10..12, 14..16, 55..61, 90..95]);
        assert_eq!(held.missing(2), [10..16, 55..61, 90..95]);
        assert_eq!(held.missing(100), [Range { start: 10, end: 95 }]);

        let more = held.with(vec![(10, data[10..95].to_vec())]);
        assert!(!more.lacks());
        assert_eq!(
            Bytes::from(&more).get(55..61).unwrap().read().unwrap(),
            &data[55..61]
        );
    }
}
