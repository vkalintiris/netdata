//! The inverted-aware bitmap layer over the raw tree: `Bitmap` pairs a
//! `RawBitmap` 8-way bit-tree descriptor with an `inverted` flag, so the
//! stored tree may encode either the set bits or their complement — sparse
//! sets pay only for their bits, dense sets only for their holes, and the
//! accessors and boolean ops flip meaning on the flag, keeping the choice of
//! representation invisible to callers. Tree bytes never live in the
//! descriptor: every method takes the external `&[u8]` / `&mut Vec<u8>` the
//! caller owns, so a `Bitmap` is a freely copyable, shareable handle.
//!
//! `and`/`or`/`and_not` dispatch on the two `inverted` flags (De Morgan
//! tables on those methods) to compute over the stored trees and return the
//! result in whichever form is natural. The convention callers can build on
//! — sfst's `PosSet` does (sfst/src/index_reader.rs `PosSet`) — is that the
//! bytes a call appends to `out` are exactly the result's tree bytes, so the
//! caller can swap its buffer wholesale after every call.
//!
//! Point mutation (`insert`/`remove`/`remove_range`), `min`/`max` and the
//! serialize/deserialize pair live on `RawBitmap` (raw.rs), which knows
//! nothing about inversion; this layer adds the inverted-aware query and
//! boolean surface instead. Consumers (grep-verified): sfst encodes value
//! bitmaps with `from_sorted_iter`/`from_sorted_iter_complemented`
//! (sfst/src/index_writer.rs `remap_one_bitmap`) and `from_range`
//! (sfst/src/index_reader.rs `PosSet::range`), and persists them as
//! descriptor + tree bytes (sfst/src/schema.rs `BitmapValue`); sfsq and
//! otel-ledger touch `Bitmap` from tests only (sfsq/tests/common/mod.rs
//! `legacy_sfst_source`, otel-ledger/src/ledger/rpc/logs/handler/tests.rs
//! `bitmap_with`). The `serde` derive
//! covers the descriptor only — tree bytes ride along in the consumer's
//! payload beside it; the `roaring` feature (roaring.rs) bridges
//! `RoaringBitmap` and feeds the differential fuzz target
//! fuzz/fuzz_targets/against_roaring.rs.
use crate::ceil_log8;
use crate::raw::{Iter, RawBitmap};

/// Bytes in the canonical tree holding every value of `0..universe_size`:
/// one node per distinct prefix at each height, `ceil(universe / 8^h)` for
/// `h = 1..=levels`. Equals `estimate_data_size(universe_size,
/// 0..universe_size)` (lib.rs) in O(levels) instead of O(universe).
pub(crate) fn full_tree_len(universe_size: u32) -> usize {
    let mut total = 0;
    for height in 1..=ceil_log8(universe_size) {
        total += (universe_size as u64).div_ceil(1u64 << (3 * height)) as usize;
    }
    total
}

/// A bitmap that may store its complement for better compression: a
/// [`RawBitmap`] tree plus an `inverted` flag, with every accessor flipping
/// meaning when the flag is set. Sparse bitmaps store their set bits
/// directly; dense ones store the holes (`from_range` picks automatically,
/// `full` stores nothing at all).
///
/// A lightweight `Copy` descriptor: the tree bytes live in the external
/// `&[u8]` / `&mut Vec<u8>` each method takes, so copies share data.
#[derive(Copy, Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Bitmap {
    inner: RawBitmap,
    inverted: bool,
}

impl Bitmap {
    /// Create an empty bitmap (no bits set).
    pub fn empty(universe_size: u32) -> Self {
        Self {
            inner: RawBitmap::empty(universe_size),
            inverted: false,
        }
    }

    /// Create a full bitmap (all bits set). Nothing is stored: `full` is an
    /// inverted descriptor over an empty tree, so it needs no tree bytes.
    pub fn full(universe_size: u32) -> Self {
        Self {
            inner: RawBitmap::empty(universe_size),
            inverted: true,
        }
    }

    /// Build from a sorted iterator of **set** values, appending tree bytes
    /// to `out`. Values must be ascending and within the universe — neither
    /// is checked (`RawBitmap::from_sorted_iter` trusts its input).
    pub fn from_sorted_iter(
        iter: impl Iterator<Item = u32>,
        universe_size: u32,
        out: &mut Vec<u8>,
    ) -> Self {
        Self {
            inner: RawBitmap::from_sorted_iter(iter, universe_size, out),
            inverted: false,
        }
    }

    /// Build from a sorted iterator of the values the bitmap does **not**
    /// contain (they become the stored tree), appending tree bytes to `out`;
    /// the result is inverted. Same ascending/universe requirements as
    /// [`from_sorted_iter`](Self::from_sorted_iter).
    pub fn from_sorted_iter_complemented(
        complement_iter: impl Iterator<Item = u32>,
        universe_size: u32,
        out: &mut Vec<u8>,
    ) -> Self {
        Self {
            inner: RawBitmap::from_sorted_iter(complement_iter, universe_size, out),
            inverted: true,
        }
    }

    /// The universe size (exclusive upper bound on values).
    pub fn universe_size(&self) -> u32 {
        self.inner.universe_size()
    }

    /// Test whether `value` is in the bitmap. Values at or past the
    /// universe size return `false` — checked before the inversion is
    /// applied, so both representations agree.
    pub fn contains(&self, data: &[u8], value: u32) -> bool {
        if value >= self.inner.universe_size() {
            return false;
        }
        self.inner.contains(data, value) ^ self.inverted
    }

    /// Count the number of set bits. For the inverted form this is the
    /// universe size minus the stored complement's population.
    pub fn len(&self, data: &[u8]) -> u64 {
        if self.inverted {
            self.inner.universe_size() as u64 - self.inner.len(data)
        } else {
            self.inner.len(data)
        }
    }

    /// Returns `true` if no bits are set. For the inverted form that means
    /// the stored tree holds the whole universe. Every node of a valid tree
    /// is also a node of that full tree, so a blob of any other length is
    /// rejected without a walk; a blob of the full length can still miss
    /// values (a leaf keeps another bit), so only then is the tree counted.
    /// `and`/`or` check both operands here, and sfst's `PosSet::is_empty`
    /// (sfst/src/index_reader.rs) delegates here.
    pub fn is_empty(&self, data: &[u8]) -> bool {
        if self.inverted {
            let universe = self.inner.universe_size();
            data.len() == full_tree_len(universe) && self.inner.len(data) == universe as u64
        } else {
            self.inner.is_empty(data)
        }
    }

    /// Whether this bitmap uses inverted (complemented) representation.
    pub fn is_inverted(&self) -> bool {
        self.inverted
    }

    /// The complement over the universe. Free: the descriptor flips its
    /// `inverted` flag and keeps sharing the caller's existing tree bytes —
    /// nothing is copied or rebuilt.
    pub fn complement(&self) -> Bitmap {
        Bitmap {
            inner: self.inner,
            inverted: !self.inverted,
        }
    }

    /// Difference (`self \ other`) via `self ∩ complement(other)` —
    /// the [`and`](Self::and) dispatch already handles every
    /// inverted-flag combination.
    pub fn and_not(&self, a: &[u8], other: &Bitmap, b: &[u8], out: &mut Vec<u8>) -> Bitmap {
        self.and(a, &other.complement(), b, out)
    }

    /// Access the underlying raw bitmap descriptor — the *stored* tree. For
    /// an inverted bitmap this describes the complement, so it must be
    /// paired with the same tree bytes this bitmap reads.
    pub fn inner(&self) -> RawBitmap {
        self.inner
    }

    /// Build a bitmap with all values in the given range set, appending
    /// tree bytes to `out`. The end bound is clamped to the universe size;
    /// a range that is empty or starts at/after the clamped end yields an
    /// empty bitmap. Ranges covering more than half the universe store
    /// their complement `[0, start) ∪ [end, universe)` instead (the
    /// descriptor comes back inverted), the density trade
    /// [`from_sorted_iter_complemented`](Self::from_sorted_iter_complemented)
    /// makes for value lists. Either form is written range-wise
    /// (`RawBitmap::from_disjoint_ranges`), so cost tracks the stored
    /// bytes, not the range length.
    pub fn from_range(
        range: impl std::ops::RangeBounds<u32>,
        universe_size: u32,
        out: &mut Vec<u8>,
    ) -> Self {
        use std::ops::Bound;

        let start = match range.start_bound() {
            Bound::Included(&n) => n,
            Bound::Excluded(&n) => n.saturating_add(1),
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(&n) => n.saturating_add(1).min(universe_size),
            Bound::Excluded(&n) => n.min(universe_size),
            Bound::Unbounded => universe_size,
        };

        if start >= end {
            return Self::empty(universe_size);
        }

        let range_len = (end - start) as u64;
        let half_universe = universe_size as u64 / 2;

        if range_len > half_universe {
            // The complement's two pieces; either is empty when the range
            // touches that end of the universe.
            let mut complement = [(0, 0); 2];
            let mut pieces = 0;
            if start > 0 {
                complement[pieces] = (0, start);
                pieces += 1;
            }
            if end < universe_size {
                complement[pieces] = (end, universe_size);
                pieces += 1;
            }
            Self {
                inner: RawBitmap::from_disjoint_ranges(&complement[..pieces], universe_size, out),
                inverted: true,
            }
        } else {
            Self {
                inner: RawBitmap::from_disjoint_ranges(&[(start, end)], universe_size, out),
                inverted: false,
            }
        }
    }

    /// Iterate over set bits in ascending order. Inverted bitmaps iterate
    /// through [`ComplementIter`], which walks the whole universe — a full
    /// pass costs O(universe_size), not the stored tree's size.
    pub fn iter<'a>(&self, data: &'a [u8]) -> BitmapIter<'a> {
        if self.inverted {
            BitmapIter::Complement(ComplementIter {
                raw_iter: self.inner.iter(data),
                next_raw: None,
                current: 0,
                universe_size: self.inner.universe_size(),
                started: false,
            })
        } else {
            BitmapIter::Normal(self.inner.iter(data))
        }
    }

    /// Count the number of set bits within a range. Inverted bitmaps count
    /// the stored complement inside the universe-clamped range and subtract
    /// it from the range length.
    pub fn range_cardinality(&self, data: &[u8], range: impl std::ops::RangeBounds<u32>) -> u64 {
        use std::ops::Bound;

        if self.inverted {
            let start = match range.start_bound() {
                Bound::Included(&n) => n,
                Bound::Excluded(&n) => n.saturating_add(1),
                Bound::Unbounded => 0,
            };
            let end = match range.end_bound() {
                Bound::Included(&n) => n.saturating_add(1),
                Bound::Excluded(&n) => n,
                Bound::Unbounded => self.inner.universe_size(),
            };
            let end = end.min(self.inner.universe_size());

            if start >= end {
                return 0;
            }

            let range_len = (end - start) as u64;
            let raw_count = self.inner.range_cardinality(data, start..end);
            range_len - raw_count
        } else {
            self.inner.range_cardinality(data, range)
        }
    }

    /// Write to `counts[r]` the number of set bits in `ranges[r]`, for
    /// sorted, disjoint `(start, end)` pairs (empty ones count nothing):
    /// [`range_cardinality`](Self::range_cardinality) of every range, in one
    /// walk of the stored tree.
    fn range_counts(&self, data: &[u8], ranges: &[(u32, u32)], counts: &mut [u64]) {
        counts.fill(0);
        self.inner.range_counts(data, ranges, counts);
        if self.inverted {
            let universe = self.inner.universe_size();
            for (count, &(start, end)) in counts.iter_mut().zip(ranges) {
                *count = end.min(universe).saturating_sub(start) as u64 - *count;
            }
        }
    }

    /// For every bitmap of `values`, the number of its set bits that are
    /// also set here, inside each of `ranges` (sorted, disjoint `(start,
    /// end)` pairs; empty ones count nothing). `counts[v * ranges.len() + r]`
    /// is what `values[v].and(self)` followed by
    /// [`range_cardinality`](Self::range_cardinality) over `ranges[r]` gives,
    /// but no intersection is built: one walk reads this tree and every
    /// value's once, where one `and` per value reads this tree once per
    /// value. Under an inverted scope each value's own counts are needed too
    /// and are read from its bytes, whole subtrees at a time.
    ///
    /// Inverted operands use the identities behind `and`'s dispatch, per
    /// range `r`, with `S` and `V` the stored trees and `|X|` their counts in
    /// `r`: `S ∩ ¬V` is `|S| − |S ∩ V|`, `¬S ∩ V` is `|V| − |S ∩ V|`, and
    /// `¬S ∩ ¬V` is `|r| − |S| − |V| + |S ∩ V|`. The empty and full
    /// short-circuits and the universe checks are those of `and`: an empty
    /// operand counts nothing, a full one leaves the other's counts, and
    /// otherwise universe sizes must match (asserted).
    pub fn and_range_counts(
        &self,
        data: &[u8],
        values: &[(Bitmap, &[u8])],
        ranges: &[(u32, u32)],
    ) -> Vec<u64> {
        let nranges = ranges.len();
        let mut counts = vec![0u64; values.len() * nranges];
        if self.is_empty(data) {
            return counts;
        }

        if self.inverted && self.inner.is_empty(data) {
            // A full scope leaves every value as it is.
            for (k, &(value, value_data)) in values.iter().enumerate() {
                if !value.is_empty(value_data) {
                    let row = &mut counts[k * nranges..(k + 1) * nranges];
                    value.range_counts(value_data, ranges, row);
                }
            }
            return counts;
        }

        // Each walked value's slot in `counts` and whether it is inverted.
        let mut walked = Vec::with_capacity(values.len());
        let mut parts = Vec::with_capacity(values.len());
        let mut scope_counts: Option<Vec<u64>> = None;
        for (k, &(value, value_data)) in values.iter().enumerate() {
            if value.is_empty(value_data) {
                continue;
            }
            let row = &mut counts[k * nranges..(k + 1) * nranges];
            if value.inverted && value.inner.is_empty(value_data) {
                // A full value leaves the scope as it is.
                let scope = scope_counts.get_or_insert_with(|| {
                    let mut scope = vec![0u64; nranges];
                    self.range_counts(data, ranges, &mut scope);
                    scope
                });
                row.copy_from_slice(scope);
                continue;
            }
            assert_eq!(
                self.inner.universe_size(),
                value.inner.universe_size(),
                "universe_size mismatch: {} vs {}",
                self.inner.universe_size(),
                value.inner.universe_size()
            );
            walked.push((k, value.inverted));
            parts.push((value.inner, value_data));
        }
        if parts.is_empty() {
            return counts;
        }

        let mut joint = vec![0u64; parts.len() * nranges];
        self.inner
            .intersection_range_counts(data, &parts, ranges, &mut joint);
        let mut own = Vec::new();
        if self.inverted {
            own.resize(parts.len() * nranges, 0);
            for (w, &(value, value_data)) in parts.iter().enumerate() {
                value.range_counts(value_data, ranges, &mut own[w * nranges..(w + 1) * nranges]);
            }
        }

        // The stored scope's counts, for inverted values.
        let mut stored = vec![0u64; nranges];
        if walked.iter().any(|&(_, inverted)| inverted) {
            self.inner.range_counts(data, ranges, &mut stored);
        }
        let universe = self.inner.universe_size();
        for (w, &(k, inverted)) in walked.iter().enumerate() {
            for (r, &(start, end)) in ranges.iter().enumerate() {
                let both = joint[w * nranges + r];
                counts[k * nranges + r] = match (self.inverted, inverted) {
                    (false, false) => both,
                    (false, true) => stored[r] - both,
                    (true, false) => own[w * nranges + r] - both,
                    (true, true) => {
                        let len = end.min(universe).saturating_sub(start) as u64;
                        // Grouped so no step goes below zero: `V − S` fits in `¬S`.
                        len - stored[r] - (own[w * nranges + r] - both)
                    }
                };
            }
        }
        counts
    }

    /// Intersection using De Morgan's dispatch:
    ///
    /// - N & N -> A intersect B (normal)
    /// - N & I -> A difference B (normal)
    /// - I & N -> B difference A (normal)
    /// - I & I -> A union B (inverted)
    ///
    /// N = normal, I = inverted; each row computes over the two stored
    /// trees and the result comes back in the listed form. The bytes
    /// appended to `out` are exactly the result's tree bytes (the full-side
    /// short-circuits copy the surviving operand's bytes into `out` first;
    /// the empty short-circuit appends none). The two operands must share a
    /// universe size: `debug_assert`ed before the dispatch (the raw ops
    /// also assert unconditionally once dispatched), but the empty/full
    /// short-circuits return without any check.
    pub fn and(&self, a: &[u8], other: &Bitmap, b: &[u8], out: &mut Vec<u8>) -> Bitmap {
        // Short-circuit: empty AND anything = empty.
        if self.is_empty(a) || other.is_empty(b) {
            return Bitmap::empty(self.inner.universe_size());
        }

        // Short-circuit: full AND anything = anything.
        if self.inverted && self.inner.is_empty(a) {
            out.extend_from_slice(b);
            return *other;
        }
        if other.inverted && other.inner.is_empty(b) {
            out.extend_from_slice(a);
            return *self;
        }

        debug_assert_eq!(
            self.inner.universe_size(),
            other.inner.universe_size(),
            "universe_size mismatch: {} vs {}",
            self.inner.universe_size(),
            other.inner.universe_size()
        );

        let (inner, inverted) = match (self.inverted, other.inverted) {
            (false, false) => (self.inner.intersect(a, &other.inner, b, out), false),
            (false, true) => (self.inner.difference(a, &other.inner, b, out), false),
            (true, false) => (other.inner.difference(b, &self.inner, a, out), false),
            (true, true) => (self.inner.union(a, &other.inner, b, out), true),
        };

        Bitmap { inner, inverted }
    }

    /// Union using De Morgan's dispatch:
    ///
    /// - N | N -> A union B (normal)
    /// - N | I -> B difference A (inverted)
    /// - I | N -> A difference B (inverted)
    /// - I | I -> A intersect B (inverted)
    ///
    /// Same `out` convention and universe checks as [`and`](Self::and): the
    /// appended bytes are the result's tree bytes, with the empty
    /// short-circuits copying the surviving operand's bytes into `out` and
    /// the full ones appending none.
    pub fn or(&self, a: &[u8], other: &Bitmap, b: &[u8], out: &mut Vec<u8>) -> Bitmap {
        // Short-circuit: empty OR anything = anything.
        if self.is_empty(a) {
            out.extend_from_slice(b);
            return *other;
        }
        if other.is_empty(b) {
            out.extend_from_slice(a);
            return *self;
        }

        // Short-circuit: full OR anything = full.
        if self.inverted && self.inner.is_empty(a) {
            return *self;
        }
        if other.inverted && other.inner.is_empty(b) {
            return *other;
        }

        debug_assert_eq!(
            self.inner.universe_size(),
            other.inner.universe_size(),
            "universe_size mismatch: {} vs {}",
            self.inner.universe_size(),
            other.inner.universe_size()
        );

        let (inner, inverted) = match (self.inverted, other.inverted) {
            (false, false) => (self.inner.union(a, &other.inner, b, out), false),
            (false, true) => (other.inner.difference(b, &self.inner, a, out), true),
            (true, false) => (self.inner.difference(a, &other.inner, b, out), true),
            (true, true) => (self.inner.intersect(a, &other.inner, b, out), true),
        };

        Bitmap { inner, inverted }
    }

    /// Union of every bitmap in `parts` over `universe_size`, the same set
    /// as folding [`or`](Self::or) over them at the cost of reading each
    /// part once. Normal parts are united in one walk
    /// ([`RawBitmap::union_many`]); when some parts are inverted the result
    /// is inverted, and its stored tree is the intersection of their
    /// stored trees minus that union (De Morgan, as in `or`). Same `out`
    /// convention and universe checks as [`or`](Self::or): the parts must
    /// share a universe, and `universe_size` is the result's when no part
    /// fixes it.
    pub fn union_many(universe_size: u32, parts: &[(Bitmap, &[u8])], out: &mut Vec<u8>) -> Bitmap {
        let mut normal = Vec::with_capacity(parts.len());
        let mut inverted = Vec::new();
        for &(bitmap, data) in parts {
            if bitmap.is_empty(data) {
                continue;
            }
            if bitmap.inverted {
                // A full part decides the union.
                if bitmap.inner.is_empty(data) {
                    return Bitmap::full(bitmap.inner.universe_size());
                }
                inverted.push((bitmap.inner, data));
            } else {
                normal.push((bitmap.inner, data));
            }
        }

        let Some((&(first, first_data), rest)) = inverted.split_first() else {
            return Bitmap {
                inner: RawBitmap::union_many(universe_size, &normal, out),
                inverted: false,
            };
        };

        // The holes of the union: positions every inverted part lacks.
        let mut holes: Option<(RawBitmap, Vec<u8>)> = None;
        for &(desc, data) in rest {
            let (held, held_data) = match &holes {
                Some((held, held_data)) => (*held, held_data.as_slice()),
                None => (first, first_data),
            };
            let mut next = Vec::new();
            let held = held.intersect(held_data, &desc, data, &mut next);
            holes = Some((held, next));
        }
        let (holes, holes_data) = match &holes {
            Some((held, held_data)) => (*held, held_data.as_slice()),
            None => (first, first_data),
        };
        if holes_data.is_empty() {
            return Bitmap::full(holes.universe_size());
        }

        let mut united = Vec::new();
        let united_desc = RawBitmap::union_many(holes.universe_size(), &normal, &mut united);
        Bitmap {
            inner: holes.difference(holes_data, &united_desc, &united, out),
            inverted: true,
        }
    }
}

impl Bitmap {
    /// The number of positions of the union of `parts` in each of `ranges`
    /// (sorted, disjoint `(start, end)` pairs): what
    /// [`union_many`](Self::union_many) followed by a count per range gives,
    /// without building the union. With inverted parts the union is
    /// everything but their holes (the intersection of their stored trees)
    /// that no normal part covers. Universe checks as in `union_many`.
    pub fn union_range_counts(parts: &[(Bitmap, &[u8])], ranges: &[(u32, u32)]) -> Vec<u64> {
        let mut normal = Vec::with_capacity(parts.len());
        let mut inverted = Vec::new();
        for &(bitmap, data) in parts {
            if bitmap.is_empty(data) {
                continue;
            }
            if bitmap.inverted {
                inverted.push((bitmap.inner, data));
            } else {
                normal.push((bitmap.inner, data));
            }
        }
        let Some(&(first, _)) = inverted.first() else {
            return RawBitmap::union_range_counts(&normal, ranges);
        };

        let universe = first.universe_size();
        if universe <= crate::raw::DENSE_UNION_MAX_UNIVERSE {
            // The union is everything but the holes the normal parts leave
            // uncovered: both as dense leaves, counted a word at a time.
            let holes = crate::raw::dense_leaves_of_intersection(universe, &inverted);
            let covered = crate::raw::dense_leaves(universe, &normal);
            let mut counts = Vec::with_capacity(ranges.len());
            for &(start, end) in ranges {
                let end = end.min(universe);
                if start >= end {
                    counts.push(0);
                    continue;
                }
                let open = crate::raw::count_bits(
                    &holes,
                    Some(&covered),
                    u64::from(start),
                    u64::from(end),
                );
                counts.push(u64::from(end - start) - open);
            }
            return counts;
        }
        // Too large for dense leaves: build the union and count it.
        let mut data = Vec::new();
        let union = Bitmap::union_many(universe, parts, &mut data);
        let full = Bitmap::full(universe);
        full.and_range_counts(&[], &[(union, &data)], ranges)
    }
}

/// Iterator over set bits of a [`Bitmap`].
pub enum BitmapIter<'a> {
    /// Normal: yields values present in the raw bitmap.
    Normal(Iter<'a>),
    /// Complement: yields values in `0..universe_size` NOT in the raw bitmap.
    Complement(ComplementIter<'a>),
}

impl Iterator for BitmapIter<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        match self {
            BitmapIter::Normal(iter) => iter.next(),
            BitmapIter::Complement(iter) => iter.next(),
        }
    }
}

/// Iterator that yields, in ascending order, the values in
/// `0..universe_size` that are NOT in the raw bitmap — the read side of an
/// inverted [`Bitmap`]'s iteration. It walks `current` across the whole
/// universe and skips each value the raw iterator produces, so a full pass
/// costs O(universe_size) rather than the stored tree's size, and nothing
/// is materialized.
pub struct ComplementIter<'a> {
    raw_iter: Iter<'a>,
    /// The raw iterator's next stored value, primed on the first `next()`.
    /// `None` means exhausted; `started` distinguishes that from not yet
    /// primed.
    next_raw: Option<u32>,
    current: u32,
    universe_size: u32,
    started: bool,
}

impl Iterator for ComplementIter<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        if !self.started {
            self.next_raw = self.raw_iter.next();
            self.started = true;
        }

        loop {
            if self.current >= self.universe_size {
                return None;
            }

            let val = self.current;
            self.current += 1;

            match self.next_raw {
                Some(raw_val) if raw_val == val => {
                    self.next_raw = self.raw_iter.next();
                    continue;
                }
                _ => return Some(val),
            }
        }
    }
}
